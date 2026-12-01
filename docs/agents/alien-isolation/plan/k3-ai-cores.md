# K3 AI 核心适配规划

日期：2026-11-30
状态：M7-0 到 M7-3 已完成，M8-0、M8-1a、M8-3 已完成，M8-1b/M8-2 待开始
范围：把 SpacemiT K3 的 8 个 A100 核纳入 AlienOS `isolation`，先做到可启动、
可识别、可绑定、可运行标准 RVV；IME2、TCM 与 60 TOPS 单独列项

相关文档：[`roadmap.md`](roadmap.md)、[`../setup/k3-platform.md`](../setup/k3-platform.md)、
[`../testing/k3-board-suite.md`](../testing/k3-board-suite.md)、
[`../testing/k3-ai-cores.md`](../testing/k3-ai-cores.md)

## 1. 结论

K3 没有独立 NPU。它的“AI 核心”是 8 个 A100 RISC-V 核，编号 hart 8–15。
A100 不是通过 MMIO 提交任务的加速器，而是可以直接运行 RISC-V 线程的 CPU 核。
因此适配重点不在“写一个 NPU 驱动”，而在 TCB 的启动、核类识别、调度亲和性、
向量上下文和用户态绑定接口。

当前 AlienOS 只使用 X100（hart 0–7），A100 完全没有启动。要先把 A100 变成
可用核，再谈 IME2 和模型推理。

本文把这一阶段暂称 M7，分为：

| 阶段 | 状态 | 目标 | 工作量 |
|---|---|---|---|
| M7-0 | 已完成 | 16 hart 诊断启动，确认 A100 可被 AlienOS 启动 | 0.5–1 天 |
| M7-1 | 已完成 | 核类识别、默认掩码、AI 绑定接口 | 1–2 天 |
| M7-2 | 已完成 | 向量上下文保存/恢复 | 2–4 天 |
| M7-3 | 已完成 | AI 测试程序、性能基线与板端回归 | 1–2 天 |
| M7-4 | 单独立项 | IME2、TCM、DMA 与真实 AI 运行时 | — |

M7 收尾后新增 M8，专门验证 A100 的 AI 指令路径：

| 阶段 | 状态 | 目标 | 工作量 |
|---|---|---|---|
| M8-0 | 已完成 | 手写编码 IME int8 微内核与吞吐基线 | 1–2 天 |
| M8-1a | 已完成 | int4 与 FP16 稠密路径 | 1–2 天 |
| M8-1b | 待开始 | BF16、4:2 稀疏与 block scaling | 1–2 天 |
| M8-2 | 待开始 | TCM 发现、映射与带宽 | 2–4 天 |
| M8-3 | 已完成 | 寄存器分块与 8 hart GEMM 扩展 | 3–5 天 |
| M8-4 | 单独立项 | 真实 AI 运行时 | — |

M7-0 已确认 A100 可以通过 SBI HSM 启动，M7-1 已确认任务可以显式绑定到
A100，M7-2 已确认 RVV 状态可以在 X100 与 A100 上跨 trap 保持，M7-3 已确认
标准 RVV 计算在两类核上结果一致，且 A100 可以被定时器抢占。记录见
[`../testing/k3-ai-cores.md`](../testing/k3-ai-cores.md)、
[`../testing/k3-vector-context.md`](../testing/k3-vector-context.md) 与
[`../testing/k3-ai-core-bench.md`](../testing/k3-ai-core-bench.md)。

M7 到此收尾。M8-0 已进一步确认：IME int8 指令可以在 A100 用户态直接执行，
128³ GEMM 结果与标量参考一致；单 hart 峰值约 914 G MAC/s，是标准 RVV
`dot8` 的约 298 倍。记录见
[`../testing/k3-ime-microkernel.md`](../testing/k3-ime-microkernel.md)。

