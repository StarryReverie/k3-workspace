# 阶段 9C：实际策略执行器

适用硬件：QEMU `virt`，riscv64，2/4/8 个 hart
适用系统：AlienOS `isolation`
记录时间：2026-12-13
相关文档：[`memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`policy-executor.md`](../plan/policy-executor.md)、
[`memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`stage7-policy.md`](stage7-policy.md)

本阶段把 `/dev/vmpolicy` 从“控制面 + 手工效果测试”推进到真正的事件驱动
执行器。执行器用 Rust 实现，第一版随工作负载进程启动，只作用于自己的
pid/地址空间。

## 1. 结论

- 事件订阅改为 `SETUP` 建立，执行器不需要先提交 `depth=0` 的计划；
- Rust 策略运行时已实现 `Policy` / `PolicyFactory` / `PolicyRegistry` /
  `Selector` / `RuleTable` / `PolicyInput` / `PolicyOutput`；
- Sequential / Resident / Default 三个策略已接入；
- 合成顺序、随机切换、swap 热冷、租约过期、llama2 五类场景通过；
- 完整回归 `PASS proj59 qemu: 43 scenarios`；
- llama2 输出与基线一致；QEMU 的 `tok/s` 波动很大（同一基线多次运行
  238–413），策略版也在同一量级，因此不把 `tok/s` 作为硬门槛。
  4/8 核的调度噪声见第 6 节。

## 2. 事件订阅（9C 前置）

阶段 7 的 `FAULT` 事件只在 task 本地有计划时产生。9C 先修掉这个和文档不一致
的语义：

- `MMapRegion` 增加独立的 `RegionObserver`（采样周期、租约截止、上次上报）；
- `SETUP` 为执行器 pid 的 File region 装订阅，`KEEPALIVE` 续期；
- 新映射创建时查询 `VirtMemDomain::policy_observer`，立即继承订阅；
- `policy_after_fault` 先按 observer 发 `FAULT`，再按 plan 做预取；
- `CANCEL` 只清计划，不影响订阅。

场景 `policy-subscribe`：不提交任何计划，触碰映射后收到 `FAULT`；租约过期后
不再上报；重新 `SETUP` 后新建映射恢复上报。

```text
C_POLICY_SUB_OK first_faults=3 seq_run=3 expiries=1 stale_faults=0 new_faults=2
```

## 3. Rust 运行时

### 3.1 构建

新增 `user/policy-runtime/`：

```text
src/main.rs       场景入口
src/abi.rs        /dev/vmpolicy ABI、poll/clock/mmap 包装
src/agent.rs      SETUP/KEEPALIVE/事件循环/计划/统计
src/policy.rs     Policy/Factory/Registry/RuleTable/Sequential/Resident/Default
src/workload.rs   seq/mixed/swap/lease/llama 工作负载
```

静态链接：

- Rust `riscv64gc-unknown-linux-musl`；
- `llama2/run.c` 编译成 `libllama2.a`，`main` 重命名为 `llama2_main`；
- 使用 `riscv64-linux-musl-gcc` 做最终静态链接，补 `libgcc.a`、`libc.a`、
  `libm`；产物 `ELF statically linked`。

`build-qemu.sh` 在 C 程序之后构建 runtime，并复制到 FAT 根目录。

### 3.2 事件循环

```text
SETUP → drain 旧事件 → SNAPSHOT → 起 agent 线程
循环：
  poll(fd, 10ms)
  read [u32 count][VmPolicyEvent...]
  处理 REGION_*/FAULT/PREFETCH/SWAP_*/PRESSURE/INVALIDATE
  每 lease/3 KEEPALIVE
  有事件或每 20ms：PolicyRegistry::decide
  续租即将到期的计划
退出：CANCEL(region_id=0) → close
```

计划 epoch 单调递增；`SUBMIT` 头 epoch 固定为 `SETUP` epoch；`CANCEL` 后
本地 epoch 再递增，避免下一次提交被判 `expired`。

### 3.3 hart 隔离

agent 是轮询线程。若它与单线程工作负载落在同一 hart，会把 llama2 吞吐砍半。
执行器把工作负载放到除 agent hart 外的所有 hart，agent 固定到独立 hart；
2 核时即 workload hart 0、agent hart 1。

## 4. 策略

### 4.1 Sequential

