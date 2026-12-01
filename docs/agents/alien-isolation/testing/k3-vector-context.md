# K3 向量上下文

适用硬件：BananaPi BPI-SM10（SpacemiT K3）
适用系统：AlienOS `isolation` 的 K3 shell 镜像
适用工具：`ostool`、U-Boot 2022.10、QEMU 11
记录时间：2026-12-01
相关文档：[`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md)、
[`k3-ai-cores.md`](k3-ai-cores.md)、[`k3-board-suite.md`](k3-board-suite.md)

本文记录 M7-2：为用户任务启用 RVV，保存/恢复每个任务的向量状态，并在
X100 与 A100 上验证时间片切换。

## 1. 目标

- 用户任务可以执行标准 RVV 指令。
- 每个任务的 `v0–v31`、`vl`、`vtype`、`vstart`、`vcsr`、`fcsr` 在
  trap 和调度后保持正确。
- 任务未使用向量时不分配 4 KB 状态，不产生额外保存开销。
- 任务使用过向量后，禁止跨 X100/A100 迁移。
- 补全浮点寄存器保存，避免 RVV/FP 混合任务互相破坏状态。

## 2. 实现

### 2.1 TrapFrame 与用户状态

- 新任务初始化时设置 `sstatus.VS = Initial` 与 `sstatus.FS = Initial`。
- `TrapFrame` 从只保存 `fs0/fs1` 扩展为 `fs0–fs11` 与 `fcsr`。
- `trampoline.asm` 更新保存/恢复偏移，用户进入内核时完整保存浮点状态。

### 2.2 每任务向量状态

`TaskMetaExt` 增加：

```text
vector_state: Option<Box<VectorState>>
vector_used: bool
```

`VectorState`：

- `data: Box<VectorData>`，`VectorData` 为 64 字节对齐的 4 KiB 缓冲区。
- `csrs: VectorCsrs`，保存 `vl`、`vtype`、`vstart`、`vcsr`、`fcsr`。
- 首次使用向量时惰性分配；从未使用 RVV 的任务没有这 4 KiB。

`kernel/src/trap/vector.asm`：

- `save_vector_state` 保存 CSR 与 `v0–v31`。
- `restore_vector_state` 通过 `vsetvl` 恢复 `vl/vtype`，再恢复
  `vstart/vcsr/fcsr` 与 `v0–v31`。
- 每组 8 个向量寄存器，按 1024 字节步长存放，覆盖 VLEN 256 与 1024。

### 2.3 trap 路径

`user_trap_vector`：

1. 设置内核 trap 入口。
2. 若 `sstatus.VS == Dirty`，保存当前任务向量状态并置 `vector_used`。
3. 处理 syscall / 中断 / page fault。
4. 返回用户态前恢复向量状态。
5. `trap_return` 恢复 GPR、FP 与 `sstatus`。

`execve` 清除旧任务向量状态；clone 子任务从干净状态开始，并把
`TrapFrame.sstatus.VS` 重置为 `Initial`，避免继承父任务的 Dirty 位却没有
对应缓冲区。

### 2.4 跨核类迁移限制

`set_task_affinity` 在更新掩码前检查 `vector_used`：

- 未使用向量：允许在同类或跨类迁移。
- 使用过向量：只允许在同一核类内修改掩码。
- 跨 X100/A100：返回 `EINVAL`。

## 3. 板端结果

### 3.1 vstate

`vstate` 先 fork 一个子任务，父子任务分别写入不同向量值，各让出 200 次，
再读回并校验。

X100：

```text
VSTATE_OK pid=3 cpu=0 vlenb=32 vl=4
VSTATE_OK pid=4 cpu=0 vlenb=32 vl=4
VSTATE_DONE cpu=0 vlenb=32
```

A100：

```text
VSTATE_OK pid=3 cpu=10 vlenb=128 vl=16
VSTATE_OK pid=4 cpu=11 vlenb=128 vl=16
VSTATE_DONE cpu=8 vlenb=128
```

这说明 X100 的 256 bit 向量状态和 A100 的 1024 bit 向量状态都能在上下文
切换后保持，且两个任务没有串值。

日志：

```text
logs/tests/20261201-013016-alien-isolation-vstate-vstate-a1.log
```

### 3.2 vbind

`vbind` 先执行向量指令，再尝试绑定到另一核类：

```text
VBIND_REJECT cpu=0 ret=-22
VBIND_REJECT cpu=9 ret=-22
```

`-22` 是 `EINVAL`。X100 任务使用向量后不能去 A100，A100 任务也不能回
X100。

日志：

```text
logs/tests/20261201-013016-alien-isolation-vbind-vbind-a2.log
```

### 3.3 QEMU V CPU

`run-k3-shell-qemu.sh` 新增 `--cpu` / `QEMU_CPU`，可用：

```bash
QEMU_CPU='rv64,v=true,vlen=1024' \
  ./scripts/alien-isolation/run-k3-shell-qemu.sh --smp 16 \
  --out alien-isolation/build/k3-shell/smp-16
```

QEMU 16 核全部是 X100，没有 A100，因此 `ai` 只是把任务限制到 hart 8–15。
`vstate` 在两种掩码下都通过，说明 set/get affinity、trap 和向量保存/恢复
路径可用：

```text
VSTATE_OK pid=3 cpu=14 vlenb=128 vl=16
VSTATE_OK pid=4 cpu=14 vlenb=128 vl=16
VSTATE_DONE cpu=14 vlenb=128
VSTATE_OK pid=3 cpu=9 vlenb=128 vl=16
VSTATE_OK pid=4 cpu=12 vlenb=128 vl=16
VSTATE_DONE cpu=12 vlenb=128
```

串口并发时可能出现行粘连，板端断言使用 `VSTATE_DONE cpu=...` 与
`vlenb=...` 分开匹配，不要求整行完全连续。

## 4. 回归结果

| 测试 | 结果 | 说明 |
|---|---|---|
| 板端 `vstate` | 通过 | X100、A100 向量状态保持 |
| 板端 `vbind` | 通过 | 使用向量后跨类绑定被拒绝 |
| 板端 `storage-read` | 通过 | trap 与 FP 改动未破坏 SD/FAT |
| QEMU 基线 8 场景 | 8/8 | 含 `fat-write`、`blk-crash`、`block-swap` |
| K3 shell QEMU 6 场景 | 6/6 | 含 1/2/8 核与 NVMe |
| QEMU V CPU `vstate` | 通过 | `vlen=1024`，`vlenb=128` |

## 5. 边界

- clone 子任务不继承父任务向量寄存器，而是从干净状态开始；这是当前实现
  的明确限制。
- 跨类迁移限制基于 `vector_used`，只在任务真正触发过向量 trap 后生效。
- QEMU 没有 A100，所有 QEMU 结果只验证机制，不验证 A100。
- IME int8 已由 M8-0 验证；int4、FP16/BF16、稀疏、TCM、DMA 与真实模型
  运行时仍未验证。
- A100 外部中断仍未单独初始化；向量测试只依赖 SBI timer 和 syscall。

## 6. 下一步

M7-3 已完成：标准 RVV 计算、A100 性能基线与抢占验证记录见
[`k3-ai-core-bench.md`](k3-ai-core-bench.md)。完整规划见
[`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md)。
