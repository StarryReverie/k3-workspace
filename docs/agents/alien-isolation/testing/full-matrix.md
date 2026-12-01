# 干净构建与全矩阵

适用硬件：主机、QEMU `virt`、BananaPi（SpacemiT K3）
适用系统：AlienOS `isolation`
适用工具：`nightly-2024-10-25`、QEMU 9 及以上
记录时间：2026-11-24（M6）；2026-12-01（M7 追加）
相关文档：[`qemu-matrix.md`](qemu-matrix.md)、[`k3-shell.md`](k3-shell.md)、
[`k3-storage.md`](k3-storage.md)、[`domain-recovery.md`](domain-recovery.md)、
[`../plan/roadmap.md`](../plan/roadmap.md)

本文记录 M6 的干净构建与完整回归结果。

## 1. 清理范围

```bash
rm -rf alien-isolation/build \
       alien-isolation/target \
       alien-isolation/domains/target \
       alien-isolation/domains/common/*/target
```

这清掉了内核、用户程序、域与所有镜像。第三方 crate 仍来自本地 Cargo
缓存或网络，因此这不是完全离线验证；`setup/vendoring.md` 已说明该边界。

## 2. 结果

| 项目 | 命令 | 结果 |
|---|---|---|
| PCIe 单元测试 | `cargo test -p pci-core` | 6 passed |
| QEMU 矩阵 | `test-qemu.py --build all` | 7/7 |
| K3 矩阵 | `test-k3-shell.py --build all` | 6/6 |
| 板端 2 核 | `boot-k3-board.py` + smp-2 镜像 | 通过 |
| 板端 8 核 | `boot-k3-board.py` + smp-8 镜像 | 通过（重试一次） |

### 2.1 QEMU 7 场景

```text
PASS smp-1
PASS smp-2
PASS smp-4
PASS smp-8
PASS disk-load
PASS blk-crash
PASS block-swap
```

前五个是 M1 基线，后两个是 M6 新增的隔离性场景，机制见
[`domain-recovery.md`](domain-recovery.md)。

### 2.2 K3 6 场景

```text
PASS k3-shell-1
PASS k3-shell-2
PASS k3-shell-8
PASS k3-nvme-1
PASS k3-nvme-2
PASS k3-nvme-8
```

这六个场景跑在高地址 QEMU 上，使用 K3 平台配置与 NVMe 测试镜像。

### 2.3 板端证据

2 核与 8 核都在真实 K3 板卡上启动，PCIe 仍为 Link down 降级，SD 卡读取正常：

```text
Boot hart 0
K3 PCIe: iATU unrolled
K3 PCIe: port=0 link down, PHY_AHB_LINK_STS=0xe000000, skip NVMe
SDHCI: partition lba=8192 blocks=62325760 (30432 MiB)
fatfs mount success
M6_BOARD:alien k3 sd mount ok
M6_BOARD8:alien k3 sd mount ok
```

## 3. 8 核串口丢行

第一次跑 `k3-nvme-8` 时断言 `hart 6 start...` 超时，但该 hart 实际已经运行：

```text
[6] line 32, file kernel/src/panic.rs: Test panic
[6] Test no panic...
```

原因是八个 hart 同时输出时，`hart 6 start...` 这一行被串口丢弃或与相邻行
粘连。板端 8 核日志里也有类似现象。

测试侧改为 `QemuSession.wait_for_harts`：每个 hart 只要出现
`hart N start...` 或 `[N] Test no panic...` 之一，就认为启动成功。QEMU 与
K3 两个测试脚本共用该判定。

## 4. 板端基础设施

8 核第一次启动失败，串口停在 U-Boot 网络阶段：

```text
EQOS_DMA_MODE_SWR stuck
serial websocket read failed: Connection reset
```

内核尚未加载，属于已知的板卡会话抖动。重试同一镜像后通过，因此不计入代码
失败。

## 5. 结论

- 干净构建可以从空 `target/` 与 `build/` 完成，无缺失文件。
- QEMU 7 场景、K3 6 场景、`pci-core` 6 个单元测试全部通过。
- 板端 2/8 核启动、SD 读取与 PCIe 降级保持 M4/M5B 的行为。
- 两个新增场景确实覆盖了域 panic 恢复与热替换，不是空断言。

## 6. SD/FAT 写改动回归

M6 之后新增可选 SD/FAT 写支持，重新跑了相关矩阵：

| 项目 | 结果 |
|---|---|
| QEMU 矩阵（新增 `fat-write`） | 8/8；`smp-8` 首次 readiness 超时，重试通过 |
| K3 高地址 QEMU | 6/6 |
| 板端 SD 写 | 写入、读回、重启持久化、删除均通过 |
| 板端读取回归 | 原有 `HELLO.TXT` 仍可读 |

这不是一次清空 `target/` 的全量干净构建，而是基于现有构建目录的增量验证。
QEMU `fat-write` 会在 QEMU 退出后由主机检查 `sdcard.img` 中的
`wtest.txt`；板端细节见 [`k3-storage.md`](k3-storage.md)。