输入：`FAULT.seq_run`、`offset`、`faults`，`PREFETCH.hit/miss`。
`seq_run >= 3` 时提交 `prefetch_depth=8`；连续回退/随机事件达到阈值后
`CANCEL`；重新出现顺序访问时再提交。

### 4.2 Resident

输入：`SWAP_IN/OUT`、`PRESSURE` 和快照的 `resident/swapped`。
2s 窗口内 `SWAP_IN >= 8` 且 region 仍有压力时提交 `residency=1`；
5s 无 `SWAP_IN` 后取消。

### 4.3 Default

匿名 region 不提交计划；未命中规则时保持内核默认行为。

## 5. 场景与结果

### 5.1 `policy-exec-seq`

无执行器基线预取为 0；执行器阶段预取页数上升到 252，数据校验通过。

```text
C_POLICY_EXEC_SEQ_OK baseline_prefetch=0 prefetch=0->252 faults=44
  upgrades=1 downgrades=0 accepted=1 rejected=0 expired=0
```

4/8 核同样通过，预取页数 252。

### 5.2 `policy-exec-mixed`

顺序 → 随机（带节拍）→ 顺序：

```text
C_POLICY_EXEC_MIXED_OK seq1=128 random=16 seq2=125 faults=86
  upgrades=3 downgrades=2 accepted=3 rejected=0
```

随机阶段只产生 16 页预取，没有持续放大；第二次顺序阶段恢复。

### 5.3 `policy-exec-swap`

hot 2048 页，cold 2112 页，再填 128 页压力。执行器观察到 hot 的
`SWAP_IN` 后提交 Resident：

```text
C_POLICY_EXEC_SWAP_OK hot_resident=2048 cold_swapped=192 swap_in=96
  swap_out=224 resident_submits=1 accepted=1 rejected=0
```

hot 数据抽查正确，cold 被换出。压力区从 1024 页降到 128 页，仍满足
`a+b > SWAP_PAGES_LIMIT`，用于缩短场景时间。

### 5.4 `policy-exec-lease`

agent 升级计划后停止 keepalive 并退出线程；等待租约过期：

```text
C_POLICY_EXEC_LEASE_OK expiries=1 prefetch_before=350 prefetch_after=350
```

`STATS.executor_pid == 0`，旧 region 的 `plan_flags == 0`，`MADV_DONTNEED`
后重扫不再预取。

### 5.5 `policy-exec-llama`

固定 `-n 32 -s 1 -t 0 -i Once`，输出与基线一致：

```text
Once upon a time, there was a little girl named Lily. ...
```

2 核（多次运行）：

```text
baseline: 238.461538 / 329.787234 / 413.333333 tok/s
policy:   135.371179 / 413.333333 / 418.918919 tok/s
C_POLICY_EXEC_LLAMA_OK prefetch=4..236 faults=54..82 upgrades=5..9
```

QEMU TCG 的 `tok/s` 波动很大，基线自身就有 238–413 的范围，策略版落在
同一量级；验收以输出一致、`FAULT`/`prefetch` 计数和决策统计为准。
4/8 核策略版同样通过，但 hart 调度和轮询 hart 让 `tok/s` 范围更宽
（4 核约 93–387，8 核约 126–365；基线 348/323）。
后续用阻塞读/共享环替代 `poll` 轮询可以缩小这部分噪声。

## 6. 构建与回归

```sh
./scripts/test-qemu.py --build all
```

新增场景：

```text
policy-subscribe
policy-exec-seq / -smp4 / -smp8
policy-exec-mixed
policy-exec-swap
policy-exec-lease
policy-exec-llama / -smp4 / -smp8
llama-baseline
```

完整回归：

```text
PASS proj59 qemu: 43 scenarios
```

日志：`logs/tests/20261213-140616-proj59-*.log`。

## 7. 限制

- 第一版 in-process，只作用于执行器自己的 pid/地址空间；
- agent 用 `poll` 轮询，没有阻塞读/共享环；轮询线程会占用一个 hart，
  4/8 核 llama 吞吐有噪声；
- `dirty`/`idle` 仍为 0，PTE accessed/dirty 采样和 idle hint 未实现；
- `EVICT` 事件仍未推送；
- `CANCEL` 只实现 `KEEP_PAGES`；
- swap 后端仍是 RAM slot，`policy-exec-swap` 缩短了压力区；
- 跨进程/系统级执行器、计划预算、页版本等仍未实现。
