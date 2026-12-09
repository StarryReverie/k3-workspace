# 粗略路线

日期：2026-11-22
状态：规划
范围：从源码导入到 K3 隔离域、存储与 PCIe/NVMe 的阶段性路线

## 总体判断

已删除的旧 `alien/` 是宏内核结构，`alien-isolation/` 是“可信基 + 可动态装载
隔离域”结构。两者不能按目录直接合并；可复用的是平台事实、AIA 与 UART 细节、
SDHCI/NVMe 协议逻辑，以及测试与上板工具的思路。

新树中，平台启动、内存、trap、任务与域加载属于 TCB；中断控制器、UART、
块设备、文件系统、调度器等作为域运行。驱动域禁止 `unsafe`，因此旧驱动
不能原样复制。

## 阶段

| 阶段 | 目标 | 主要工作 | 验收 |
|---|---|---|---|
| M0 基线与构建 | 跑通未修改的 isolation | 非交互 QEMU 构建脚本；kernel、domains、initramfs、shell | QEMU 启动到 shell，域正常装载 |
| M1 回归骨架 | 固化可重复测试 | 复用 PTY 会话库；1/2/4/8 核、磁盘、动态域加载场景 | 场景可重复执行，日志稳定 |
| M2 K3 可信基 | 让 K3 进入内核与最小域集合 | 新增 `k3` 平台配置；链接地址、内存与设备地址空间；DTB、SBI、CPU 数量；高地址 QEMU 回归 | K3 诊断镜像启动；1/2/8 核可用 |
| M3 中断与控制台 | 替换 PLIC 假设 | AIA 中断域；K3 UART 的 XScale 适配；控制台输入与 IRQ 传递 | K3 上可交互 shell，多核正常 |
| M4 K3 存储 | 块设备与文件系统域 | SDHCI 只读块设备域；FAT 域挂载 `/mnt`；QEMU virtio 不回归 | 板上列出并读取文件 |
| M5 PCIe/NVMe | 在域架构下接入 NVMe | TCB 内 QEMU ECAM 与 K3 主机桥；APMU、PHY、PERST#、LTSSM、iATU；NVMe 块设备域；分区与 FAT | QEMU 与 K3 均能 Identify、读取文件 |
| M6 收尾 | 固化成果 | 干净构建；完整测试矩阵；文档；分组提交；可选域故障与重载测试 | 全部场景通过，工作区干净 |

M0 已完成，记录见 [`../setup/qemu-baseline.md`](../setup/qemu-baseline.md)。M1 已完成，
记录见 [`../testing/qemu-matrix.md`](../testing/qemu-matrix.md)：QEMU 可按 1/2/4/8 核
重复构建与启动，`dvfs` 可从 FAT 盘装载 `vfs2` 并替换 `vfs` 域，日志降噪后可稳定断言。

M2 已完成，记录见 [`../setup/k3-platform.md`](../setup/k3-platform.md)、
[`../testing/k3-qemu.md`](../testing/k3-qemu.md) 与
[`../testing/k3-board.md`](../testing/k3-board.md)：K3 内核链接到 `0x102200000`，
在高地址 QEMU 与真实 BananaPi BPI-SM10 上以 1/2/8 核完成 DTB、内存、分页、
initrd 重定位与从 hart 启动，FIT 可由 U-Boot `bootm` 加载。

M3 已完成，记录见 [`../setup/k3-console.md`](../setup/k3-console.md)、
[`../setup/k3-aia.md`](../setup/k3-aia.md) 与
[`../testing/k3-shell.md`](../testing/k3-shell.md)：域构建切换到 `PLATFORM=k3`，
K3 XScale UART 由 IMSIC/APLIC 驱动，QEMU 使用 UART IRQ 10，板端使用 IRQ 42。
QEMU 1/2/8 核与真实板卡 2/8 核均可交互。

M4 已完成，记录见 [`../setup/k3-storage.md`](../setup/k3-storage.md) 与
[`../testing/k3-storage.md`](../testing/k3-storage.md)：新增 `k3_sd` 只读块设备
域，复用 `shadow_blk`/`cache_blk` 块栈，在板端把 SD 卡 FAT 分区挂载到
`/mnt`，2 核与 8 核均能读取 `HELLO.TXT`。无卡时跳过块栈并继续启动。

M4 之后的 SD/FAT 写扩展已完成：新增 CMD24 单块写、`cache_blk` 脏页回写、
devfs 的 flush/fsync 与 VFS close flush。写支持由 `K3_SD_WRITE=1` 启用，
默认仍编译为只读。QEMU `fat-write` 与板端写、重启持久化、删除测试均已通过。

M5A 已完成，记录见 [`../setup/qemu-nvme.md`](../setup/qemu-nvme.md) 与
[`../testing/qemu-nvme.md`](../testing/qemu-nvme.md)：TCB 增加 ECAM 枚举与
BAR 分配，新增只读 `nvme` 块设备域，QEMU 1/2/8 核均能 Identify、挂载 FAT
并读取文件。M5B 只读取证完成，但真实 K3 的两个已启用端口均 Link down，
U-Boot 枚举不到 NVMe，记录见
[`../setup/k3-pcie-recon.md`](../setup/k3-pcie-recon.md)。M5B-0 的 TCB 代码
路径已完成：解析 `spacemit,k3-pcie`、按板卡条件映射 PCIe/APMU、识别 iATU
布局、检查链路，并在 Link down 时安全跳过。实现见
[`../setup/k3-pcie.md`](../setup/k3-pcie.md)。

在没有可用 NVMe 的情况下，枚举、BAR 与 iATU 逻辑已抽到 `base/pci-core`，
并用寄存器模型做主机侧单元测试，见
[`../testing/pcie-core.md`](../testing/pcie-core.md)。RAM DTB 启用 Port4 的
实验未生效，因为 U-Boot 驱动模型在启动时已完成绑定。

