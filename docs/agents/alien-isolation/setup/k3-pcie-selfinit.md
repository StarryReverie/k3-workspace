# K3 PCIe 自主初始化准备

适用硬件：BananaPi / SpacemiT K3（`spacemit k3 com260 ifx board`）
适用系统：AlienOS `isolation`，K3 平台
记录时间：2026-11-24
相关文档：[`k3-pcie.md`](k3-pcie.md)、[`k3-pcie-recon.md`](k3-pcie-recon.md)、
[`../testing/pcie-core.md`](../testing/pcie-core.md)

本文记录 M5B-1 的准备与 PHY 阶段：用公开的 SpacemiT 内核作为参考，配合
板端只读寄存器探针，确定 Port4（`pcie@81000000`）自主初始化所需的寄存器与
依赖项。3.3 节之前为只读取证，3.3 节之后包含受控的 Port4 寄存器写入实验。

## 1. 参考实现

SpacemiT 公开内核的 `wip/k3-pcie` 分支包含 K3 支持：

| 文件 | 内容 |
|---|---|
| `drivers/pci/controller/dwc/pcie-spacemit-k1.c` | K1/K3 主机控制器，含 `spacemit,k3-pcie` |
| `drivers/phy/spacemit/phy-k3-common.c` | K3 PCIe PHY 初始化与 rcal 校准 |
| `drivers/clk/spacemit/ccu-k3.c` | K3 CCU，含 PCIe 每端口时钟门控 |
| `include/soc/spacemit/k3-syscon.h` | APMU 寄存器偏移 |

参考提交：`bb0989c04ec719d9d5d2ae63ba314aefa108a89a`。

板端内核的驱动名是 `pcie_dw_spacemit`，比该分支更新；因此寄存器偏移以
板端实测为准，公开源码只提供初始化顺序。

## 2. 控制 DTB 事实

从 U-Boot 控制 DTB 导出的 PCIe 端口：

| 端口 | 节点 | app / link 块 | clock | reset | lanes | status |
|---|---|---|---|---|---|---|
| 0 | `pcie@80000000` | `0xd42829f0` | 246 (`0xf6`) | 135 (`0x87`) | 4 | okay |
| 1 | `pcie@80400000` | `0xd42829d0` | 247 (`0xf7`) | 136 (`0x88`) | 2 | disabled |
| 3 | `pcie@80c00000` | `0xd42829e0` | 249 (`0xf9`) | 138 (`0x8a`) | 1 | okay |
| 4 | `pcie@81000000` | `0xd42829e8` | 250 (`0xfa`) | 139 (`0x8b`) | 1 | disabled |

端口 2 没有对应节点。

共同属性：

```text
spacemit,pcie-mgmt = <0xd42829d8>       共享的 PCIe 子系统管理寄存器
APMU 基址           = 0xd4282800
APB spare           = 0xd4090178        8 字节，PHY 校准
CCU / reset         = 0xd4050000        合并式 spacemit,k3-ccu / k3-reset
```

Port4 的 PHY：

```text
pcie-phy5@82200000 {
    compatible = "spacemit,k3-pcie-phy";
    reg = <0x82200000 0x400>, <0xd4090178 8>;
    spacemit,phy-id = <5>;
    spacemit,num-lanes = <1>;
    status = "okay";
}
```

Port0 使用 `pcie-phy0/1`（phy-id 0、1，各 2 lane）。

## 3. 只读探针

`k3-pcie-probe` 是诊断镜像里的只读探针，入口在
`kernel/src/bus/pci/probe.rs`：

```bash
K3_PCIE_PROBE=1 ./scripts/alien-isolation/build-k3.sh \
    --mode diag --smp 1 --out alien-isolation/build/k3-probe/smp-1
```

探针读取 APMU、Port0 的 DBI/PHY、APB spare，以及 Port0/Port4 的 app 块。
它**不读 Port4 的 DBI、ATU 或 PHY**：这些块在时钟关闭时访问会让总线挂死
（实测 2026-11-24，板子停在探针中，只能断电恢复）。

