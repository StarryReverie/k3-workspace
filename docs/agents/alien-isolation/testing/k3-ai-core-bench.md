# K3 AI 核心标准 RVV 计算基线

适用硬件：BananaPi BPI-SM10（SpacemiT K3）
适用系统：AlienOS `isolation` 的 K3 shell 镜像
适用工具：`ostool`、U-Boot 2022.10、QEMU 11
记录时间：2026-12-01
相关文档：[`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md)、
[`k3-ai-cores.md`](k3-ai-cores.md)、[`k3-vector-context.md`](k3-vector-context.md)

本文记录 M7-3：在 X100 与 A100 上运行同一段标准 RVV 程序，校验结果正确，
并给出单核计算与带宽基线。所有数字只代表标准 RVV 路径，不代表 IME2、
TCM/DMA 或厂商宣称的 60 TOPS。

## 1. 范围

验证内容：

- A100 能运行完整的用户态 RVV 计算，而不只是保存/恢复寄存器。
- X100 与 A100 对同一输入得到相同整数结果。
- 浮点向量指令的结果落在容差内。
- A100 上的定时器抢占能让两个 CPU 密集型向量任务共享一个 hart。
- 代码不依赖具体的 `vlenb`。

不包含：

- IME2、`xsmtvdotii`、TCM、DMA。
- llama.cpp、MNN、Spine 等运行时。
- 绝对峰值性能或 60 TOPS 验收。
- 频率、DVFS、温度对性能的影响。

## 2. 程序与方法

新增用户程序 `user/apps/aicore`，由 Rust 外壳和 `src/aicore.asm` 组成。

### 2.1 计算内核

| 内核 | 指令 | 校验 |
|---|---|---|
| `dot8` | `vwadd` 扩展到 i16，`vwmacc` 累加到 i32，末尾 `vredsum` | 与 i64 标量参考完全相等 |
| `fma32` | `vle32` / `vfmacc.vf` / `vse32` | 与 f64 参考的相对误差小于 100 ppm |
| `dot8_scalar` | Rust 标量循环 | 必须等于 `dot8` |

`dot8` 的输入是 65536 个 int8，数据由固定种子 xorshift 生成，因此结果可复现。
i32 累加器不会溢出：最坏情况为 `65536 × 128 × 128 = 2^30`。

`fma32` 使用 65536 个 f32，正确性阶段执行一次 `y += 0.5 * x`；基准阶段使用
很小的 alpha，避免 y 在反复累加后进入非正规数区间。

### 2.2 计时

- 使用现成的 `get_time_of_day` 系统调用，K3 时基 24 MHz，微秒精度。
- 每个内核循环到累计 100 ms，而不是写死迭代次数，两类核的测量窗口一致。
- 内核调用按批次执行，避免系统调用开销主导短向量循环。
- 计时区内不打印。

### 2.3 固定到单核

读取 `getcpu` 后调用 `set_affinity(1 << cpu)`，把任务收窄到当前 hart。
此时核类不变，因此 M7-2 的“使用过向量后禁止跨类迁移”检查会放行；这也
顺带验证了同类收窄路径。

### 2.4 输出

```text
AI_CORE cpu=0 vlenb=32 mask=0x1
AI_PIN cpu=0 mask=0x1
AI_OK sum8=-2237002 scalar8=-2237002 fma_ppm=0 cpu=0 vlenb=32
BENCH dot8 us=100427 reps=9536 mib_s=11869 gops_x100=622
BENCH fma32 us=100680 reps=1264 mib_s=9415 gops_x100=164
BENCH dot8_scalar us=100146 reps=1224 mib_s=1527 gops_x100=80
AI_DONE cpu=0 vlenb=32 ok=1
```

`gops_x100` 是每秒十亿次操作数乘以 100，`622` 表示 6.22 G/s。`dot8` 计
乘加次数，`fma32` 计 FLOP（一次 FMA 记 2 次），`mib_s` 按实际读写字节计。

## 3. 板端结果

在 BananaPi BPI-SM10 上执行 `aicore`，再执行 `ai /tests/aicore`。四次独立
启动的结果一致：

| 内核 | X100（`vlenb=32`） | A100（`vlenb=128`） | A100 / X100 |
|---|---|---|---|
| `dot8` | 6.21–6.22 G MAC/s | 3.00–3.07 G MAC/s | 约 0.49 |
| `fma32` | 1.64 GFLOP/s | 0.84 GFLOP/s | 约 0.51 |
| `dot8_scalar` | 0.80 G MAC/s | 0.13 G MAC/s | 约 0.16 |

对应带宽：

| 内核 | X100 | A100 |
|---|---|---|
| `dot8` | 约 11.9 GiB/s | 约 5.8 GiB/s |
| `fma32` | 约 9.4 GiB/s | 约 4.8 GiB/s |
| `dot8_scalar` | 约 1.5 GiB/s | 约 0.26 GiB/s |

最终一次板端日志：

```text
AI_OK sum8=-2237002 scalar8=-2237002 fma_ppm=0 cpu=0 vlenb=32
AI_DONE cpu=0 vlenb=32 ok=1
AI_OK sum8=-2237002 scalar8=-2237002 fma_ppm=0 cpu=8 vlenb=128
AI_DONE cpu=8 vlenb=128 ok=1
```

X100 与 A100 的 `sum8` 都是 `-2237002`，说明 i8 乘加、i16 扩展、i32 累加
和最终归约在两种 `VLEN` 下语义一致。`fma_ppm=0` 表示被测样本与 f64 参考的
差距小于 1 ppm。

日志：

```text
logs/tests/20261201-210842-alien-isolation-ai-core-compute-a1.log
logs/tests/20261201-203916-alien-isolation-ai-core-compute-a1.log
logs/tests/20261201-205023-alien-isolation-ai-core-compute-a1.log
logs/tests/20261201-205737-alien-isolation-ai-core-compute-a1.log
```

## 4. 解释

- 标准 RVV 路径上，A100 的单核吞吐约为 X100 的一半。
- 标量路径差距更大，约为 X100 的六分之一。
- 宽向量确实有效：A100 的向量内核比自身标量快约 23 倍，X100 约为 7.8 倍；
  但绝对吞吐仍低于 X100。
- 目前无法区分“时钟更低”“标量发射更弱”“向量流水更窄”这三个原因，因为
  AlienOS 还没有读取 K3 的 DVFS/时钟接口。
- 因此，A100 的价值不在直接跑标准 RVV 得到高吞吐。若目标是 60 TOPS 级别，
  必须使用 IME2，并配合 TCM/DMA 与厂商运行时；这与
  [`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md) 中 M7-4 的判断一致。