正常启动板上的 Linux 后确认：Port4（`81000000`）链路 up，设备是
`10ec:b852` RTL8852 WiFi；Port0（x4 M.2）在 Linux 完整初始化后仍 Link
down，日志中没有 `nvme` 或 class `0x010802`。因此当前板卡没有可被 Linux
发现的 NVMe，M5B/M5C 的真实硬件验收需要换一块确实装盘的板卡。证据见
[`../setup/k3-pcie-recon.md`](../setup/k3-pcie-recon.md)。

M6 的离硬件部分已完成。TCB 中 `sys_update_domain` 与 `sys_reload_domain`
原本在遇到不支持的域类型时 `panic!`，现在返回 `AlienError::EINVAL`。
QEMU 新增两个隔离性场景：`blk-crash` 让块域在首次读块时 panic，验证
`shadow_blk` 捕获 `DOMAINCRASH` 后重读并继续启动；`block-swap` 先要求 TCB
拒绝不支持的替换，再把运行中的 `shadow_blk-1` 换成 `sshadow_blk` 并继续
读取 FAT。记录见
[`../testing/domain-recovery.md`](../testing/domain-recovery.md)，全矩阵见
[`../testing/full-matrix.md`](../testing/full-matrix.md)。

M5B/M5C 的真实硬件验收已暂缓：当前板卡没有可被 Linux 发现的 NVMe，需要
换板；M6 中依赖板端的部分只做了 2/8 核启动与 SD 读取回归。

M5B-1（K3 PCIe 自主初始化）完成了准备与 PHY 阶段：先参考 SpacemiT 公开
内核的 `wip/k3-pcie` 分支，后改用板端 `spacemit-com/linux-6.18` 的实现；
导出控制 DTB 的四个 PCIe 端点，并用只读探针 `k3-pcie-probe` 实测 APMU、
Port0 PHY 与 rcal 寄存器。结论是
Port4 的 DBI/PHY 在时钟关闭时会挂死总线，且其 app 块低 3 位为 0、bit30
仍保持 PHY 复位；Port0/Port3 的对应位为 1。单步写入确认了 bit0–2 是
DBI 时钟门控，置位后 DBI 可读。随后按板端 `spacemit_pcie_phy.c` 完成
Port4 PHY 初始化：清除 bit30、写 PHY 内部时钟、配置 PLL 与 lane，PLL 在
约 7.7 ms 内锁定，寄存器状态与 Port0 一致。记录见
[`../setup/k3-pcie-selfinit.md`](../setup/k3-pcie-selfinit.md)。

链路训练（SOFT_RESET、PERST# 时序、LTSSM_EN 与配置空间读取）已完成方案
设计，但按当前决定暂停，待确认后继续。

## 暂缓项

以下工作不阻塞当前里程碑，按决定暂缓：

| 项目 | 状态 | 重新开始的条件 |
|---|---|---|
| Port4 链路训练 | 方案已设计，未执行 | 明确要继续做 PCIe 硬件实验 |
| Port4 配置空间读取 | 依赖链路 | 链路 up 后映射 `0x12c0000000` |
| M5B/M5C 真实 NVMe 验收 | 等待硬件 | 换到 Linux 能发现 NVMe 的板卡 |
| RTL8852 WiFi 驱动 | 未列入范围 | 有无线网络需求时单独立项 |

## 与旧计划的对应

```text
旧阶段 0        -> M0
旧阶段 1–3      -> M2
旧阶段 4–7      -> M3
旧阶段 8        -> M4
旧阶段 9        -> M5
旧阶段 10       -> M6
```

## 主要风险

- isolation 只针对 QEMU 与 VF2，K3 需要同时修改 TCB、平台配置和域构建体系。
- PLIC 到 AIA 是架构替换，不是地址替换。
- QEMU 侧目前只有 virtio-mmio，NVMe 需要先补 PCIe 基线。
- 块设备与 NVMe 域需要安全的 MMIO 与 DMA 抽象，不能直接复用旧驱动。
- initramfs 要携带多个域 ELF，镜像体积与启动时间会上升。
- 第三方 crate 不 vendor，首次构建依赖网络或本地 Cargo 缓存。

## 下一步

NVMe 与 PCIe 硬件验收暂缓后，当前可推进的工作不依赖带盘板卡：

1. 保持 QEMU 7 场景、K3 6 场景与 `pci-core` 单元测试通过。
2. 增加板端可重复回归：1/2/8 核 shell、SD 挂载与 PCIe 降级，并对已知
   会话抖动重试。
3. 验证块域反复热替换的资源回收；必要时扩展 `sys_reload_domain`。
4. 把域集合从 `cfg` 静态列表改为平台清单。
5. 视需要补充 SD/FAT 写、以太网或 CI；K3 AI 核心 M7 已完成，M8-0/M8-1a
   的 IME int8/int4/FP16 微内核与 M8-3 的 4 路分块、8 hart 并行也已跑通，16 hart、
   绑定、RVV 上下文与 IME 基线可用，见 [`k3-ai-cores.md`](k3-ai-cores.md)。

以下硬件工作等重新确认后再做：

1. 换到确实装有 NVMe 的板卡（优先 BananaPi BPI-SM10），先正常启动 Linux。
2. 确认 `dmesg` 出现 class `0x010802` 设备与 `nvme` 日志。
3. 再跑 Alien 只读取证；出现 `Link up` 后验证 iATU/BAR 映射。
4. 复用现有 `nvme` 域完成 Identify、分区与 `/mnt` 挂载。

M6 的离硬件部分已完成，见 [`../testing/full-matrix.md`](../testing/full-matrix.md)。
