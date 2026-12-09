# K3 IME int8 微内核

适用硬件：BananaPi BPI-SM10（SpacemiT K3）的 A100 核
适用系统：AlienOS `isolation` 的 K3 shell 镜像
适用工具：`ostool`、U-Boot 2022.10、GCC 16.2 / binutils 2.46
记录时间：2026-12-01
相关文档：[`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md)、
[`k3-ai-core-bench.md`](k3-ai-core-bench.md)、
[`k3-vector-context.md`](k3-vector-context.md)

本文记录 M8-0：在 AlienOS 用户态执行 SpacemiT IME int8 矩阵乘指令，
校验结果，并测量单 hart 吞吐。

## 1. 结论

- IME int8 指令可以在 A100 用户态直接执行，不需要修改内核、固件或 CSR。
- 128³ 的 int8 GEMM 与标量参考完全一致。
- 单 hart ILP4 峰值约 913–920 G MAC/s（约 1.8 TOPS），是标准 RVV `dot8`
  的约 298 倍。
- 简单 GEMM 只有约 23.8 G MAC/s，仅达到峰值的 2.6%，说明下一步瓶颈在数据
  搬运与循环结构，而不是 IME 单元本身。

## 2. 为什么手写编码

当前工具链：

```text
GCC      16.2.0
binutils 2.46
```

`-march=help` 能列出 `xsmtvdot 1.0`，但汇编器不认识 `smt.vmadot` 助记符。
SpacemiT IME 规范第 8 章给出了完整编码，因此直接用通用 `.insn` 发射：

```asm
.insn r 0x2b, 0x3, 0x71, x2, x0, x1
```

汇编结果为 `0xE210312B`，等价于：

```text
smt.vmadot v2, v0, v1, i8
```

字段：

| 字段 | 值 | 含义 |
|---|---|---|
| opcode | `0101011` | CUSTOM_1 |
| funct3 | `011` | signed × signed |
| funct7 | `1110001` | bit31=1，DT=11（int8），bit25=1 |
| vd | `x2` | 必须是偶数向量寄存器，结果占 `v2/v3` |
| vs1 | `x0` | 输入 A，`v0` |
| vs2 | `x1` | 输入 B^T，`v1` |

`.insn` 不依赖扩展名和助记符，任何 binutils 都能汇编。

## 3. A100 的 tile

按规范，A100 的 int8 路径为 8 × 16 × 8：

```text
C[8][8] += A[8][16] * B^T[8][16]
```

| 操作数 | 内容 | 大小 |
|---|---|---|
| `vs1` | A，8×16 行主序 | 128 字节，一个向量寄存器 |
| `vs2` | B^T，8×16 行主序 | 128 字节 |
| `vd` | C，8×8 int32 | 64 lane，两个向量寄存器 |
| 每条指令 | 1024 次 MAC | — |

B 以“每个输出列的 16 个权重连续存放”的形式打包，正好是 B^T 的行布局。

## 4. 程序

新增 `user/apps/imecore`：

1. 读 `vlenb`。不是 128 就输出 `IME_SKIP` 并退出，避免在 X100 上按错误
   tile 执行。
2. 生成 128×128 的 A 与 W^T。
3. 按 8×16 和 16×8 分块，A 与 W 各 16 KiB。
4. 对每个 8×8 输出块，沿 K 方向执行 8 条 IME，累加后写出。
5. 与 i64 标量参考逐元素比较。
6. 三个基准：
   - `peak_dep`：单条累加链，测依赖延迟。
   - `peak_ilp4`：4 组独立累加器，测 IME 发射吞吐。
   - `gemm`：完整 128³ GEMM，含 tile 加载、累加和写回。

汇编核心：

```asm
    vsetvli t0, zero, e32, m2, ta, ma
    vmv.v.i v2, 0
    vsetvli t0, zero, e8, m1, ta, ma
1:
    vle8.v v0, (t4)
    vle8.v v1, (t5)
    .insn r 0x2b, 0x3, 0x71, x2, x0, x1
    addi t4, t4, 128
    addi t5, t5, 128
    addi t6, t6, -1
    bnez t6, 1b
```

## 5. 板端结果

正确性：

```text
IME_CORE cpu=10 vlenb=128 mask=0xff00
IME_GEMM dim=128 sum=4952969 scalar=4952969 bad=0 cpu=10 vlenb=128
```

三次独立启动的基准：

| 基准 | 第一次 | 第二次 | 第三次 |
|---|---|---|---|
| `peak_dep` | 225.9 G MAC/s | 227.9 G MAC/s | 229.0 G MAC/s |
| `peak_ilp4` | 913.5 G MAC/s | 913.9 G MAC/s | 919.6 G MAC/s |
| `gemm` | 23.1 G MAC/s | 23.8 G MAC/s | 23.5 G MAC/s |

换算：

| 指标 | `peak_dep` | `peak_ilp4` | `gemm` |
|---|---|---|---|
| TOPS / hart | 0.45 | 1.83 | 0.048 |
| 相对标准 RVV `dot8`（3.07 G MAC/s） | 约 74× | 约 298× | 约 7.8× |
| 达到 ILP4 峰值的比例 | 25% | 100% | 2.6% |

完整输出：

```text
IME_BENCH peak_dep us=103341 reps=23 macs_s=227905671514 tops_x100=45
IME_BENCH peak_ilp4 us=103081 reps=23 macs_s=913922061291 tops_x100=182
IME_BENCH gemm us=101358 reps=1152 macs_s=23835504883 mib_s=6393
IME_DONE cpu=10 vlenb=128 ok=1
```

## 6. 解释

- 单链 `peak_dep` 只有 ILP4 的四分之一，说明 IME 累加器有约 4 条指令的
  依赖延迟；真实内核必须同时维护多个独立输出块。
- `peak_ilp4` 约 913–920 G MAC/s，即每秒约 0.9 G 条 IME 指令。若按 2 GHz
  估算，约每 2.2 周期一条；实际时钟未知，本文不拆分时钟与发射率。
- GEMM 只有峰值的 2.6%。每个 tile 需要 16 次 128 字节加载、8 条 IME 和
  一次 256 字节写回，循环与指针开销远大于计算。一个 128³ GEMM 约 88 µs，
  2048 条 IME 平均每条约 43 ns。
- 标准 RVV 的结论没有变化：A100 普通向量路径不适合作为吞吐主力；IME 才是。
- 8 hart 线性外推，`peak_ilp4` 约 14.6 TOPS int8 稠密。60 TOPS 属于
  INT4 + 4:2 稀疏 + 高利用率路径，不能由当前稠密 int8 微内核直接达到。

## 7. 边界

- 本文只测 int8 稠密路径；int4 与 FP16 见
  [`k3-ime-data-types.md`](k3-ime-data-types.md)。BF16、稀疏和 block
  scaling 仍未测。
- 只用了单 hart，没有测 8 个 A100 的并行扩展和共享单元争用。
- `peak_ilp4` 使用常驻寄存器的相同操作数，不代表真实负载。
- GEMM 是朴素的 128³ tile 循环，没有展开、预打包、双缓冲或 TCM。
- 没有使用 TCM、DMA 或任何缓存控制指令。
- 没有读取频率、DVFS 或温度。
- QEMU 没有 IME，所有结果只来自板端。
- 非法指令会走内核 panic 路径，没有为 IME 做任务级异常恢复。

## 8. 复现

```bash
nix develop

# 构建并运行
./alien-isolation/scripts/test-k3-board.py --build ime-core

# 板端手动运行
Alien:/# ai /tests/imecore
```

日志：

```text
logs/tests/20261201-224803-alien-isolation-ime-core-ime-a1.log
logs/tests/20261201-225127-alien-isolation-ime-core-ime-a1.log
logs/tests/20261201-225521-alien-isolation-ime-core-ime-a1.log
```