### 3.1 实测结果

```text
link-port0  irq_en   = 0x000003ff
link-port0  link_sts = 0x83bf0000
link-port4  irq_en   = 0x40000700
link-port4  link_sts = 0x003f0000

APMU +0x1c8 = 0x40000700   +0x1cc = 0x00bf0000
APMU +0x1d0 = 0x40000700   +0x1d4 = 0x00bf0000
APMU +0x1d8 = 0x000000f4   +0x1dc = 0x00000000   (共享 mgmt)
APMU +0x1e0 = 0x0000037f   +0x1e4 = 0x03bf0000
APMU +0x1e8 = 0x40000700   +0x1ec = 0x003f0000
APMU +0x1f0 = 0x000003ff   +0x1f4 = 0x83bf0000

PHY Port0:
  +0x00 version   = 0x00000302
  +0x04 reset_cfg = 0x00004000
  +0x08 clk_cfg   = 0x00000979    bit0 PLL_READY, bit11 SW_INIT_DONE
  +0x0c mode_cfg  = 0x8f55a98c
  +0x40 pu_sel    = 0xa4082001
  +0x54 pu_ck     = 0x03032802
  +0x58 pll1      = 0x30002000
  +0x5c pll2      = 0xa0519c80
  +0x60 rx_a      = 0xdf987810
  +0x64 rx_b      = 0x062888b4
  +0xb4 rxeq_time = 0x0000c350
  +0x140 adpt_cfg0= 0x00000040

APB spare:
  +0x00 pu_cal    = 0x00021087    bit17 PU_CAL
  +0x04 rcal_hsio = 0x0002d56a    bit8 CAL_DONE
```

### 3.2 解读

- Port0 与 Port3 由 U-Boot 初始化：其 app 块低 3 位为 1，PHY 与 rcal 已
  完成；两者链路状态位仍显示 Link down，与 Linux 的观察一致。
- Port4 的 app 块为 `0x40000700`：bit30 置位（PHY 保持复位），低 3 位
  为 0（DBI/SLV/MSTR 时钟关闭），因此访问其 DBI 会挂总线。
- 共享 `mgmt` 为 `0xf4`，低 5 位为 `0x14`；按组合 PHY 驱动，这属于
  PCIe/USB3 lane matrix 配置。
- PHY Port0 的基线值可作为 PHY 初始化完成后的对照。

### 3.3 单步写入结果

在 U-Boot 中只置 Port4 app 块的 bit0–2：

```text
mw.l 0xd42829e8 0x40000707
md.l 0xd42829e8 1        -> 40000707
md.l 0x80000000 1        -> 0002201f   (Port0 对照)
md.l 0x81000000 4        -> 70211e5d 00100000 07800001 00010000
md.l 0x81000070 1        -> 00420010
md.l 0x81000710 1        -> 00010120
```

结论：

- bit0–2 是 PCIe 端口的 DBI/AXI 时钟门控。置位后 Port4 的 DBI 不再挂死，
  说明时钟路径正确。
- Port4 的 DBI 内容不是 `201f:0002`，而是未初始化值。完整序列仍需软复位
  并写入 vendor/device ID。
- 该写入只改变 APMU 的 3 个位，掉电即恢复，不影响 Port0/Port3。

### 3.4 PHY 可访问性

同样的时钟写入后，Port4 PHY 也可访问：

```text
md.l 0x82200000 4 -> 00000302 00000040 00000178 8f55a988
md.l 0x82b00000 2 -> 00c0a000 88000000
```

与 Port0 的 PHY 对照：

| 寄存器 | Port0 | Port4 |
|---|---|---|
| version | `0x302` | `0x302` |
| reset_cfg | `0x4000` | `0x0040` |
| clk_cfg | `0x0979`（PLL_READY、INIT_DONE） | `0x0178`（均未置位） |
| mode_cfg | `0x8f55a98c` | `0x8f55a988` |

Port4 的 PHY 时钟已经打开（app 块 bit8–10 原本就置位），但 PLL 未锁定、
初始化未完成。因此下一步只需执行 PHY 初始化序列，不涉及 PERST# 与
LTSSM。

