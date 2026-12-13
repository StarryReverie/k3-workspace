# 阶段 7：策略 ABI 与执行器

适用硬件：QEMU `virt`，riscv64，2 个 hart
适用系统：AlienOS `isolation`
适用工具：`nightly-2024-10-25`、QEMU 9 及以上
记录时间：2026-12-12
相关文档：[`../plan/memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`../../../../design2.md`](../../../../design2.md)、
[`stage6-swap-domain.md`](stage6-swap-domain.md)

本阶段把 `/dev/vmpolicy` 从只读统计桩扩成执行器控制面：执行器注册、事件读取、
计划提交、取消、快照和租约；文件页计划落到 VFS，swap 页计划留在 virtmem。
异步完成队列和跨域 future 仍未实现。

## 1. 范围

```text
/dev/vmpolicy:
  SETUP / KEEPALIVE / STATS
  SUBMIT / CANCEL / SNAPSHOT
  SETUP 前文本统计，SETUP 后二进制事件

virtmem:
  region 注册表
  事件环与策略计数
  执行器租约
  计划校验、epoch/TTL
  swap resident 压力回收

task:
  region_id 与本地计划副本
  缺页事件合并
  文件顺序预取

VFS:
  按文件身份保存 prefetch plan
```

不在本阶段：异步 I/O、策略动态加载、跨进程策略、`DRAIN` /
`DROP_CLEAN` 反向回收。

## 2. ABI

`VM_POLICY_ABI_VERSION` 从 1 升到 2。`domain-lib/interface/src/vmpolicy.rs`
定义 `#[repr(C)]` 结构：

```text
VmPolicySetup      40 B
VmPolicyPlan       48 B
VmPolicyEvent     104 B
VmPolicySubmit     40 B
VmPolicyCancel     24 B
VmPolicySnapshot   24 B
VmPolicyRegion     96 B
VmPolicyKeepalive  16 B
VmPolicyStats     136 B
```

`VmPolicyEvent` 按 `design.md` 的字段顺序定义，`type` 在 Rust 里写作
`r#type`：

```text
version / type / region_id / vma_id     事件版本、类型、区域、VMA
object_id / offset / pages / flags      对象身份、对象页号、页数、保留位
seq / timestamp                         序号与毫秒时间戳
faults / seq_run                        累计上报缺页数、连续向前事件长度
hit / miss                              预取命中数、预取加载数（swap-in 记为 miss）
dirty / idle                            脏页数、空闲提示；当前恒为 0
```

`vma_id` 目前等于 `region_id`：VMA 拆分、合并和 `mremap` 尚未实现。
`dirty` / `idle` 字段已经进入 ABI，但内核还没有写回跟踪和空闲采样，
因此保持 0。

命令号：

```text
VMPOLICY_SETUP     0x7601
VMPOLICY_SUBMIT    0x7602
VMPOLICY_CANCEL    0x7603
VMPOLICY_SNAPSHOT  0x7604
VMPOLICY_KEEPALIVE 0x7605
VMPOLICY_STATS     0x7606
```

`sys_ioctl` 只放行这六个命令，其他请求仍走 `TeletypeCommand` 校验，避免
uart/rtc 的 ioctl 分支被任意 command 打崩。

`read` 语义：

- 未 `SETUP`：文本统计，保留原有字段；
- `SETUP` 后：`[u32 count][VmPolicyEvent...]`，每次 read 消费事件；
- `poll` 只在有事件时返回 `IN`；
- 事件 `offset` 是对象页号；File region 快照里的 `offset` 是字节偏移；
- `STATS` 始终走 ioctl。

## 3. 区域注册

`MMapRegion` 增加 `region_id` 和本地 `RegionPolicy`：

- region id 由 task 侧全局原子分配，避免持 `mmap` 锁跨域；
- `do_mmap` 在放锁后注册，失败不影响 mmap；
- `do_munmap` 注销；
- `execve` / 进程退出由 `AddressSpace::RegionList` 的 Drop 统一注销；
- 私有 fork 给子进程重新分配 region id 并重新注册，父计划不迁移；
- `CLONE_VM` 共享地址空间，region 不变。

注册字段：`owner_pid`、`space_id`、`kind`（Anon/File/Swap）、`object_id`
（inode 或 swap object）、`offset`、`pages`。

## 4. 执行器与租约

- 第一个 `SETUP` 的 pid 成为执行器；其他 pid 返回 `EPERM`。
- `SETUP` 返回新的 `epoch`；同一执行器重新 `SETUP` 会清空自己的旧计划。
- `KEEPALIVE` 刷新 `last_keepalive_ms`，可同时更新 `lease_ms`。
- `SUBMIT` 和 `KEEPALIVE` 都会检查租约；超时后清空计划并递增
  `lease_expiries`。
- 计划 TTL 在接收时夹到租约结束，任务/VFS 的本地副本按同一时间过期，
  执行器崩溃后不会无限期预取或保护 swap 页。
- `SETUP` 的 `sampling_ms` 随计划下发到 task，缺页事件按该周期合并；
  上限 1000 ms，0 按 1 ms 处理。
- `SETUP` 同时建立按 pid 的 `FAULT` 订阅：File region 的观察者独立于计划，
  不需要先提交 `depth=0` 计划；新映射自动继承订阅，`KEEPALIVE` 续期，
  租约到期后停止上报。

## 5. 计划执行

`SUBMIT` 在 virtmem 校验版本、region 归属、epoch、TTL、depth 和 residency，
返回 accepted / rejected / expired。

- `File`：virtmem 记录计划，并把
  `(region_id, depth, residency, sampling, expires, epoch)` 推到 task region；
  task 在第一次带计划缺页时把 plan 写入 VFS，然后按顺序预取，单次最多 8 页。
  VFS 的计划表按 `(PageKey, region_id)` 保存，同一文件的多个 region 互不覆盖。
- `Swap`：virtmem 保留 object 级计划，用于 pressure reclaim。
- `Anon`：只登记和展示，本阶段不执行回收。

`CANCEL` 只实现 `KEEP_PAGES`：清除计划、递增 epoch、同步清掉 task 本地计划；
`DROP_CLEAN` / `DROP_ALL_CLEAN` 返回 `ENOSYS`，避免在未实现反向回收时静默
丢页。

## 6. swap 压力回收

- 每个 `SwapPage` 记录 `last_used_ms`，缺页命中时更新。
- `get_swap_page` 遇到 resident 上限时，放锁调用 `reclaim_resident`，成功后
  重试一次；否则返回 `ENOMEM`。
- 候选按 `(evict_class, last_used)` 排序，最多 16 页；覆盖在活动
  `residency=1` 计划内的页跳过。
- 回收复用 `swap_out`，因此 PTE revoke、slot 配额和错误处理仍只有一套。
- slot 满仍返回 `ENOMEM`，不会为了腾 resident 帧而无限换出。

## 7. 代码落点

| 文件 | 改动 |
|---|---|
| `domain-lib/interface/src/vmpolicy.rs` | 新 ABI、命令号、事件/计划/快照结构 |
| `domain-lib/interface/src/virtmem.rs` | region、事件、执行器和策略统计接口 |
| `domain-lib/interface/src/vfs.rs` | `set_file_plan` |
| `domain-lib/interface/src/task.rs` | `set_region_plan` / `clear_region_plan` |
| `domains/fs/devfs/devfs/src/vmpolicy.rs` | ioctl、二进制事件、文本统计 |
| `domains/fs/procfs/procfs/src/vmpolicy.rs` | `/proc/vmpolicy` 结构化统计 |
| `domains/common/syscall/syscall/src/fs/control.rs` | policy ioctl 放行 |
| `domains/common/virtmem/virtmem/src/lib.rs` | State、init、trait 转发 |
| `domains/common/virtmem/virtmem/src/policy.rs` | region/event/executor/plan 逻辑 |
| `domains/common/virtmem/virtmem/src/objects.rs` | swap object、swap-out/in、put_page |
| `domains/common/virtmem/virtmem/src/reclaim.rs` | resident 压力回收 |
| `domains/common/task/task/src/syscall/mmap.rs` | region 注册、缺页事件、文件预取 |
| `domains/common/task/task/src/resource.rs` | `region_id`、本地计划、fork 重分配 |
| `domains/common/task/task/src/rmap.rs` | `AddressSpace::RegionList` |
| `domains/common/task/task/src/task.rs` | 私有 fork 重新注册 region |
| `domains/common/vfs/vfs/src/lib.rs` | 文件计划表 |
| `user/capps/policy-{abi,prefetch,swap}.c` | 执行器回归 |

virtmem 原先集中在 `lib.rs` 的实现已拆成四个文件：`lib.rs` 保留 `State`、
初始化和 trait 转发；`policy.rs` 管区域、事件、执行器和计划；`objects.rs`
管 swap 对象与页读写；`reclaim.rs` 管 resident 压力回收。

## 8. 验证

```sh
./scripts/test-qemu.py --build all
```

结果：

```text
PASS proj59 qemu: 24 scenarios
```

新增场景：

```text
C_POLICY_ABI_OK epoch=2 regions=0
C_POLICY_PREFETCH_OK region=1 pages=29 prefetch=0/29 loads=0/29 hits=0/0 data=190
C_POLICY_SWAP_OK a_resident=2048 b_resident=2048 b_swapped=64 data=0
```

说明：

- `policy-abi` 覆盖文本/二进制切换、SETUP、KEEPALIVE、STATS、SNAPSHOT、
  非法计划拒绝、第二执行器 `EPERM`、非执行器读取事件失败、租约过期、
  重新注册和 `/proc/vmpolicy`；
- `policy-observability` 校验 `VmPolicyEvent` 104 B 布局：`REGION_CREATE` 的
  `vma_id == region_id`、`faults/seq_run == 0`；`FAULT` 的 `faults/seq_run >= 1`；
  `INVALIDATE` 的 `region_id == vma_id == 0`；
- `policy-prefetch` 校验 `PREFETCH` 事件的 `vma_id == region_id`、`pages > 0`、
  `hit + miss > 0`，以及 `FAULT` 的 `faults/seq_run` 字段；
- `policy-prefetch` 用 `/tests/llama2` 作为多页文件，Sequential 计划让
  `prefetch_loads` 从 0 增到 29，CANCEL 后快照里 plan 位清零；
- `policy-swap` 两个 `MAP_SWAP` 区域共 4160 页；A 带 resident 计划保持
  2048 页驻留，B 被回收 64 页到 slot，抽查 B 数据正确；
- 原有 21 个场景全部通过，llama2.c 输出正常。

日志：`logs/tests/20261212-190051-proj59-policy-*.log`。

## 9. 顺带修复与加固

- `RMAP-1`：`MADV_DONTNEED` 现在从取 region 到撤销 PTE、删除 rmap 条目都持有
  `mmap` 锁，避免并发 `munmap`/`mmap` 后误删新映射的 rmap 条目。
- `VIRTMEM-4`：新增 `/proc/vmpolicy`，输出 ABI、执行器、计划、事件、配额和
  swap 计数。
- `VIRTMEM-20`：VFS 文件计划改为按 `(PageKey, region_id)` 保存，同一文件的
  多个 region 不再互相覆盖。
- `VIRTMEM-26`：`sampling_ms` 下发到 task，用于缺页事件合并。
- 事件归属：`read`/`poll` 检查调用者 pid，只有执行器能消费事件；
  其他进程在 `SETUP` 后读取返回 `EPERM`，不再能偷走事件。
- 并发回收：另一个线程正在回收时返回 `EBUSY`，task 缺页路径重新等待重试，
  不再把瞬时竞争误报成 `ENOMEM`。
- 计划清理：`munmap`、exec 和进程退出会清掉对应的 VFS `FILE_PLANS`；
  同一执行器重新 `SETUP` 也会清掉 task 侧旧本地计划。

## 10. 限制

- 策略只作用于执行器自己的 pid/地址空间；没有跨进程/跨域策略。
- 默认文件预取仍关闭，只有显式 Sequential 计划才预取。
- 事件读取没有阻塞等待或共享环，执行器需要轮询 `poll`/`read`。
- 压力回收只响应 swap resident 上限，不响应 TCB 全局帧压力。
- VFS 的 `INVALIDATE` 已由阶段 9B 原生推送；`EVICT` 仍未推送。
- `CANCEL` 只实现 `KEEP_PAGES`。
- 事件 `vma_id` 暂等于 `region_id`，`dirty` / `idle` 暂为 0；跨进程、
  页版本、PTE accessed/dirty 采样和完整写回结果留到后续阶段。
- 阶段 9B 后 File region 的 resident 来自页缓存驻留，Anon region 按整段
  常驻统计；只有 Swap region 同时给出 resident/swapped。

## 11. 事件 ABI 修订（2026-12-13）

阶段 7 最初的事件结构是 72 B（`object_kind` + `value0/value1`），缺少
`design.md` 中的 VMA 和访问统计字段，执行器无法据此做策略判断。现已改为
104 B：

```text
version / type / region_id / vma_id
object_id / offset / pages / flags
seq / timestamp
faults / seq_run / hit / miss / dirty / idle
```

数据来源：

- `faults` / `seq_run`：virtmem 在 `note_fault` 中按区域累计；`seq_run`
  在页号回退时重置，同页重复保持不变；
- `hit` / `miss`：VFS `prefetch` 返回 `PrefetchStats`，task 把本次检查页数、
  命中数和加载数传给 virtmem；swap-in 记为 `miss`；
- `vma_id`：暂等于 `region_id`；
- `dirty` / `idle`：先保留为 0。

`policy-observability` 和 `policy-prefetch` 已增加字段校验；三个策略场景
通过。完整回归：

```text
PASS proj59 qemu: 32 scenarios
```

llama2.c：

```text
OUTPUT: Once upon a time, there was a little girl named Lily. She loved to play outside in the park. One
achieved tok/s: 234.848485
```

日志：`logs/tests/20261213-125404-proj59-*.log`。

## 12. 事件订阅（9C-0）

`SETUP` 现在直接建立按 pid 的 `FAULT` 订阅，不再依赖 `prefetch_depth=0`
的监控计划：

- `MMapRegion` 增加独立的 `RegionObserver`（采样周期、租约截止、上次上报时间）；
- `SETUP` 为已有 File region 装订阅，`KEEPALIVE` 续期；
- 新映射创建时查询 `VirtMemDomain::policy_observer` 并立即继承订阅；
- `policy_after_fault` 先按 observer 上报 `FAULT`，再按 plan 执行预取；
- 订阅与计划独立，`CANCEL` 只清计划，不影响事件。

新增场景 `policy-subscribe`：不提交任何计划，触碰映射后必须收到 `FAULT`；
租约过期后 `executor_pid == 0`，过期期间映射的 region 不产生 `FAULT`；
重新 `SETUP` 后新建映射立即恢复上报。

```text
C_POLICY_SUB_OK first_faults=3 seq_run=3 expiries=1 stale_faults=0 new_faults=2 sink=104
C_POLICY_SUB_DONE rc=0
```