M8-1a 又补上了 int4 与 FP16：两者结果都与标量参考一致，int4 的 GEMM
带载吞吐最高，FP16 最低；A100 默认 16 位浮点格式是 FP16，BF16 需要配置
`MCPM`。记录见 [`../testing/k3-ime-data-types.md`](../testing/k3-ime-data-types.md)。

M8-3 先用 4 路累加器把单 hart int4 GEMM 从 45–47 G MAC/s 提到
148–151 G MAC/s（约 3.2×），再用管道栅栏测 1/2/4/8 hart：8 hart 合计
881–887 G MAC/s（约 1.77 TOPS 稠密 int4），扩展比 5.8–6.0×。8 路版本
结果正确但更慢，4 路是当前最优。记录见
[`../testing/k3-ime-parallel.md`](../testing/k3-ime-parallel.md)。

继续提升吞吐的下一个瓶颈是 TCM、BF16 与稀疏路径；真实运行时仍需要
单独立项。

## 2. 硬件事实

### 2.1 K3 的两种核

| 项目 | X100（hart 0–7） | A100（hart 8–15） |
|---|---|---|
| 定位 | 高性能通用计算 | AI / 高吞吐向量计算 |
| 微架构 | 4 发射、乱序 | AI-first，面向算子并行与数据局部性 |
| 最大频率 | 2.4 GHz | 2.0 GHz |
| VLEN | 256 bit | 1024 bit |
| 向量寄存器状态 | 32 × 32 B = 1 KB | 32 × 128 B = 4 KB |
| Hypervisor | 有 H 扩展 | **无 H 扩展** |
| L1 | 64 KB I + 64 KB D | 32 KB I + 32 KB D |
| L2 | 4 MB / cluster | 1 MB / cluster |
| 专用存储 | — | 1.5 MB scratchpad / cluster |
| 矩阵扩展 | IME1 | IME1 + IME2 |

K3 整体标称 130 KDMIPS、60 TOPS。60 TOPS 是 A100 在 INT4 稀疏下的峰值，
不是普通 RVV 代码可达到的性能。

### 2.2 A100 的能力与限制

- A100 是 RVA23 兼容的 RISC-V 核，可以运行普通 Linux 线程和普通 RISC-V 程序。
- 它通过 SpacemiT-IME 指令集提供矩阵乘加能力；IME2 覆盖 INT4、INT8、
  FP16、BF16 等数据类型。
- A100 没有 H 扩展。AlienOS 当前不使用 H，因此不影响；但后续不能把
  虚拟化负载放到 A100。
- A100 的 VLEN 是 1024 bit。RVV 的 `vsetvli` 结果依赖硬件 VLEN，同一个
  二进制在 X100 和 A100 上会产生不同的向量长度语义。
- A100 由两个 cluster 组成，每个 cluster 有共享的 IME2 Tensor Core 和
  scratchpad；真正发挥 60 TOPS 需要 TCM、DMA 和面向矩阵的运行时配合。

## 3. 重要的研究发现

### 3.1 上游 Linux 只用 8 个 X100，厂商内核才用 16 核

上游 Linux 默认只启用 X100 的 8 个核。SpacemiT 的 `linux-6.18`
`k3-br-v1.0.y` 通过 `CONFIG_SPACEMIT_HMP` 启用全部 16 核：

- 设置 `riscv_v_vsize = 4096`，为最大 VLEN 预留向量状态。
- 在 `task_struct` 中增加 `thread_type`，区分普通线程和 AI 线程。
- 通过设备树的 `cpu-ai = "true"` 标记 A100。
- SoC 驱动维护 `regular_cpu_mask` 和 `ai_cpu_mask`。
- 提供 `/proc/set_ai_thread`，把进程绑定到 A100。
- `/dev/tcm` 等 TCM 支持依赖 HMP 配置。

这是厂商内核的软件策略，不是硬件锁。AlienOS 作为独立内核可以自己决定
启动和调度策略，但必须自己处理 VLEN、向量上下文和默认掩码。

