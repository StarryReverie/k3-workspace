# K3 A100 诊断与绑定

适用硬件：BananaPi BPI-SM10（SpacemiT K3）
适用系统：AlienOS `isolation` 的 K3 诊断与 shell 镜像
适用工具：`ostool`、U-Boot 2022.10、OpenSBI `k3-br-v1.0.0`
记录时间：2026-12-01
相关文档：[`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md)、
[`k3-board.md`](k3-board.md)、[`k3-board-suite.md`](k3-board-suite.md)、
[`k3-qemu.md`](k3-qemu.md)

本文记录 M7-0 与 M7-1：

- M7-0：让诊断镜像启动 K3 的全部 16 个 hart，确认 A100（hart 8–15）
  可以被启动、分类和读取 `vlenb`。
- M7-1：增加内核类掩码与 `sched_setaffinity` / `getcpu`，提供 `ai` 工具，
  把用户任务显式绑定到 A100。

M7-1 仍不包含向量上下文和 IME2；AI 任务目前只能验证绑定关系，不能安全运行
RVV 或矩阵代码。

## 1. M7-0 目标

- 用 `K3_SMP=16` 启动 X100 的 hart 0–7 与 A100 的 hart 8–15。
- 从控制 DTB 识别两类核，打印每个 hart 的类别。
- 读取 `vlenb`，确认 X100 与 A100 的向量长度差异。
- 在所有 secondary 到齐后输出 `K3_SMP_READY=16`。
- 保持原有 1/2/8 核路径不变。

## 2. M7-0 实现

| 位置 | 改动 |
|---|---|
| `domain-lib/config/src/lib.rs` | `MAX_CPU_NUM` 从 8 改为 16，覆盖 X100 与 A100 |
| `base/platform/src/common_riscv/basic.rs` | 新增 `CpuTopology` / `CpuClass`，解析 DTB 的 CPU 节点 |
| `base/platform/src/common_riscv/vector.rs` | 新增 `read_vlenb`，临时打开 `sstatus.VS` 后读取 `vlenb` |
| `base/platform/src/lib.rs` | 初始化 CPU topology，维护在线掩码；K3 上 `hart_start` 失败不再直接 panic |
| `kernel/src/main.rs` | 诊断路径打印 hart、核类和 `vlenb`，等待所有 hart 后输出 `K3_SMP_READY` |
| `alien-isolation/scripts/test-k3-board.py` | 新增 `ai-16` 场景 |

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

## 3. M7-0 板端结果

构建与执行：

```bash
nix develop
K3_SMP=16 ./alien-isolation/scripts/build-k3.sh --mode diag --smp 16
./alien-isolation/scripts/test-k3-board.py --build --attempts 3 ai-16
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

## 4. M7-1 目标

- 普通任务只允许在 X100 运行，不能因为 16 核构建而落到 A100。
- AI 任务可以通过亲和性接口显式绑定到 A100。
- 提供 `sched_setaffinity`、`sched_getaffinity` 与 `getcpu`。
- 提供用户态 `ai` 工具，在 `exec` 前完成绑定。
- 不支持的掩码返回 `EINVAL`，不能 panic。

## 5. M7-1 实现

### 5.1 系统调用

| 编号 | 系统调用 | 作用 |
|---|---|---|
| 122 | `sched_setaffinity` | 设置当前线程掩码 |
| 123 | `sched_getaffinity` | 读取当前线程掩码 |
| 168 | `getcpu` | 返回当前 hart |

当前只支持 `pid = 0` 或当前进程；其他 pid 返回 `EINVAL`。`sched_setaffinity`
更新掩码后会主动 `yield`，确保 `ai` 在 `exec` 之前已经迁移到目标核类。

### 5.2 掩码规则

`set_task_affinity` 在 TCB 中校验：

- 掩码不能为 0。
- 掩码不能包含未在线 hart。
- 掩码必须完全属于 X100 或完全属于 A100，不能混合。
- 不满足条件返回 `EINVAL`。

默认策略：

| 任务来源 | 默认掩码 |
|---|---|
| 新建用户进程 | 创建它的 hart（当前为 X100） |
| clone/fork | 继承父任务掩码 |
| 内核线程 | `usize::MAX` 在 TCB 中收敛为 X100 |
| `synchronize_rcu` | 只在当前任务所属核类内同步 |

这样 8 核或 16 核构建都不会把普通任务自动放到 A100。

### 5.3 代码位置

| 位置 | 改动 |
|---|---|
| `domain-lib/task_meta/src/lib.rs` | `SetAffinity` / `GetAffinity` / `GetCpu` 操作 |
| `domain-lib/corelib/src/lib.rs` | 亲和性与 `getcpu` 的 TCB 包装 |
| `kernel/src/task/scheduler.rs` | 掩码校验、读取与当前 hart |
| `kernel/src/task/mod.rs` | 内核线程掩码收敛；RCU 按核类同步 |
| `kernel/src/domain_helper/syscall.rs` | 分发新的 `TaskOperation` |
| `domains/common/task/task/src/syscall/affinity.rs` | 当前线程的 set/get/getcpu |
| `domains/common/syscall/syscall/src/task/mod.rs` | 用户指针与掩码大小检查 |
| `user/userlib/src/process.rs` | `set_affinity` / `get_affinity` / `getcpu` |
| `user/apps/ai` | 绑定 A100 后 `exec` 目标 |
| `user/apps/whereami` | 打印 CPU 与掩码 |
| `alien-isolation/scripts/build-k3.sh` | 构建并打包 `ai`、`whereami` |

## 6. M7-1 板端结果

`ai-bind` 场景使用 16 核 shell 镜像：

```bash
nix develop
./alien-isolation/scripts/build-k3.sh --mode shell --smp 16
./alien-isolation/scripts/test-k3-board.py --no-build --attempts 3 ai-bind
```

串口输出：

```text
WHEREAMI cpu=0 mask=0x1
WHEREAMI cpu=14 mask=0xff00
```

第一行是普通 `whereami`，仍在 X100；第二行是
`ai /tests/whereami`，已经绑定到 A100。

`ai-reject` 场景使用 2 核 shell 镜像，验证不支持的绑定被拒绝：

```text
WHEREAMI cpu=0 mask=0x1
AI_BIND_FAILED ret=-22
```

`-22` 是 `EINVAL`。这说明 8 核构建不会把任务送到不存在的 A100。

日志：

```text
logs/tests/20261201-005808-alien-isolation-ai-bind-affinity-a1.log
logs/tests/20261201-005903-alien-isolation-ai-reject-reject-a1.log
```

QEMU 16 核 shell 也做了系统调用 smoke test。QEMU 没有 A100，全部 hart
都是 X100，因此 `ai` 只是把任务限制到 hart 8–15：

```text
WHEREAMI cpu=7 mask=0x80
WHEREAMI cpu=10 mask=0xff00
```

这不是 A100 证据，但验证了 set/get affinity 与 `getcpu` 的完整路径。

## 7. 回归结果

| 测试 | 结果 | 说明 |
|---|---|---|
| 板端 `ai-16` | 通过 | 16 hart，A100 全部启动 |
| 板端 `ai-bind` | 通过 | 普通任务 X100，AI 任务 A100 |
| 板端 `ai-reject` | 通过 | 8 核构建拒绝 A100 掩码 |
| 板端 `diag-2` | 通过 | 2 核诊断未回归 |
| 板端 `shell-2` | 通过 | 域与 shell 未回归 |
| 板端 `storage-read` | 通过 | 有一次瞬时重试，第二次通过 |
| QEMU K3 诊断 `1/2/8` | 3/3 | `K3_SMP_READY` 断言通过 |
| QEMU 基线 8 场景 | 8/8 | 含 `fat-write`、`blk-crash`、`block-swap` |
| K3 shell QEMU 6 场景 | 6/6 | 含 1/2/8 核与 NVMe |

## 8. 边界

- M7-1 阶段只验证绑定；向量上下文在 M7-2 完成，见
  [`k3-vector-context.md`](k3-vector-context.md)。
- M7-1 阶段 `sstatus.VS` 尚未在用户任务中启用；`whereami` 不读取 `vlenb`。
- `ai` 的 A100 掩码固定为 `0xff00`，只适用于 16 核 K3。
- `sched_setaffinity` 只支持当前线程，不支持任意 pid。
- A100 的外部中断没有单独验证。
- QEMU 没有 A100，所有 QEMU 结果只证明调度路径，不证明 AI 核。

## 9. 下一步

M7-2 已完成，记录见 [`k3-vector-context.md`](k3-vector-context.md)。
M7-3 也已完成：标准 RVV 计算、A100 抢占与性能基线记录见
[`k3-ai-core-bench.md`](k3-ai-core-bench.md)。M7 到此收尾，IME2 等
内容需要单独立项，完整规划见 [`../plan/k3-ai-cores.md`](../plan/k3-ai-cores.md)。
