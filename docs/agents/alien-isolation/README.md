# AlienOS isolation on K3

本目录记录 AlienOS `isolation` 分支的源码导入、构建基线与 K3 隔离域移植。
旧的 `alien/` 宏内核目录与旧记录已删除，历史结论以本目录和比赛仓库为准。

## 当前状态

| 项目 | 状态 |
|---|---|
| `main` 合并旧 `alien` | 完成，快进合并 |
| vendor Alien `isolation` 与两个子模块 | 完成 |
| 统一 devShell 工具链 | 完成，`nightly-2024-10-25` |
| QEMU 基线构建与启动 | 完成，26 init 域、8 disk 域、shell 可用 |
| QEMU 回归矩阵 | 完成，1/2/4/8 核、磁盘域动态装载、日志稳定 |
| K3 诊断内核 | 完成，高地址 QEMU 与真实板卡 1/2/8 核 |
| K3 控制台与 shell | 完成，QEMU 1/2/8 核；板端 2/8 核可交互 |
| K3 AIA 中断 | 完成，UART IRQ 10（QEMU）/42（K3）中断驱动 |
| K3 SDHCI 与 FAT | 完成，默认只读；`K3_SD_WRITE=1` 启用单块写，板端已验证写、重启持久化与删除 |
| QEMU PCIe 与 NVMe | 完成，ECAM 枚举、BAR 分配、只读 NVMe 域，1/2/8 核 |
| K3 PCIe 链路 | Linux 侧确认：Port4 为 RTL8852 WiFi，Port0（x4 M.2）Link down，未发现 NVMe |
| K3 PCIe TCB 路径 | 完成，DTB 解析、条件映射、iATU 与 Link down 降级；板端 SD 回退正常 |
| 域崩溃恢复与热替换 | 完成，QEMU `blk-crash` 与 `block-swap` 场景；不支持的替换返回错误 |
| K3 PCIe 自主初始化 | PHY 阶段完成：寄存器取证、时钟门控、PHY 初始化与 PLL 锁定；链路训练暂缓 |
| K3 板端回归 | 完成，`test-k3-board.py` 覆盖诊断、shell、存储、PCIe 降级与可选写 |
| K3 AI 核心（A100） | M7 完成、M8-0/M8-1a/M8-3 完成：绑定、RVV 上下文、抢占、IME int8/int4/FP16 与 8 hart 并行可用，8 hart 合计约 886 G MAC/s；BF16、稀疏与 TCM 待推进，见 `plan/k3-ai-cores.md` |
| LLM 运行时（llama2.c） | QEMU 2 核跑通：静态 musl C、只读文件 mmap、VFS 4 KiB 页缓存、read/mmap 共用、块层整页读、`/proc/pagecache` 统计、文件映射 `MADV_DONTNEED`/`MADV_WILLNEED`、写入退役已映射页、PA/VA 分离、等待队列与页缓存边界修复，TinyStories 260K 生成正确；后台预取、策略守护进程与板端待推进，见 `plan/llm-prefetch.md` 与 `plan/vfs-page-cache.md` |

K3 PCIe 的链路训练与真实 NVMe 验收按当前决定暂缓。已完成部分包括 Port4
的时钟门控、DBI/PHY 访问与 PHY 初始化，记录见
[`setup/k3-pcie-selfinit.md`](setup/k3-pcie-selfinit.md)。

## 固定信息

```text
Alien       https://github.com/Godones/Alien
分支        isolation
提交        e37137b15093c379d735619f0be18c2d9ff2a70a

domains     d4d6d8ee95fce96ed856b63c2775b40d38dda67c
domain-lib  136007cdca82531f97a4e8da082b2ce48b839d2f
```

源码位于仓库根目录的 `alien-isolation/`。`domains/` 与 `domain-lib/` 已展开为
普通目录，不再使用 Git submodule。第三方 crate 不做 vendor，由 `Cargo.lock`
固定版本。

## 目录