### 3.2 厂商 HMP 的调度策略

厂商内核的默认策略是：

- 所有线程和中断默认留在 X100。
- 只有显式绑定的线程才允许进入 A100。
- 用户必须保证迁移安全，尤其是进程已经执行过向量指令之后。
- 公开的 `k3_ai` / `k3_taskset` 工具也是先创建进程、在它执行危险指令前
  绑定到 A100，再 `exec` 目标程序。

这给 AlienOS 的启示很直接：不能简单把默认 `cpus_allowed` 改成全部 16 核，
否则普通任务会落到 A100，既慢又可能破坏向量语义。

### 3.3 VLEN 不一致是硬约束

RVV 是变长向量架构，但程序运行时会根据实际 VLEN 决定 `vsetvli` 的结果。
一个进程一旦在 X100 上执行过向量指令，它的向量寄存器内容和数据布局就
与 256 bit VLEN 绑定；迁移到 1024 bit 的 A100 后，保存/恢复的语义不再成立。

因此：

- X100 任务和 A100 任务必须分组调度。
- 默认任务只允许 X100。
- AI 任务显式绑定 A100。
- 任务使用过向量后，禁止跨核类迁移。
- 向量状态缓冲区按最大 4 KB 预留，不能只按 X100 的 1 KB 分配。

### 3.4 标准 RVV 在 A100 上并不快，60 TOPS 依赖 IME2

公开基准显示，同一个标准 RVV 二进制在 A100 上明显慢于 X100；只有使用
IME2 矩阵指令的厂商构建才能发挥 A100 的矩阵单元。TinyLlama 1.1B Q4_0、
8 线程的公开数据中，X100 的 prompt processing 约为 76 t/s，A100 标准 RVV
约为 2.5 t/s，而 IME2 构建约为 111 t/s。

这说明：

- 第一阶段的验收应是“A100 可用、可绑定、标准 RVV 正确”，不是性能。
- 60 TOPS、30B 模型、llama.cpp 级别吞吐属于 IME2/运行时项目，不能作为
  内核 bring-up 的验收条件。

### 3.5 当前工作区工具链不支持 IME2 助记符

SpacemiT 的 A100 厂商扩展已经进入上游 LLVM、GCC 和 binutils 的提交序列，
但当前工作区实际使用的工具链是：

```text
GCC      16.2.0
binutils 2.46
```

实测：

- `riscv64-linux-gnu-gcc -march=help` 只列出 `xsmtvdot`（IME1）。
- `-march=rv64gcv_xsmtvdotii` 报 “unsupported non-standard extension”。
- `smt.vmadot.hp` 等 IME2 助记符无法被当前汇编器识别。

因此不能依赖助记符。M8-0 改用规范第 8 章的编码和通用 `.insn`，已经在
A100 上执行成功；需要 int4、FP16/BF16 或稀疏路径时继续用同一方法，不必
等待新的 GCC/LLVM。

### 3.6 板端 DTB 与厂商 DTS 不一致

板端 U-Boot 控制 DTB 已经包含 16 个 CPU 节点，日志中 `SMP: 16`。但 A100
节点的实际内容是：

```text
cpu@8 {
    device_type = "cpu";
    reg = <0x8>;
    status = "okay";
    compatible = "riscv";
    riscv,isa = "rv64imafdcv";
    ...
}
```

它没有 `cpu-ai = "true"`，也没有 `compatible = "spacemit,a100"`。厂商内核
DTS 中的这些标记在板端控制 DTB 里并不存在。

因此核类识别不能只依赖 `compatible` 或 `cpu-ai`。可用手段是：

1. 优先读 `cpu-ai`（如果未来 DTB 提供）。
2. 其次看 `riscv,isa` 是否包含 `h`：X100 有 H，A100 没有。
3. 运行时用 `vlenb` 复核：X100 为 32 字节，A100 为 128 字节。
4. 只在 K3 平台启用这套分类，避免把 QEMU 的无 H CPU 误判为 A100。

