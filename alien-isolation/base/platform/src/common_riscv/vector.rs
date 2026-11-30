//! Minimal RVV helpers shared by the platform layer.

use core::arch::asm;

use arch::ExtSstatus;

/// Read the vector register length in bytes.
///
/// Returns `None` when the hart does not implement the V extension. The
/// function temporarily enables the vector state so that the `vlenb` CSR is
/// accessible, then restores the previous `sstatus` value.
pub fn read_vlenb() -> Option<usize> {
    let old = ExtSstatus::read();
    let mut enabled = old;
    enabled.set_vs(1);
    enabled.write();

    // On harts without V, the VS field is WARL and reads back as zero.
    if ExtSstatus::read().vs() == 0 {
        old.write();
        return None;
    }

    let vlenb: usize;
    unsafe {
        asm!(
            ".option push",
            ".option arch, +v",
            "csrr {vlenb}, vlenb",
            ".option pop",
            vlenb = out(reg) vlenb,
        );
    }

    old.write();
    Some(vlenb)
}