- M8-0 已经补测 IME int8：单 hart ILP4 峰值约为标准 RVV `dot8` 的 298 倍，
  见 [`k3-ime-microkernel.md`](k3-ime-microkernel.md)。

这些数字不能与厂商标称值比较：厂商数字来自 IME2 矩阵单元，本文只测标准
RVV 标量与向量指令。

## 5. A100 定时器抢占

`vstate` 只验证了主动 `m_yield`，没有证明时间片抢占。新增
`user/apps/aipreempt`：

- 先收窄到当前 hart，再 `fork`；子任务继承单 hart 掩码。
- 父子任务都执行不调用 `yield` 的向量 FMA 循环，并周期性读取时间。
- 若定时器抢占生效，一个任务被换下时会观察到约 100 ms 的相邻采样空档；
  若没有抢占，两个任务会先后跑完，空档只有采样间隔大小。

板端结果：

```text
PREEMPT_START cpu=12 vlenb=128 mask=0xff00
PREEMPT_PID pid=4 cpu=12 samples=1412 max_gap_us=100994 preempted=1
PREEMPT_DONE cpu=12 samples=1147 max_gap_us=101435 child=0 ok=1
```

这说明 A100 上的 SBI timer、`yield_now` 调度和 4 KiB 向量状态保存/恢复在
真实时间片路径上都能工作。长时间运行的 AI 任务不会独占 A100 hart。