## 4. 当前 AlienOS 的差距

### 4.1 启动与容量

板端固件为 U-Boot 2022.10 与 OpenSBI `k3-br-v1.0.0`。M7-0 已实测确认
SBI HSM 可以启动 A100，不需要修改固件。

| 位置 | 现状 | 影响 |
|---|---|---|
| `domain-lib/config/src/lib.rs` | M7-0 已把 `MAX_CPU_NUM` 改为 16 | 域侧数组覆盖 hart 0–15 |
| `base/platform/src/lib.rs` | `init_other_hart` 启动 `0..CPU_NUM` | 默认 8 核仍只启动 X100；`K3_SMP=16` 才启动 A100 |
| `base/platform/src/lib.rs` | `boot_hart` 由实际启动 hart 决定 | 当前板端 boot hart 为 0；异常情况仍需处理 |
| `kernel/src/task/processor.rs` | `CPUS: [CpuLocal<Cpu>; CPU_NUM]` | `CPU_NUM = 16` 后可以容纳 A100 |

### 4.2 调度掩码

| 位置 | 现状 | 影响 |
|---|---|---|
| `domains/common/task/task/src/task.rs` | 新进程 `cpus_allowed = 1 << hart_id()` | 任务被钉在创建它的 hart；需要 AI 绑定接口覆盖 |
| `domains/common/task/task/src/task.rs` | clone 线程 `cpus_allowed = usize::MAX` | 16 核下会允许线程进入 A100 |
| `domains/common/task/task/src/kthread.rs` | 内核线程 `usize::MAX` | 内核线程可能被调度到 A100 |
| `kernel/src/task/mod.rs` | `synchronize_rcu` 临时使用 `(1 << CPU_NUM) - 1` | 16 核下会包含 A100 |
| 调度器域 | 按 `cpus_allowed & (1 << hart_id)` 取任务 | 掩码一旦包含 A100，任务就会在 A100 上运行 |

### 4.3 向量与浮点上下文

| 位置 | 现状 | 影响 |
|---|---|---|
| `domain-lib/basic/src/task/mod.rs` | `TrapFrame` 没有向量状态 | 用户态不能安全使用 RVV |
| `kernel/src/trap/trampoline.asm` | 只保存 `fs0`、`fs1` | 浮点上下文不完整 |
| `kernel/src/trap/mod.rs` | 没有设置 `sstatus.VS` | 用户态执行向量指令会触发非法指令 |
| 任务结构 | 没有按任务分配向量状态 | 无法在 A100 上时间片切换 RVV 任务 |

### 4.4 用户接口

当前没有 `sched_setaffinity`，也没有 `/proc/set_ai_thread` 等价接口。
用户态无法把线程绑定到 A100，也没有 `ai` 命令。

## 5. 分阶段计划

### M7-0：16 hart 诊断启动

目标：只验证 A100 能否被 AlienOS 启动，不引入调度和向量改造。

工作：

1. 用 `K3_SMP=16` 构建诊断镜像。
2. 增加 secondary hart 到齐计数，启动完成后输出
   `K3_SMP_READY=<n>`。
3. 每个 secondary hart 输出 hart id、`vlenb` 和核类推断结果。
4. 板端套件增加 `ai-16` 场景，等待 `K3_SMP_READY=16`。

参考命令：

```bash
K3_SMP=16 ./scripts/alien-isolation/build-k3.sh --mode diag --smp 16
./scripts/alien-isolation/test-k3-board.py --build ai-16
```

验收：

- hart 8–15 都能启动并打印。
- `K3_SMP_READY=16`。
- 原有 8 核诊断、shell、SD 读取、PCIe 降级不回归。

如果 OpenSBI 拒绝 `hart_start(8..15)`，记录 SBI 错误码并停止，不继续后续阶段。

