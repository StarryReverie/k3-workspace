# K3 A100 诊断启动

适用硬件：BananaPi BPI-SM10（SpacemiT K3）
适用系统：AlienOS `isolation` 的 K3 诊断镜像
适用工具：`ostool`、U-Boot 2022.10、OpenSBI `k3-br-v1.0.0`
记录时间：2026-11-30
相关文档：[`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md)、
[`k3-board.md`](k3-board.md)、[`k3-board-suite.md`](k3-board-suite.md)、
[`k3-qemu.md`](k3-qemu.md)

本文记录 M7-0：让 AlienOS 诊断镜像启动 K3 的全部 16 个 hart，并确认
A100（hart 8–15）可以被启动、分类和读取 `vlenb`。本阶段不启动域，也不运行
AI 任务。

## 1. 目标

- 用 `K3_SMP=16` 启动 X100 的 hart 0–7 与 A100 的 hart 8–15。
- 从控制 DTB 识别两类核，打印每个 hart 的类别。
- 读取 `vlenb`，确认 X100 与 A100 的向量长度差异。
- 在所有 secondary 到齐后输出 `K3_SMP_READY=16`。
- 保持原有 1/2/8 核路径不变。

## 2. 实现内容

| 位置 | 改动 |
|---|---|
| `domain-lib/config/src/lib.rs` | `MAX_CPU_NUM` 从 8 改为 16，覆盖 X100 与 A100 |
| `base/platform/src/common_riscv/basic.rs` | 新增 `CpuTopology` / `CpuClass`，解析 DTB 的 CPU 节点 |
| `base/platform/src/common_riscv/vector.rs` | 新增 `read_vlenb`，临时打开 `sstatus.VS` 后读取 `vlenb` |
| `base/platform/src/lib.rs` | 初始化 CPU topology，维护在线掩码；K3 上 `hart_start` 失败不再直接 panic |
| `kernel/src/main.rs` | 诊断路径打印 hart、核类和 `vlenb`，等待所有 hart 后输出 `K3_SMP_READY` |
| `scripts/alien-isolation/test-k3-board.py` | 新增 `ai-16` 场景 |

核类识别顺序：

1. 设备树 `cpu-ai = "true"`。
2. `compatible` 包含 `spacemit,a100`。
3. 在真实 K3 上，`riscv,isa` 含 `v` 且不含 `h` 判为 A100；X100 含 `h`。

第 3 条是必要的，因为板端控制 DTB 的 A100 节点只有：

```text
compatible = "riscv";
riscv,isa = "rv64imafdcv";
```

没有厂商 DTS 中的 `cpu-ai` 和 `spacemit,a100`。

## 3. 板端结果

构建与执行：

```bash
nix develop
K3_SMP=16 ./scripts/alien-isolation/build-k3.sh --mode diag --smp 16
./scripts/alien-isolation/test-k3-board.py --build --attempts 3 ai-16
```

串口关键输出：

```text
SMP:    16
[0] Boot hart 0
[0] hart 0 class=X100 vlenb=32
[0] K3_BOOT_OK
[2] hart 2 start... class=X100 vlenb=32
...
[7] hart 7 start... class=X100 vlenb=32
[8] hart 8 start... class=A100 vlenb=128
[9] hart 9 start... class=A100 vlenb=128
[10] hart 10 start... class=A100 vlenb=128
[11] hart 11 start... class=A100 vlenb=128
[12] hart 12 start... class=A100 vlenb=128
[13] hart 13 start... class=A100 vlenb=128
[14] hart 14 start... class=A100 vlenb=128
[15] hart 15 start... class=A100 vlenb=128
[0] K3_SMP_READY=16
```

结论：

- OpenSBI 的 SBI HSM 路径允许 AlienOS 启动 A100，不需要修改固件。
- X100 的 `vlenb` 为 32 字节（VLEN 256），A100 为 128 字节（VLEN 1024）。
- 16 个 hart 全部到齐，`ai-16` 场景一次通过。

日志：

```text
logs/tests/20261130-234534-alien-isolation-ai-16-boot-a1.log
```

## 4. 回归结果

| 测试 | 结果 | 说明 |
|---|---|---|
| K3 高地址 QEMU `k3-1/2/8` | 3/3 通过 | 原有诊断路径保持 |
| QEMU 基线 8 场景 | 8/8 通过 | 含 `fat-write`、`blk-crash`、`block-swap` |
| K3 shell QEMU `1/2/8` | 3/3 通过 | 域与 shell 正常 |
| 板端 `diag-2` | 通过 | 2 核诊断未回归 |
| 板端 `shell-2` | 通过 | 域构建与 shell 未受 `MAX_CPU_NUM=16` 影响 |
| 板端 `storage-read` | 通过 | SD/FAT 读取未回归 |
| 板端 `ai-16` | 通过 | 16 hart，A100 全部启动 |

QEMU 16 核诊断也通过，`K3_SMP_READY=16`。QEMU 默认 CPU 不带 V，
因此 `vlenb=0`、全部为 `X100`；用 `-cpu rv64,v=true,vlen=1024` 单独验证时，
`vlenb=128`，说明 `read_vlenb` 的 `sstatus.VS` 打开与恢复路径可用。

## 5. 边界

- 本阶段只验证诊断启动；没有 AI 任务、A100 调度、向量上下文或 IME2。
- `K3_SMP=16` 会启动全部 16 个 hart；尚未实现“默认 8 个 X100 + 按需 A100”。
- A100 的外部中断没有单独验证；诊断路径只依赖 SBI timer/console。
- `MAX_CPU_NUM=16` 已影响域侧数组，但当前仅验证到 shell 启动，不等于
  A100 上的域运行已经准备好。
- `read_vlenb` 依赖 `sstatus.VS` 可用；在没有 V 的 hart 上返回 `None`。

## 6. 下一步

M7-1：核类掩码、默认 X100 调度、`sched_setaffinity` / `getcpu`、`ai` 工具。
完整规划见 [`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md)。