板端回归已固化为 `scripts/alien-isolation/test-k3-board.py`，覆盖诊断、
shell、SD 读取、PCIe 降级与可选写；本次 `diag-2`、`shell-8`、
`storage-read`、`pcie-fallback`、`storage-write` 均通过，已知会话抖动由
脚本重试。记录见 [`k3-board-suite.md`](k3-board-suite.md)。

## 7. M7-0 到 M7-3 AI 核心诊断、绑定、向量与计算

2026-11-30 增加 `K3_SMP=16` 诊断路径，确认 A100 可以被 AlienOS 启动：

| 项目 | 结果 |
|---|---|
| 板端 `ai-16` | 通过；hart 8–15 输出 `class=A100 vlenb=128`，`K3_SMP_READY=16` |
| 板端 `ai-bind` | 通过；普通任务 `cpu=0 mask=0x1`，AI 任务 `cpu=14 mask=0xff00` |
| 板端 `ai-reject` | 通过；8 核镜像返回 `AI_BIND_FAILED ret=-22` |
| 板端 `vstate` | 通过；X100 `vlenb=32`，A100 `vlenb=128` |
| 板端 `vbind` | 通过；使用向量后跨类绑定返回 `EINVAL` |
| 板端 `ai-core` | 通过；`sum8=-2237002` 在两类核一致 |
| 板端 `ai-preempt` | 通过；A100 抢占空档约 101 ms |
| 板端 `diag-2` | 通过 |
| 板端 `shell-2` | 通过 |
| 板端 `storage-read` | 通过（M7-2 记录；M7-3 本轮跳过） |
| QEMU K3 `k3-1/2/8` | 3/3 |
| QEMU 基线 8 场景 | 8/8 |
| K3 shell QEMU `1/2/8` + NVMe | 6/6 |
| QEMU `k3-v-256/1024` | 2/2 |

板端标准 RVV 基线（单核，100 ms 窗口）：

| 内核 | X100 | A100 |
|---|---|---|
| `dot8` | 6.22 G MAC/s | 3.07 G MAC/s |
| `fma32` | 1.64 GFLOP/s | 0.84 GFLOP/s |
| `dot8_scalar` | 0.80 G MAC/s | 0.13 G MAC/s |

详细方法、原始输出与限制见
[`k3-ai-core-bench.md`](k3-ai-core-bench.md)。

X100 的 `vlenb` 为 32，A100 为 128。M7-1 的 `sched_setaffinity` /
`getcpu` 与 `ai`/`whereami` 记录与命令见
[`k3-ai-cores.md`](k3-ai-cores.md)。

## 8. M8-0 IME int8 微内核

2026-12-01 在 A100 上执行手写编码的 `smt.vmadot`：

| 项目 | 结果 |
|---|---|
| 板端 `ime-core` | 通过；`IME_GEMM sum=4952969` 与标量一致 |
| `peak_dep` | 226–229 G MAC/s |
| `peak_ilp4` | 913–920 G MAC/s（约 1.8 TOPS / hart） |
| 128³ GEMM | 23.1–23.8 G MAC/s |
| 相对标准 RVV `dot8` | ILP4 约 298×，GEMM 约 7.8× |
| GEMM / ILP4 峰值 | 约 2.6% |

IME 指令在用户态直接可用，不需要改内核或固件。GEMM 的主要限制是 tile
加载、指针运算和循环结构，而不是 IME 单元。详细编码、方法与限制见
[`k3-ime-microkernel.md`](k3-ime-microkernel.md)。

## 9. M8-1a int4 与 FP16

| 项目 | 结果 |
|---|---|
| 板端 `ime-types` | 通过；int4 `sum=588601`，FP16 `max_ppm=0` |
| int4 峰值 | 451–460 G MAC/s |
| int4 128³ GEMM | 43.9–45.6 G MAC/s |
| FP16 峰值 | 90.9–91.8 G MAC/s |
| FP16 128³ GEMM | 12.0–12.2 G MAC/s |
| 16 位浮点默认格式 | FP16；BF16 需要 `MCPM.BF16=1` |

int4 的带载吞吐高于 int8，因为 K=32，相同 MAC 数只需一半指令与一半 tile
加载。FP16 的峰值和带载吞吐都明显低于整数路径。详细编码与限制见
[`k3-ime-data-types.md`](k3-ime-data-types.md)。

## 10. M8-3 int4 GEMM 分块与扩展

| 项目 | 结果 |
|---|---|
| 板端 `ime-par` | 通过；三次独立启动，1/2/4/8 hart 全部 `bad=0` |
| 单 hart 单累加器 | 45.2–46.6 G MAC/s |
| 单 hart 4 路累加器 | 147.8–151.3 G MAC/s（3.2×） |
| 单 hart 8 路累加器 | 59.4–64.9 G MAC/s（正确但更慢） |
| 8 hart 合计 | 880.7–886.6 G MAC/s（约 1.77 TOPS 稠密 int4） |
| 扩展比 | 5.82×–5.99× |
| 4 hart 同 cluster | 477.7–480.5 G MAC/s |
| 4 hart 跨 cluster | 535.7–543.5 G MAC/s |

计时已用管道栅栏排除 fork、COW 与校验。详细方法、日志与限制见
[`k3-ime-parallel.md`](k3-ime-parallel.md)。