**完成情况（2026-11-30）**：板端 `ai-16` 一次通过。X100 输出
`class=X100 vlenb=32`，A100 输出 `class=A100 vlenb=128`，最后输出
`K3_SMP_READY=16`。QEMU 基线 8 场景、K3 高地址 QEMU 3 场景、板端
`diag-2` 与 `shell-2` 均通过。记录见
[`../testing/k3-ai-cores.md`](../testing/k3-ai-cores.md)。

### M7-1：核类识别与 AI 绑定

目标：让普通任务留在 X100，AI 任务显式进入 A100。

工作：

1. 在平台层建立 `x100_mask`、`ai_mask`、`online_mask`。
2. 分类顺序：`cpu-ai` → `riscv,isa` 的 `h` → `vlenb` 复核。
3. 默认任务掩码只包含 X100；AI 任务显式使用 A100。
4. 修正 clone、内核线程和 `synchronize_rcu` 的掩码边界。
5. 新增 `sched_setaffinity` / `sched_getaffinity`，先支持当前线程。
6. 新增 `getcpu` 系统调用，供测试程序读取当前 hart。
7. 新增用户态 `ai` 工具：绑定 A100 后 `exec` 目标程序。

验收：

- `ai /tests/whereami` 输出 `cpu=8..15`、`mask=0xff00`。
- 普通 `whereami` 输出 `cpu=0..7`，且不会落到 A100。
- 8 核构建上 `ai` 返回 `EINVAL`，不 panic。
- 16 核构建下 shell、存储与 PCIe 降级仍正常。

**完成情况（2026-12-01）**：板端 `ai-bind` 输出普通任务
`WHEREAMI cpu=0 mask=0x1`、AI 任务 `WHEREAMI cpu=14 mask=0xff00`；
`ai-reject` 在 8 核镜像上输出 `AI_BIND_FAILED ret=-22`。QEMU 基线 8 场景、
K3 shell 6 场景、板端 `storage-read` 均通过。记录见
[`../testing/k3-ai-cores.md`](../testing/k3-ai-cores.md)。

“任务使用过向量后禁止跨核类迁移”依赖 M7-2 的向量状态跟踪，暂不在 M7-1
实现。

### M7-2：向量上下文

目标：让 A100 上的 RVV 任务可以安全时间片切换。

工作：

1. 任务初始化时设置 `sstatus.VS = Initial`。
2. 每个任务惰性分配最大 4 KB 的向量状态缓冲区。
3. 保存和恢复：
   - `v0–v31`
   - `vl`、`vtype`、`vstart`、`vcsr`
   - `fcsr`
4. trap 进入时只在 `VS == Dirty` 时保存；返回用户态前恢复。
5. 补全浮点寄存器保存；已扩展为 `fs0–fs11` 与 `fcsr`。
6. clone 重置子任务向量状态；exec 重置。
7. 向量状态放在内核堆，不塞进现有单页 `TrapFrame`。
8. 任务标记 `vector_used`；使用过向量后跨核类绑定返回 `EINVAL`。

测试：

- QEMU 使用 `-cpu rv64,v=true,vlen=1024` 跑 `vstate` 测试。
- 板端在 X100（VLEN 256）和 A100（VLEN 1024）各跑一次。
- 两个 RVV 任务交替，检查各自向量寄存器内容不串。

**完成情况（2026-12-01）**：板端 `vstate` 在 X100 输出
`vlenb=32`、在 A100 输出 `vlenb=128`，父子任务都通过；`vbind` 在两类核上
均返回 `EINVAL`。QEMU V CPU、QEMU 基线 8 场景、K3 shell 6 场景与板端
`storage-read` 均通过。记录见
[`../testing/k3-vector-context.md`](../testing/k3-vector-context.md)。

### M7-3：AI 测试与板端回归

新增用户程序：

