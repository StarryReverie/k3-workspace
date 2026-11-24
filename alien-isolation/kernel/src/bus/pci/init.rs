//! Minimal Port4 PHY initialization for the K3 probe image.
//!
//! Ported from the board kernel's `spacemit_pcie_phy.c` (x1 path, port E).
//! It enables the port's clocks, releases the PHY reset, programs the single
//! lane and polls for PLL lock. PERST# and LTSSM are left alone, so no link
//! training happens and the slot device is not touched.

use basic::io::SafeIORegion;
use platform::{config::CLOCK_FREQ, println};

use crate::timer::read_timer;

const PORT4_CTRL: usize = 0xd428_29e8;
const PHY4: usize = 0x8220_0000;

const PHY_RESET_CFG: usize = 0x04;
const PHY_CLK_CFG: usize = 0x08;
const PHY_MODE_CFG: usize = 0x0c;
const PHY_RCV_DONE: usize = 0x18;
const PHY_PU_SEL: usize = 0x40;
const PCIE_RX_REG1: usize = 0x50;
const PHY_PLL_REG1: usize = 0x58;
const PHY_PLL_REG2: usize = 0x5c;
const PHY_RX_REG_B: usize = 0x64;
const PHY_ADPT_CFG0: usize = 0x140;

const APP_HOLD_PHY_RST: u32 = 1 << 30;
const PHY_CLK_PLL_READY: u32 = 1 << 0;
const CFG_SW_PHY_INIT_DONE: u32 = 1 << 11;

fn read(io: &SafeIORegion, offset: usize) -> u32 {
    io.read_at::<u32>(offset).unwrap_or(0)
}

fn write(io: &SafeIORegion, offset: usize, value: u32) {
    let _ = io.write_at(offset, value);
}

fn set_bit(io: &SafeIORegion, offset: usize, bit: u32, set: bool) {
    let mut value = read(io, offset);
    if set {
        value |= bit;
    } else {
        value &= !bit;
    }
    write(io, offset, value);
}

fn dump(io: &SafeIORegion, label: &str) {
    println!(
        "K3 init: {} version={:#x} reset={:#x} clk={:#x} pll1={:#x} pll2={:#x}",
        label,
        read(io, 0x00),
        read(io, PHY_RESET_CFG),
        read(io, PHY_CLK_CFG),
        read(io, PHY_PLL_REG1),
        read(io, PHY_PLL_REG2),
    );
}

pub fn init_port4_phy() {
    let ctrl = SafeIORegion::from(PORT4_CTRL..PORT4_CTRL + 8);
    let phy = SafeIORegion::from(PHY4..PHY4 + 0x400);

    println!("K3 init: Port4 PHY start");
    dump(&phy, "before");

    // Enable the DBI/AXI clocks, then release the PHY reset.
    let before = read(&ctrl, 0);
    let mut value = before | 0x7;
    value &= !APP_HOLD_PHY_RST;
    write(&ctrl, 0, value);
    println!("K3 init: port4 ctrl {:#x} -> {:#x}", before, read(&ctrl, 0));

    // Select the 24 MHz reference clock and enable the reference output.
    let mut value = read(&phy, PHY_PLL_REG1);
    value &= 0xffff_0fff;
    value |= 0x0000_2000;
    write(&phy, PHY_PLL_REG1, value);

    set_bit(&phy, PHY_PLL_REG2, 1 << 21, false);

    let mut value = read(&phy, PCIE_RX_REG1);
    value &= !0x3;
    write(&phy, PCIE_RX_REG1, value);

    set_bit(&phy, PHY_PLL_REG2, 1 << 20, true);
    write(&phy, PCIE_RX_REG1, 0x0000_6505);

    // Disable spread spectrum on PLL1.
    let mut value = read(&phy, PHY_PLL_REG1);
    value &= 0xf0ff_ffff;
    write(&phy, PHY_PLL_REG1, value);

    // Lane clock and adaptation settings.
    set_bit(&phy, PHY_PU_SEL, 1 << 13, true);
    write(&phy, PHY_CLK_CFG, 0xf << 3);
    set_bit(&phy, PHY_ADPT_CFG0, 1 << 4, true);
    set_bit(&phy, PHY_RX_REG_B, 1 << 22, true);

    // Force receiver detection and dynamic lock.
    set_bit(&phy, PHY_RESET_CFG, 1 << 6, false);
    set_bit(&phy, PHY_MODE_CFG, 1 << 2, true);
    set_bit(&phy, PHY_RCV_DONE, 1 << 10, true);

    // Mark the PHY configuration as done and select the 24 MHz aux clock.
    set_bit(&phy, PHY_CLK_CFG, CFG_SW_PHY_INIT_DONE, true);
    let mut value = read(&phy, PHY_CLK_CFG);
    value &= !(0xf << 7);
    write(&phy, PHY_CLK_CFG, value);
    let mut value = read(&phy, PHY_CLK_CFG);
    value |= 0x2 << 7;
    write(&phy, PHY_CLK_CFG, value);

    // Poll for PLL lock, up to 100 ms as the board driver does.
    let timeout = CLOCK_FREQ / 10;
    let start = read_timer();
    let mut ready = false;
    while read_timer().wrapping_sub(start) < timeout {
        if read(&phy, PHY_CLK_CFG) & PHY_CLK_PLL_READY != 0 {
            ready = true;
            break;
        }
    }

    dump(&phy, "after");
    println!(
        "K3 init: Port4 PHY done, pll_ready={} elapsed_ticks={}",
        ready,
        read_timer().wrapping_sub(start)
    );
}