### 3.5 板端 PHY 初始化结果

初期按 `phy-k3-common.c` 实现时 PLL 不锁。改用板端内核真正的实现
`drivers/pci/controller/dwc/spacemit_pcie_phy.c`（x1、port E 路径）后成功：

```text
K3 init: before  version=0x302 reset=0x40   clk=0x178  pll1=0x3000f000 pll2=0xa0619c80
K3 init: port4 ctrl 0x40000700 -> 0x707
K3 init: after   version=0x302 reset=0x4000 clk=0x979  pll1=0x30002000 pll2=0xa0519c80
K3 init: Port4 PHY done, pll_ready=true elapsed_ticks=185357
```

`185357` 个 24 MHz tick 约 7.7 ms。初始化后的 `reset_cfg`、`clk_cfg`、
`pll1`、`pll2` 与 Port0 完全一致。

与第一次尝试相比，缺失的关键步骤是：

1. **清除 app 寄存器 bit30**（`APP_HOLD_PHY_RST`），否则 PHY 一直在复位；
2. **向 PHY `0x08` 写 `0x78`**，打开 RX/TX/PCLK/PIPE 四个内部时钟；
3. `0x140` bit4、`0x64` bit22、`0x18` bit10；
4. `init_done` 置位后先清 `0x08[10:7]`，再写 bit8（24 MHz aux clock）；
5. 最后才轮询 `0x08` bit0（PLL ready）。

之前参考的 `phy-k3-common.c` 对应另一种 PHY 绑定，序列不完整。

## 4. 与参考驱动的对应

板端 `pcie-spacemit.c` 的 probe 顺序如下；公开 `wip/k3-pcie` 分支的
`pcie-spacemit-k1.c` 顺序相近，但寄存器偏移与 PHY 实现应以板端为准：

```text
clear LTSSM_EN
APMU soft reset (2ms)
enable clocks / deassert resets
set AUX_PWR_DET, clear APP_HOLD_PHY_RST
PHY init + rcal（板端为 spacemit_pcie_phy.c）
assert PERST# 100ms, RC mode, release PERST#
GEN3 EQ、vendor/device ID、关 ASPM L1
set LTSSM_EN，轮询 link status
```

其中 `APP_HOLD_PHY_RST` 为 bit30、`LTSSM_EN` 为 bit6、`AUX_PWR_DET` 为
bit9，与 Port0/Port4 的实测值一致：Port0 的 bit6/9 为 1、bit30 为 0；
Port4 的 bit30 为 1、bit6 为 0。

PHY 部分必须使用板端的 `spacemit_pcie_phy.c`。此前参考的
`phy-k3-common.c` 对应另一种绑定，序列不完整，实测 PLL 不锁定。

## 5. 暂缓项与后续入口

1. 已完成：Port4 时钟、DBI/PHY 可访问性、PHY 初始化与 PLL 锁定。
2. 链路训练（`phy_ahb` 软复位、清 LTSSM、PERST# 低/高时序、`LTSSM_EN`，
   以及轮询 `phy_ahb+0x4` 的 bit1 与 bit12）已完成方案设计，当前暂缓，
   待重新确认后继续。
3. 若链路 up，再映射 Port4 配置窗口（`0x12c0000000`），用 iATU 读
   `01:00.0` 的 vendor/device。
4. 全过程放在专用 `k3-pcie-probe` 镜像中，默认启动路径不变。

## 6. 风险

| 风险 | 现象 | 处理 |
|---|---|---|
| 访问被门控的 PCIe 块 | 总线挂死，串口无响应 | 先开时钟；断电重启恢复 |
| lane matrix 配置错误 | USB3 端口不可用 | 只改 Port4 相关位；重启恢复 |
| PERST# 时序错误 | 设备不出现或链路不稳 | 按 100ms 规范与参考驱动 |
| 槽位供电缺失 | 时钟与链路都正常但无设备 | 用 DTB 的 `vpcie3v3` 或 GPIO 排查 |