| 程序 | 状态 | 作用 |
|---|---|---|
| `aicore` | 完成 | 读取 `vlenb`，跑标准 RVV 计算并输出基线 |
| `aipreempt` | 完成 | 两个向量任务共享一个 A100 hart，验证时间片抢占 |
| `whereami` | M7-1 完成 | 打印 CPU 与亲和性掩码 |
| `vstate` | M7-2 完成 | 写入独特向量值，主动让出，再校验值是否保持 |
| `vbind` | M7-2 完成 | 使用向量后拒绝跨类绑定 |
| `ai` | M7-1 完成 | 绑定当前线程到 A100 后 `exec` 目标 |

用户态不能像内核一样从 `tp` 读取 hart id：进入用户态后 `tp` 是 TLS 指针。
因此 CPU 编号要么由新增的 `getcpu` 系统调用返回，要么只依赖 `vlenb`
区分核类。

板端场景：

| 场景 | 内容 |
|---|---|
| `ai-16` | 16 hart 诊断，断言 `K3_SMP_READY=16`（已完成） |
| `ai-core` | 普通与 `ai` 各跑一次 `aicore`，断言 `vlenb=32`/`128`、`AI_OK`、`sum8` 一致（已完成） |
| `ai-preempt` | `ai /tests/aipreempt`，断言 A100 上出现约 100 ms 抢占空档（已完成） |
| `vstate` | 两个 RVV 任务交替，断言 `VSTATE_DONE`（已完成） |
| `vbind` | 使用向量后跨类绑定返回 `EINVAL`（已完成） |

`ai-*` 不放进默认 `all`，避免板端套件变慢；单独执行。规划中的
`ai-fallback` 已合并进 `ai-core`，因为两者共用同一个 16 核镜像，合并后
少一次板卡启动。

**完成情况（2026-12-01）**：`aicore` 在 X100 与 A100 上得到相同的
`sum8=-2237002`，浮点误差小于 1 ppm；四次启动的基线稳定。A100 的标准
RVV 单核吞吐约为 X100 的一半，标量约为六分之一。`aipreempt` 在 A100 上
观察到约 101 ms 的抢占空档。QEMU 新增 `k3-v-256` 与 `k3-v-1024` 两个
`VLEN` 场景，均通过。详细方法与数据见
[`../testing/k3-ai-core-bench.md`](../testing/k3-ai-core-bench.md)。

### M7-4：IME2、TCM 与真实运行时

这一层不在本轮验收内，需要单独立项：

1. 支持 `xsmtvdotii` 的 GCC/LLVM 或预编译对象。
2. TCM 分配器、DMA 通道和 A100 cluster 内存布局。
3. 把 llama.cpp、MNN 或 SpacemiT Spine 等用户态运行时接入 AlienOS。
4. 处理动态链接、Linux ABI、系统调用和线程模型差异。

建议先在 Linux 上用 `/proc/set_ai_thread` 和厂商工具链验证板卡、模型和
性能，再决定迁移范围。

## 6. M8：IME 路径

### M8-0：手写编码 IME int8 微内核（已完成）

目标：确认 A100 的 IME 指令能在 AlienOS 用户态执行，并得到第一份真实吞吐。

工作：

1. 用规范第 8 章的编码，以 `.insn r 0x2b, 3, 0x71, ...` 发射
   `smt.vmadot vd, vs1, vs2, i8`。
2. 按 A100 的 8×16×8 tile 打包 A 与 W^T。
3. 实现 128³ int8 GEMM，与 i64 标量参考逐元素比较。
4. 测三条路径：
   - 单累加链的依赖延迟；
   - 4 组独立累加器的发射吞吐；
   - 带 tile 加载与写回的完整 GEMM。
5. 板端新增 `ime-core` 场景。