| 路径 | 内容 |
|---|---|
| [`architecture/README.md`](architecture/README.md) | 隔离内核启动路径、平台接口与域依赖 |
| [`setup/vendoring.md`](setup/vendoring.md) | 源码版本、目录约定、裁剪范围与更新方式 |
| [`setup/toolchain.md`](setup/toolchain.md) | Rust 与交叉编译工具链 |
| [`setup/qemu-baseline.md`](setup/qemu-baseline.md) | QEMU 构建、启动与 shell 验收 |
| [`setup/k3-platform.md`](setup/k3-platform.md) | K3 平台配置、诊断镜像与 FIT |
| [`setup/k3-console.md`](setup/k3-console.md) | K3 UART、域调整与多核启动修复 |
| [`setup/k3-aia.md`](setup/k3-aia.md) | IMSIC/APLIC、UART IRQ 与中断驱动控制台 |
| [`setup/k3-storage.md`](setup/k3-storage.md) | SDHCI 读写、块栈、脏页回写与 FAT |
| [`setup/qemu-nvme.md`](setup/qemu-nvme.md) | QEMU ECAM 枚举、BAR 分配与 NVMe 域 |
| [`setup/k3-pcie-recon.md`](setup/k3-pcie-recon.md) | K3 PCIe 端口、APMU/PHY 与链路取证 |
| [`setup/k3-pcie.md`](setup/k3-pcie.md) | K3 PCIe TCB 路径、iATU 与降级 |
| [`setup/k3-pcie-selfinit.md`](setup/k3-pcie-selfinit.md) | K3 PCIe 自主初始化：寄存器取证、探针与 PHY 初始化 |
| [`testing/qemu-matrix.md`](testing/qemu-matrix.md) | 1/2/4/8 核回归、磁盘域动态装载与日志稳定性 |
| [`testing/k3-qemu.md`](testing/k3-qemu.md) | K3 诊断内核的高地址 QEMU 回归 |
| [`testing/k3-board.md`](testing/k3-board.md) | K3 诊断内核的真实板卡启动 |
| [`testing/k3-board-suite.md`](testing/k3-board-suite.md) | K3 板端诊断、shell、存储与 PCIe 回归脚本 |
| [`testing/k3-ai-cores.md`](testing/k3-ai-cores.md) | K3 A100 诊断启动、16 hart 与亲和性绑定结果 |
| [`testing/k3-vector-context.md`](testing/k3-vector-context.md) | K3 X100/A100 的 RVV 上下文保存与迁移限制 |
| [`testing/k3-ai-core-bench.md`](testing/k3-ai-core-bench.md) | K3 标准 RVV 计算基线、A100 抢占与 VLEN 场景 |
| [`testing/k3-ime-microkernel.md`](testing/k3-ime-microkernel.md) | K3 A100 IME int8 编码、GEMM 正确性与吞吐 |
| [`testing/k3-ime-data-types.md`](testing/k3-ime-data-types.md) | K3 A100 IME int4/FP16 正确性、格式探针与吞吐 |
| [`testing/k3-ime-parallel.md`](testing/k3-ime-parallel.md) | K3 A100 int4 GEMM 寄存器分块、1/2/4/8 hart 扩展与 cluster 对比 |
| [`testing/llama2-c.md`](testing/llama2-c.md) | 静态 musl C、只读文件 mmap 与 llama2.c 260K 的 QEMU 结果 |
| [`testing/stage0-baseline.md`](testing/stage0-baseline.md) | 内存对象阶段 0：页缓存、全局帧与按域帧观测基线 |
| [`testing/stage1-rmap.md`](testing/stage1-rmap.md) | 内存对象阶段 1：task 全局 rmap、`/proc/rmap` 与 fork/munmap 验证 |
| [`testing/stage2-revoke.md`](testing/stage2-revoke.md) | 内存对象阶段 2：`revoke_pages`、space 弱引用表与 TLB 刷新 |
| [`testing/k3-shell.md`](testing/k3-shell.md) | K3 shell 的 QEMU 与板端回归 |
| [`testing/k3-storage.md`](testing/k3-storage.md) | SDHCI 读写、块栈与 FAT 回归 |
| [`testing/qemu-nvme.md`](testing/qemu-nvme.md) | QEMU NVMe 1/2/8 核回归与板端回退 |
| [`testing/pcie-core.md`](testing/pcie-core.md) | PCIe 枚举、BAR 与 iATU 的主机侧单元测试 |
| [`testing/domain-recovery.md`](testing/domain-recovery.md) | 块域崩溃恢复、热替换与 TCB 加固 |
| [`testing/full-matrix.md`](testing/full-matrix.md) | 干净构建、全矩阵与板端回归结果 |
| [`plan/roadmap.md`](plan/roadmap.md) | 从 vendor 到 K3 PCIe/NVMe 的粗略路线 |
| [`plan/k3-ai-cores.md`](plan/k3-ai-cores.md) | K3 A100 AI 核心的硬件事实、研究发现与分阶段适配规划 |
| [`plan/llm-prefetch.md`](plan/llm-prefetch.md) | 内存受限 LLM 推理的文件 mmap、页缓存预取、异步运行时与运行时移植规划 |
| [`plan/llama2-runtime-followup.md`](plan/llama2-runtime-followup.md) | 第一阶段 syscall 与运行时地基的剩余目标、顺序和验收标准 |
| [`plan/vfs-page-cache.md`](plan/vfs-page-cache.md) | 文件页缓存从 task 域收敛到 VFS 域、read/mmap/预取共用与块层多块读规划 |
| [`plan/pagecache-known-issues.md`](plan/pagecache-known-issues.md) | 页缓存 C1–C6 正确性问题的修复记录、验证与剩余事项 |
| [`plan/memory-object-implementation-order.md`](plan/memory-object-implementation-order.md) | 内存对象、rmap/revoke、swap 与策略的分步实施顺序；异步运行时暂缓 |
| [`plan/memory-object-known-issues.md`](plan/memory-object-known-issues.md) | 内存对象阶段 0/1 暂不修复的问题、统计口径和验证缺口 |

新文档按主题放入子目录，不使用数字前缀。

## 与旧记录的关系

旧 `docs/agents/alien/` 记录的宏内核路径 QEMU 基线、K3 平台、AIA、SDHCI 与
NVMe 工作已随旧树一起删除；相关平台事实与测试思路已在隔离域文档中重写。