日志：

```text
logs/tests/20261201-210842-alien-isolation-ai-preempt-preempt-a2.log
logs/tests/20261201-204854-alien-isolation-ai-preempt-preempt-a1.log
```

## 6. QEMU VLEN 场景

`test-k3-shell.py` 新增 `--cpu` 透传和两个 16 hart 场景：

| 场景 | QEMU CPU | 期望 |
|---|---|---|
| `k3-v-256` | `rv64,v=true,vlen=256` | `vlenb=32`，X100 式 |
| `k3-v-1024` | `rv64,v=true,vlen=1024` | `vlenb=128`，A100 式 |

两个场景都执行 `aicore`、`ai /tests/aicore`，`k3-v-1024` 还执行
`aipreempt`。两者得到相同的 `sum8`，证明程序没有写死 `VLEN`。

QEMU 用 TCG 模拟向量指令，向量路径比标量还慢，因此 QEMU 数字不能当作性能
数据，只能证明功能与 `VLEN` 无关性。

```bash
nix develop -c ./scripts/alien-isolation/test-k3-shell.py --build v
```

## 7. 回归

| 测试 | 结果 | 说明 |
|---|---|---|
| 板端 `ai-core` | 通过 | 3 次独立启动，整数结果一致 |
| 板端 `ai-preempt` | 通过 | A100 上约 101 ms 抢占空档 |
| 板端 `vstate` | 通过 | X100/A100 向量上下文未回归 |
| 板端 `vbind` | 通过 | 跨类迁移仍返回 `-22` |
| 板端 `storage-read` | 跳过本轮 | 内核未改，沿用 M7-2 通过记录 |
| QEMU 基线 8 场景 | 8/8 | 含 `fat-write`、`blk-crash`、`block-swap` |
| K3 shell QEMU 6 场景 | 6/6 | 含 1/2/8 核与 NVMe |
| QEMU `k3-v-256` / `k3-v-1024` | 2/2 | `vlenb=32` 与 `128` 均通过 |

板端 `ai-core` 场景同时断言：

- 两条 `AI_OK` 行的 `sum8` 完全相同（脚本的 `agree` 检查）。
- 不存在 `AI_FAIL`、`AI_PIN_FAILED` 或 panic。
- 两类核都输出 `BENCH dot8`、`BENCH fma32`、`BENCH dot8_scalar`。

## 8. 边界

- 单核、单线程、100 ms 窗口，没有测多核并行扩展性。
- 没有测 A100 的 cache/TCM 行为，也没有测 DMA。
- 没有读取频率或温度，无法解释 A100 较慢的具体来源。
- `dot8` 是 i8→i16→i32 的标准 RVV 模拟，不是 IME2 的矩阵指令；它衡量的是
  “没有 IME2 时能做到什么”。
- `LMUL=1`，没有尝试更宽 `LMUL` 或手写软件流水。
- QEMU 没有 A100，所有 A100 结论只来自板端。
- A100 外部中断仍未按 hart 验证，本文只涉及定时器与系统调用。

## 9. 复现

```bash
nix develop

# 板端：标准 RVV 计算 + 基线
./scripts/alien-isolation/test-k3-board.py --build ai-core

# 板端：A100 定时器抢占
./scripts/alien-isolation/test-k3-board.py --no-build ai-preempt

# QEMU：两种 VLEN
./scripts/alien-isolation/test-k3-shell.py --build v

# 单独运行
Alien:/# aicore
Alien:/# ai /tests/aicore
Alien:/# ai /tests/aipreempt
```
