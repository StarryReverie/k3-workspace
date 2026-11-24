//! Read-only register dump for the K3 PCIe, PHY and APMU blocks.
//!
//! This module is only compiled into `k3-pcie-probe` diagnostic images. It
//! never writes to the device; the goal is to capture the state U-Boot leaves
//! behind so the self-initialization sequence can use measured offsets.
//!
//! Port0 (the x4 M.2 slot) is initialized by U-Boot and serves as a reference;
//! Port4 (the x1 slot that Linux links up with the RTL8852 WiFi card) is the
//! target of the self-initialization experiment.

use basic::io::SafeIORegion;
use platform::println;

const DBI_PORTA: usize = 0x8000_0000;
const PHY_PORTA: usize = 0x81d0_0000;
const APMU_BASE: usize = 0xd428_2800;
const LINK_PORTA: usize = 0xd428_29f0;
const LINK_PORT4: usize = 0xd428_29e8;
const APB_SPARE: usize = 0xd409_0178;

/// Candidate APMU registers around the PCIe control block.
const APMU_REGS: &[(usize, &str)] = &[
    (0x1c8, "ctrl_c"),
    (0x1cc, "ctrl_c+4"),
    (0x1d0, "ctrl_b"),
    (0x1d4, "ctrl_b+4"),
    (0x1d8, "mgmt"),
    (0x1dc, "mgmt+4"),
    (0x1e0, "ctrl_d"),
    (0x1e4, "ctrl_d+4"),
    (0x1e8, "ctrl_e"),
    (0x1ec, "ctrl_e+4"),
    (0x1f0, "ctrl_a"),
    (0x1f4, "ctrl_a+4"),
];

/// Registers used by the K3 PCIe PHY driver (`phy-k3-common.c`).
const PHY_REGS: &[(usize, &str)] = &[
    (0x00, "version"),
    (0x04, "reset_cfg"),
    (0x08, "clk_cfg"),
    (0x0c, "mode_cfg"),
    (0x40, "pu_sel"),
    (0x54, "pu_ck"),
    (0x58, "pll1"),
    (0x5c, "pll2"),
    (0x60, "rx_a"),
    (0x64, "rx_b"),
    (0xb4, "rxeq_time"),
    (0x140, "adpt_cfg0"),
];

fn dump(label: &str, region: &SafeIORegion, base: usize, regs: &[(usize, &str)]) {
    println!("K3 probe: {} base={:#x}", label, base);
    for (offset, name) in regs {
        match region.read_at::<u32>(*offset) {
            Ok(value) => {
                println!("  +{:#04x} {:<10} = {:#010x}", offset, name, value);
            }
            Err(_) => {
                println!("  +{:#04x} {:<10} = <fault>", offset, name);
            }
        }
    }
}

pub fn probe() {
    println!("K3 probe: read-only PCIe register dump");
    // Port4's DBI and PHY blocks are clock-gated until the controller is
    // initialized. Reading them hangs the bus (measured 2026-11-24), so the
    // probe only touches the always-on APMU and the Port0 blocks that U-Boot
    // already enabled.
    println!("K3 probe: skip gated Port4 dbi/phy, Port0 is the reference");

    let dbi_a = SafeIORegion::from(DBI_PORTA..DBI_PORTA + 0x1000);
    let link_a = SafeIORegion::from(LINK_PORTA..LINK_PORTA + 8);
    let link_4 = SafeIORegion::from(LINK_PORT4..LINK_PORT4 + 8);
    let apmu = SafeIORegion::from(APMU_BASE..APMU_BASE + 0x1000);
    let phy_a = SafeIORegion::from(PHY_PORTA..PHY_PORTA + 0x1000);
    let spare = SafeIORegion::from(APB_SPARE..APB_SPARE + 8);

    dump("dbi-port0", &dbi_a, DBI_PORTA, &[(0, "id"), (8, "class")]);
    dump(
        "link-port0",
        &link_a,
        LINK_PORTA,
        &[(0, "irq_en"), (4, "link_sts")],
    );
    dump(
        "link-port4",
        &link_4,
        LINK_PORT4,
        &[(0, "irq_en"), (4, "link_sts")],
    );
    dump("apmu", &apmu, APMU_BASE, APMU_REGS);
    dump("phy-port0", &phy_a, PHY_PORTA, PHY_REGS);
    dump(
        "apb-spare",
        &spare,
        APB_SPARE,
        &[(0, "pu_cal"), (4, "rcal_hsio")],
    );
}
