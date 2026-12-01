# K3 IME int4 与 FP16

适用硬件：BananaPi BPI-SM10（SpacemiT K3）的 A100 核
适用系统：AlienOS `isolation` 的 K3 shell 镜像
适用工具：`ostool`、U-Boot 2022.10、GCC 16.2 / binutils 2.46
记录时间：2026-12-01
相关文档：[`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md)、
[`k3-ime-microkernel.md`](k3-ime-microkernel.md)、
[`k3-ai-core-bench.md`](k3-ai-core-bench.md)

本文记录 M8-1 的第一部分：在手写编码的 IME 路径上加入 int4 与 FP16，
校验结果并测量单 hart 吞吐。稀疏路径和 BF16 尚未完成。多 hart 扩展见
[`k3-ime-parallel.md`](k3-ime-parallel.md)。

## 1. 结论

- int4 稠密 GEMM 与标量参考完全一致，是三种类型里带载吞吐最高的。
- FP16→FP32 稠密 GEMM 与标量参考完全一致，但峰值和带载吞吐都明显低于整数路径。
- A100 当前默认把 16 位浮点输入解释为 **FP16**，不是 BF16。
- 三种类型的单 hart 峰值：

| 类型 | 峰值 | 128³ GEMM | GEMM / 峰值 |
|---|---|---|---|
| int8 | 913–920 G MAC/s | 23.1–23.8 G MAC/s | 2.6% |
| int4 | 451–460 G MAC/s | 43.9–45.6 G MAC/s | 约 10% |
| FP16 | 90.9–91.8 G MAC/s | 12.0–12.2 G MAC/s | 约 13% |

## 2. 编码

沿用 int8 的 CUSTOM_1 编码方式，用 `.insn` 发射：

| 类型 | 指令 | funct3 | funct7 | Tile | MAC / 指令 |
|---|---|---|---|---|---|
| int4 | `smt.vmadot vd, vs1, vs2, i4` | `011` | `0x61` | 8×32×8 | 2048 |
| FP16 | `smt.vfwmadot vd, vs1, vs2` | `100` | `0x4f` | 8×8×8 | 512 |

```asm
# int4
.insn r 0x2b, 0x3, 0x61, x2, x0, x1
# FP16 -> FP32
.insn r 0x2b, 0x4, 0x4f, x2, x0, x1
```

## 3. 数据布局

### 3.1 int4

- 每个 int4 占 nibble：元素 `2n` 在字节 `n` 的低 4 位，元素 `2n+1` 在高 4 位。
- A tile 8×32，128 字节；B^T tile 8×32，128 字节。
- 累加器 8×8 int32，占两个向量寄存器。

### 3.2 FP16

- A tile 8×8，64 个半精度值，128 字节。
- B^T tile 8×8，128 字节。
- 累加器 8×8 FP32，占两个向量寄存器。
- 输入按 IEEE binary16 解释，累加与输出为 FP32。

### 3.3 格式探针

规范中的 `MCPM.BF16` 控制 16 位浮点格式，但没有给出 CSR 地址。程序用一个小
探针自动判定：

- 构造 A[0][0]=1.0、B[0][0]=1.0 的单 tile。
- 分别按 FP16 与 BF16 写入 1.0，各执行一次指令。
- 只有输出 `[0][0]=1.0` 且其他元素为 0 的格式才算匹配。

板端结果：

```text
IME_PROBE fp16_ok=1 fp16_bits=0x3f800000 fp16_idx=0 \
          bf16_ok=0 bf16_bits=0x40610000 bf16_idx=0
```

`0x40610000` 是 3.515625，正好等于把 FP16 的 1.875 当输入再平方的结果，
说明硬件把 BF16 的输入位模式按 FP16 解释了。因此当前默认格式是 FP16，
BF16 需要设置 `MCPM.BF16=1`，本轮未实现。

## 4. 程序

`user/apps/imetypes`：

1. 读 `vlenb`，不是 128 就退出。
2. int4：生成 128×128 的 A 与 W^T，按 nibble 打包成 8×32 tile；沿 K
   方向累加 4 个 tile；与 i64 标量参考逐元素比较。
3. FP16：先跑格式探针，再生成对应格式的 128×128 A 与 W^T，按 8×8 tile
   沿 K 方向累加 16 个 tile；与 f32 参考比较。
4. 每种类型测 4 路独立累加器的峰值和完整 128³ GEMM。

## 5. 板端结果

三次独立启动：

| 基准 | 第一次 | 第二次 | 第三次 |
|---|---|---|---|
| `int4_peak` | 455.3 G MAC/s | 460.2 G MAC/s | 451.1 G MAC/s |
| `int4_gemm` | 45.6 G MAC/s | 45.3 G MAC/s | 43.9 G MAC/s |
| `half_peak`（FP16） | 91.8 G MAC/s | 90.9 G MAC/s | 91.6 G MAC/s |
| `half_gemm`（FP16） | 12.1 G MAC/s | 12.2 G MAC/s | 12.1 G MAC/s |

正确性：

```text
IME_INT4 dim=128 sum=588601 bad=0
IME_HALF fmt=fp16 dim=128 max_ppm=0 bad=0
```

完整输出：

```text
IME_BENCH int4_peak us=103461 reps=23 macs_s=455282666898 tops_x100=91
IME_BENCH int4_gemm us=100139 reps=2176 macs_s=45570684268 mib_s=6790
IME_BENCH half_peak us=100345 reps=18 macs_s=91843141162 tops_x100=18
IME_BENCH half_gemm us=100023 reps=576 macs_s=12076817851 mib_s=6118
IME_DONE cpu=8 vlenb=128 ok=1
```

## 6. 解释

- int4 的每条指令做 2048 次 MAC，是 int8 的两倍，但峰值只有 int8 的一半，
  折算指令发射率约为 int8 的四分之一。原因可能是 int4 路径每指令周期更长，
  也可能是 4 路累加器不足以隐藏其延迟；本轮没有继续拆分。
- FP16 每指令 512 次 MAC，峰值约为 int8 的十分之一，指令发射率约为 int8
  的五分之一。FP16 的矩阵流水明显慢于整数路径；也可能受 4 路累加器不足
  以隐藏更长延迟的影响，本轮没有拆分。
- 带载 GEMM 的排名与峰值不同：int4 最快，int8 次之，FP16 最慢。原因是
  int4 的 K=32，相同 MAC 数只需要 int8 一半的指令和一半的 tile 加载。
- int4 的 GEMM 达到峰值的约 10%，FP16 约 13%，都高于 int8 的 2.6%。
  这说明当前朴素 tile 循环对 int8 的指令数最敏感，而 int4 的“每指令更多
  MAC”反而更划算。
- 这三种路径都还没有做多 hart、TCM、DMA 或双缓冲。

## 7. 边界

- 只测稠密 int4 与 FP16；4:2 稀疏、block scaling、BF16 未做。
- FP16 的 `MCPM.BF16` 没有配置，BF16 需要后续找 CSR 或厂商做法。
- 单 hart、朴素 128³ tile 循环，没有展开、预打包或双缓冲。
- 没有读取频率、DVFS 或温度。
- QEMU 没有 IME，所有结果只来自板端。
- int4 与 FP16 的峰值可能受 4 路累加器依赖限制；更宽的 ILP 试验留到后续。

## 8. 复现

```bash
nix develop
./scripts/alien-isolation/test-k3-board.py --build ime-types
Alien:/# ai /tests/imetypes
```

日志：

```text
logs/tests/20261201-230358-alien-isolation-ime-types-types-a1.log
logs/tests/20261201-230526-alien-isolation-ime-types-types-a1.log
logs/tests/20261201-230726-alien-isolation-ime-types-types-a1.log
```