**完成情况（2026-12-01）**：指令在 A100 用户态直接可用，128³ GEMM 的
`sum=4952969` 与标量一致。单 hart `peak_dep` 约 226–229 G MAC/s，
`peak_ilp4` 约 913–920 G MAC/s，朴素 GEMM 约 23.1–23.8 G MAC/s。ILP4 峰值
约为标准 RVV `dot8` 的 298 倍；GEMM 只有峰值的 2.6%，说明数据搬运和
循环结构是下一个瓶颈。记录见
[`../testing/k3-ime-microkernel.md`](../testing/k3-ime-microkernel.md)。

### M8-1a：int4 与 FP16（已完成）

目标：在 int8 之外，把 int4 和 16 位浮点路径跑通。

工作：

1. 从规范第 8 章取出编码，继续用 `.insn`。
2. int4 稠密 GEMM，验证 8×32×8 tile 与 nibble 打包。
3. FP16→FP32 GEMM，验证 8×8×8 tile。
4. 用单 tile 探针判定硬件默认的 16 位浮点格式。
5. 每种路径都有标量参考、单 hart 峰值和带载吞吐。

**完成情况（2026-12-01）**：int4 与 FP16 的 128³ GEMM 都与标量参考
一致；FP16 的最大误差为 0 ppm。单 hart 结果：

| 类型 | 峰值 | 128³ GEMM |
|---|---|---|
| int8 | 913–920 G MAC/s | 23.1–23.8 G MAC/s |
| int4 | 451–460 G MAC/s | 43.9–45.6 G MAC/s |
| FP16 | 90.9–91.8 G MAC/s | 12.0–12.2 G MAC/s |

int4 的带载吞吐最高，因为 K=32，相同 MAC 数只需一半指令和一半 tile
加载。A100 默认把 16 位浮点输入解释为 FP16；BF16 需要设置
`MCPM.BF16=1`，当前没有找到该控制位的编程接口。记录见
[`../testing/k3-ime-data-types.md`](../testing/k3-ime-data-types.md)。

### M8-1b：BF16、稀疏与 block scaling（待开始）

目标：补齐剩余数据类型。

工作：

1. 找到 `MCPM.BF16` 的 CSR 或厂商配置方式，跑通 BF16→FP32。
2. 做 4:2 稀疏 int8/int4，验证 `v0/v1` mask 寄存器与 `imm2`。
3. 做 `smt.vmadot.hp` 的 block scaling 路径。
4. 每种路径都要有标量参考、单 hart 峰值和带载吞吐。

### M8-2：TCM 与 DMA

目标：判断 GEMM 的低峰值利用率（int8 约 2.6%）是否由内存搬运限制。

工作：

1. 从厂商内核源码和 DTB 确认 A100 scratchpad 的地址、大小和归属。
2. 把 TCM 映射到用户地址空间，提供最小分配接口。
3. 对比 L1/L2/TCM 三种放置下的 GEMM 吞吐。
4. 如果能找到 DMA 控制器，再测异步搬运；否则先用 `vle/vse` 基线。

验收：能说明 TCM 是否值得进入运行时数据路径。

### M8-3：多 hart GEMM（已完成）

目标：从单 hart 扩到 8 个 A100 hart。

工作：

1. 每个 hart 独立跑完整的 int4 GEMM，作为扩展性测量。
2. 父任务绑定 hart 8，fork 7 个子任务并分别绑定 hart 9–15。
3. 子任务先校验结果，再跑固定次数；成功时只返回退出码，避免串口交织。
4. 父任务汇总退出码并计算单 hart 与 8 hart 的吞吐比。

**完成情况（2026-12-01）**：单 hart 内核先做了寄存器分块。4 路独立
累加器版本把单 hart 从 45–47 G MAC/s 提到 148–151 G MAC/s（3.2×）；
8 路版本正确但只有 59–65 G MAC/s，说明 4 条在途累加器已接近饱和。

并行测试用 `ready`/`gate` 两根管道做栅栏，把 fork、COW 和校验移出计时
窗口。三次独立启动都通过，8 个子任务全部正确：

