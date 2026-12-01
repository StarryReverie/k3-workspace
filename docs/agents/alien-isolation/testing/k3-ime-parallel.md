# K3 IME 多 hart 并行 GEMM

适用硬件：BananaPi BPI-SM10（SpacemiT K3）的 8 个 A100 核
适用系统：AlienOS `isolation` 的 K3 shell 镜像
适用工具：`ostool`、U-Boot 2022.10、GCC 16.2 / binutils 2.46
记录时间：2026-12-01
相关文档：[`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md)、
[`k3-ime-microkernel.md`](k3-ime-microkernel.md)、
[`k3-ime-data-types.md`](k3-ime-data-types.md)

本文记录 M8-3：把 int4 IME GEMM 扩展到 8 个 A100 hart，验证调度、
亲和性与扩展效率。

## 1. 结论

- 8 个 A100 hart 可以同时运行 IME int4 GEMM，结果全部正确。
- 单 hart 约 45.4–45.8 G MAC/s，8 hart 合计约 324–328 G MAC/s。
- 相对单 hart 的扩展比为 **7.07×–7.21×**。
- 计时包含 fork 与启动开销，实际每 hart 效率约为 88%–90%。

## 2. 程序

新增 `user/apps/imepar`：

1. 读 `vlenb`，不是 128 就退出。
2. 生成 128×128 的 A 与 W^T，按 int4 nibble 打包成 8×32 tile。
3. 父任务先绑定到 hart 8，校验一次完整 GEMM，再测 `REPS=16384` 次
   单 hart GEMM，输出 `PAR_SINGLE`。
4. 父任务把掩码放宽到 `0xff00`，fork 7 个子任务；每个子任务继承 A100
   掩码后绑定到 hart 9–15。
5. 每个子任务先校验一次结果，再跑同样次数的 GEMM；成功时不打印，
   只通过退出码汇报，避免 8 个任务同时写串口造成行交织。
6. 父任务在 hart 8 上跑同样次数，然后 `waitpid` 所有子任务，串行输出
   `PAR_CHILD pid=... code=...` 和 `PAR_DONE`。

单次 GEMM 是 128³ = 2097152 次 MAC。总工作量：

```text
8 hart × 16384 次 × 2097152 MAC = 274.9 G MAC
```

## 3. 板端结果

两次独立启动：

| 指标 | 第一次 | 第二次 |
|---|---|---|
| 单 hart | 45.8 G MAC/s | 45.4 G MAC/s |
| 8 hart 合计 | 324.1 G MAC/s | 327.6 G MAC/s |
| 扩展比 | 7.07× | 7.21× |
| 并行墙钟 | 848 ms | 839 ms |
| 子任务 | 全部 code=0 | 全部 code=0 |

样例：

```text
PAR_SINGLE reps=16384 us=750231 macs_s=4579887... 
PAR_CHILD pid=4 code=0
...
PAR_DONE harts=8 reps=16384 us=848100 macs_s=324110254620 \
         scaling_x100=707 bad=0 ok=1
```

扩展比按父任务墙钟计算，包含 fork、子任务启动和结果汇总，因此低于
理想的 8.0×。按单 hart 吞吐折算，每 hart 有效吞吐约 40.5–41.0 G MAC/s。

## 4. 解释

- 8 个 A100 hart 可以真正并行执行 IME，调度器和亲和性没有把任务串行化。
- 扩展损失主要来自 fork/启动和共享 L2；本轮没有用 barrier 把启动阶段
  从计时窗口里剔除。
- int4 GEMM 的每 hart 工作集约 96 KiB，4 个 hart 共享 1 MiB L2，理论上
  可以放下；仍可能存在 L2 带宽争用。
- 8 hart 合计约 0.65 TOPS int4 稠密，距离 60 TOPS 仍远；后者需要稀疏、
  更大 tile、TCM/DMA 和更高利用率。

## 5. 边界

- 只测 int4 稠密 GEMM，没有测 int8、FP16 或多数据类型混合。
- 没有使用 TCM、DMA、双缓冲或 barrier。
- 计时包含 fork 与启动开销，不是纯计算扩展曲线。
- 只测 8 hart；没有 1/2/4 hart 的中间点。
- 没有读取频率、DVFS 或温度。
- QEMU 没有 IME，所有结果只来自板端。

## 6. 复现

```bash
nix develop
./scripts/alien-isolation/test-k3-board.py --build ime-par
Alien:/# ai /tests/imepar
```

日志：

```text
logs/tests/20261201-232035-alien-isolation-ime-par-parallel-a1.log
logs/tests/20261201-232201-alien-isolation-ime-par-parallel-a2.log
```
