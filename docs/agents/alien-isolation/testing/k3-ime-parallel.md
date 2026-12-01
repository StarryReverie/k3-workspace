# K3 IME 多 hart 并行 GEMM

适用硬件：BananaPi BPI-SM10（SpacemiT K3）的 8 个 A100 核
适用系统：AlienOS `isolation` 的 K3 shell 镜像
适用工具：`ostool`、U-Boot 2022.10、GCC 16.2 / binutils 2.46
记录时间：2026-12-01
相关文档：[`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md)、
[`k3-ime-microkernel.md`](k3-ime-microkernel.md)、
[`k3-ime-data-types.md`](k3-ime-data-types.md)

本文记录 M8-3：int4 IME GEMM 的寄存器分块和多 hart 扩展。先做单 hart 的
4 路累加器版本，再用管道栅栏测 1/2/4/8 hart 的纯计算扩展。

## 1. 结论

- 4 路累加器把单 hart int4 GEMM 从 45–47 G MAC/s 提到 **148–151 G
  MAC/s**，约 **3.2×**。
- 8 个 A100 hart 合计 **881–887 G MAC/s**，约为单 hart 的 **5.8–6.0×**。
- 8 路累加器版本结果正确，但比 4 路慢 2.3 倍；4 路是当前内核的最优档位。
- 4 hart 全部放在一个 cluster 是 478–481 G；两个 cluster 各 2 hart 是
  536–544 G，只高约 13%，说明损失不是“每 cluster 一个硬上限”，更像
  核数增加后的共享资源或降频。
- 计时窗口已用管道栅栏排除 fork、COW 和校验，只剩纯 GEMM。

## 2. 单 hart 内核

三种实现都用同一份 128×128 int4 数据和标量参考校验。

### 2.1 单累加器（基线）

原有的 `ip_gemm_row`：每个输出 tile 一条累加链，每读一次 A 只用一次，
每个 tile 两次 `vsetvli`。K=32，共 4 个 k tile。

### 2.2 四路累加器

`ip_gemm_row4` 一次算 4 个相邻输出 tile：

| 寄存器 | 用途 |
|---|---|
| `v0` | A tile，被 4 条指令复用 |
| `v1`、`v10`、`v11`、`v12` | 4 个 B tile |
| `v2/v3`、`v4/v5`、`v6/v7`、`v8/v9` | 4 个独立 int32 累加器 |

权重改成 `[组][k][组内 4 个 tile]` 打包，同一 k 的 4 个 B tile 连续 512
字节。每个 k 从 `2 次加载 + 1 条 IME` 变成 `5 次加载 + 4 条 IME`，
`vsetvli` 从每 tile 2 次降到每 4 tile 2 次。

### 2.3 八路累加器（未采用）

`ip_gemm_row8` 用 8 个累加器和 8 个 B tile，A tile 复用 8 次。结果正确，
但单 hart 只有 59–65 G MAC/s，不到 4 路的一半。可能是 IME 同时跟踪的
在途累加器有限，或者 9 次加载/迭代超过了访存端口能力。这一轮没有继续
拆分 2 A × 4 B 的变体。

## 3. 并行方法

`user/apps/imepar`：

1. 读 `vlenb`，不是 128 就退出。
2. 生成 A 与 W^T，分别按单 tile、4 tile、8 tile 三种布局打包。
3. 同一启动内先测单累加器（`OLD_REPS=4096`）、4 路和 8 路
   （`REPS=8192`），输出 `PAR_IMPL`。
4. 按吞吐自动选更快的 4 路或 8 路作为扩展测试内核，输出 `PAR_KERNEL`。
5. 对每个 hart 组合：
   - fork 前建 `ready`、`gate` 两根管道；
   - 子任务绑定 hart、校验结果、向 `ready` 写 1 字节，然后阻塞读 `gate`；
   - 父任务读完所有 ready 后记录 `t0`，一次性写入 N−1 字节放行；
   - 子任务和父任务各跑 `REPS` 次 GEMM，父任务 `waitpid` 后记录 `t1`；
   - 吞吐 = `N × REPS × 128³ / (t1 − t0)`。
6. 子任务成功时不打印，父任务串行输出 `PAR_SCALE` 和 `PAR_DONE`。

hart 组合：

| 名称 | hart | 说明 |
|---|---|---|
| `1` | 8 | 单 hart |
| `2` | 8、9 | 同 cluster |
| `4same` | 8–11 | cluster0 四个 hart |
| `4spread` | 8、9、12、13 | 两个 cluster 各 2 个 |
| `8` | 8–15 | 全部 A100 |

`ready`/`gate` 管道在 fork 后共享文件描述，读端在无数据且写端仍存活时
会让出 CPU，因此可以当作简易栅栏使用，不需要新增内核接口。

## 4. 板端结果

三次独立启动。第三次的 `PAR_IMPL` 字段被串口吞掉一位数字，表中用前两次
的干净数据。

### 4.1 单 hart 三种内核

| 内核 | 第一次 | 第二次 |
|---|---|---|
| 单累加器 | 46.1 G MAC/s | 46.6 G MAC/s |
| 4 路 | 151.1 G MAC/s | 147.8 G MAC/s |
| 8 路 | 64.9 G MAC/s | 59.4 G MAC/s |
| 4 路 / 单路 | 3.27× | 3.17× |

### 4.2 扩展

| hart 组合 | 吞吐 | 相对单 hart |
|---|---|---|
| 1 | 148.9–151.3 G MAC/s | 1.00× |
| 2 | 281.5–284.4 G MAC/s | 1.86–1.92× |
| 4same | 477.7–480.5 G MAC/s | 3.16–3.25× |
| 4spread | 535.7–543.5 G MAC/s | 3.54–3.67× |
| 8 | 880.7–886.6 G MAC/s | 5.82–5.99× |

样例（干净的一次）：

```text
PAR_IMPL old_macs_s=46123673555 ... w4_macs_s=151061033202 w4_ratio_x100=327
         w8_macs_s=64936779458 w8_ratio_x100=140
PAR_KERNEL sweep=4 baseline_macs_s=151061033202
PAR_SCALE name=1 harts=1 us=113546 macs_s=151303165096 scale_x100=100 bad=0
PAR_SCALE name=2 harts=2 us=122058 macs_s=281503370266 scale_x100=186 bad=0
PAR_SCALE name=4same harts=4 us=143293 macs_s=479573159442 scale_x100=317 bad=0
PAR_SCALE name=4spread harts=4 us=128270 macs_s=535740833678 scale_x100=354 bad=0
PAR_SCALE name=8 harts=8 us=156063 macs_s=880663280034 scale_x100=582 bad=0
PAR_DONE harts=8 reps=8192 us=156063 macs_s=880663280034 bad=0 ok=1
```

## 5. 解释

- 单 hart 的 3.2× 主要来自两点：4 条 IME 互不依赖，能掩盖累加器延迟；
  A tile 只加载一次，加载次数从每 tile 2 次降到每 tile 1.25 次。
- 单 hart 148 G 仍是 4 路峰值 455 G 的约 32%。剩下的差距是加载、
  `vsetvli`、写回和循环开销；峰值测试没有这些。
- 8 路反而更慢，说明 4 条在途累加器已经接近该路径的饱和点，继续增加
  只会增加加载和寄存器压力。
- 扩展曲线：2 hart 是 1.9×，4 hart 同 cluster 是 3.2×，4 hart 跨
  cluster 是 3.6×，8 hart 是 5.9×。每 hart 从 148 G 降到 111 G，
  下降是渐进的，没有出现“超过 4 个 hart 就完全不再增长”的硬拐点。
- `4spread` 只比 `4same` 高约 13%，说明每 cluster 的共享 IME 不是唯一的
  限制；更可能是 L2 带宽、DDR 或随核数下降的频率。本轮没有读频率、
  DVFS 或温度，无法进一步区分。
- 8 hart 合计 886 G MAC/s 约等于 **1.77 TOPS** 稠密 int4。厂商 60 TOPS
  是 int4 稀疏峰值；即使按稠密 30 TOPS 折算，当前也只到约 6%。

## 6. 边界

- 只测 int4 稠密 GEMM，没有测 int8、FP16 或多类型混合。
- 没有使用 TCM、DMA、双缓冲或软件预取。
- 8 路只试了这一种寄存器分配；`2 A × 4 B` 或分块 K 尚未测试。
- 计时排除了 fork 和校验，但仍包含栅栏写入的几微秒偏差。
- 没有读频率、DVFS 或温度，因此无法把扩展损失归因到具体资源。
- 串口偶尔吞字符，测试断言只看字段存在和 `bad=0`，不比对具体数字。
- QEMU 没有 IME，所有结果只来自板端。

## 7. 复现

```bash
nix develop
./scripts/alien-isolation/test-k3-board.py --build ime-par
Alien:/# ai /tests/imepar
```

日志：

```text
logs/tests/20261201-234542-alien-isolation-ime-par-parallel-a1.log
logs/tests/20261201-234823-alien-isolation-ime-par-parallel-a2.log
logs/tests/20261201-232035-alien-isolation-ime-par-parallel-a1.log
```

前两份是 4 路版本，最后一份是上一轮单累加器版本，保留作为对照。