| hart 组合 | 吞吐 | 相对单 hart |
|---|---|---|
| 1 | 148.9–151.3 G MAC/s | 1.00× |
| 2 | 281.5–284.4 G MAC/s | 1.86–1.92× |
| 4（同 cluster） | 477.7–480.5 G MAC/s | 3.16–3.25× |
| 4（跨 cluster） | 535.7–543.5 G MAC/s | 3.54–3.67× |
| 8 | 880.7–886.6 G MAC/s | 5.82–5.99× |

跨 cluster 的 4 hart 只比同 cluster 高约 13%，扩展损失更像共享资源或
降频，而不是每 cluster 的硬上限；本轮没有读频率。记录见
[`../testing/k3-ime-parallel.md`](../testing/k3-ime-parallel.md)。

由于 M8-1b 的 BF16 控制位和稀疏布局缺少可靠资料，这一轮先做了 M8-3。

## 7. 总体验收

- 8 核构建保持现有行为，QEMU 与 K3 回归不退化。
- `K3_SMP=16` 能启动全部 16 个 hart。
- 普通任务只在 X100 运行，AI 任务只在 A100 运行。
- AI 任务能读到 `vlenb=128`，普通任务读到 `vlenb=32`。
- RVV 任务时间片切换后向量状态不串。
- 不支持跨核类迁移时返回明确错误，不 panic。
- 文档记录硬件事实、配置、测试结果和限制。

## 8. 风险与边界

| 风险 | 说明 | 处理 |
|---|---|---|
| OpenSBI 不允许启动 A100 | 厂商 Linux 可跑 16 核，但 AlienOS 仍需实测 | M7-0 先探测，失败则停止 |
| VLEN 不一致 | X100 与 A100 不能自由迁移 | 默认分组，禁止跨类迁移 |
| A100 无 H 扩展 | 后续虚拟化不能使用 A100 | 文档明确边界 |
| A100 外部中断 | IMSIC 未按 hart 初始化时，外部 IRQ 可能不投递 | 首期只保证 SBI timer 和计算任务 |
| 16 核数组 | `MAX_CPU_NUM`、`ksync`、PLIC 等需要扩容 | 统一改为 16 并回归 |
| 工具链不支持 IME2 | 当前 GCC/binutils 只有 IME1 | IME2 单独立项 |
| 标准 RVV 性能低 | A100 的标量/普通向量并不快 | 首期只验证正确性，不承诺吞吐 |
| 板端抖动 | 会话、CMD8、EQOS、WebSocket 等瞬时错误 | 沿用现有重试机制 |

## 9. 待确认

1. 目标是“A100 可用 + 标准 RVV”，还是“IME2 / 60 TOPS / 跑模型”？
2. 是否有指定的 AI 工作负载，例如 llama.cpp、MNN 或自研 RVV 程序？
3. M8-0、M8-1a、M8-3 已完成；是否继续 M8-2（TCM）与 M8-1b（BF16/稀疏）？

## 10. 参考资料

- SpacemiT K3 Datasheet 与 Product Brief：
  <https://spacemit.com/community/document/info?lang=en&nodepath=hardware/key_stone/k3>
- SpacemiT `linux-6.18` 厂商内核，分支 `k3-br-v1.0.y`：
  <https://github.com/spacemit-com/linux-6.18>
- LPC 2026 “Heterogeneous RISC-V Cores in Linux”：
  <https://lpc.events/event/20/contributions/2479/>
- SpacemiT A100 IME 指令集文档：
  <https://community.t-firefly.com/en/docs/ai/dev-toolchain/SpacemiT-AI-SDK/architecture/ime-extension>
- SpacemiT 工具链上游状态：
  <https://github.com/spacemit-com/.github/blob/main/upstream-status/toolchain.md>
- `k3_ai`，在 A100 上启动程序的参考工具：
  <https://github.com/brucehoult/k3_ai>
- 板端 DTB 取证：`logs/probe-20261110-210908.log`
- 板端启动日志：`logs/tests/` 下最近的 K3 场景日志
