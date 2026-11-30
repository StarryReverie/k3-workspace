#![no_std]
#![feature(naked_functions)]
#[macro_use]
pub mod console;
mod common_riscv;
mod logger;
#[cfg(qemu_riscv)]
mod qemu_riscv;
#[cfg(k3)]
mod k3_riscv;

#[cfg(vf2)]
mod starfive2_riscv;

pub use common_riscv::{
    basic::{CpuClass, CpuTopology, MachineInfo as PlatformInfo},
    sbi::remote_fence_i,
    vector::read_vlenb,
};
#[cfg(qemu_riscv)]
use qemu_riscv::*;
#[cfg(qemu_riscv)]
pub use qemu_riscv::{config, set_timer, system_shutdown};
#[cfg(k3)]
use k3_riscv::*;
#[cfg(k3)]
pub use k3_riscv::{config, is_k3_board, set_timer, system_shutdown};
#[cfg(not(k3))]
pub fn is_k3_board() -> bool {
    false
}
use core::sync::atomic::{AtomicUsize, Ordering};

use spin::Once;

/// Hart that executed `platform_init`. Secondary harts enter `main` directly
/// and must never elect themselves as the boot hart.
static BOOT_HART: AtomicUsize = AtomicUsize::new(usize::MAX);
static CPU_TOPOLOGY: Once<CpuTopology> = Once::new();
static ONLINE_MASK: AtomicUsize = AtomicUsize::new(0);
#[cfg(vf2)]
pub use starfive2_riscv::{config, set_timer, system_shutdown};

use crate::common_riscv::sbi::hart_start;
#[cfg(vf2)]
use crate::starfive2_riscv::*;

extern "C" {
    fn sbss();
    fn ebss();
}

/// 清空.bss段
fn clear_bss() {
    unsafe {
        core::slice::from_raw_parts_mut(sbss as usize as *mut u8, ebss as usize - sbss as usize)
            .fill(0);
    }
}

pub fn platform_init(hart_id: usize, dtb: usize) {
    clear_bss();
    println!("{}", ::config::ALIEN_FLAG);
    init_dtb(Some(dtb));
    let topology =
        common_riscv::basic::cpu_topology_from_dtb(platform_dtb_ptr(), cfg!(k3) && is_k3_board());
    CPU_TOPOLOGY.call_once(|| topology);
    let machine_info = basic_machine_info();
    MACHINE_INFO.call_once(|| machine_info);
    logger::init_logger();
    BOOT_HART.store(hart_id, Ordering::Relaxed);
    mark_cpu_online(hart_id);
    init_other_hart(hart_id);
    unsafe { main(hart_id) }
}

fn init_other_hart(hart_id: usize) {
    let start_hart = if cfg!(vf2) { 1 } else { 0 };
    for i in start_hart..::config::CPU_NUM {
        if i != hart_id {
            let res = hart_start(i, _start_secondary as usize, 0);
            if res.error != 0 {
                println!("hart {} start failed: error={}", i, res.error);
                #[cfg(not(k3))]
                assert_eq!(res.error, 0);
            }
        }
    }
}

extern "C" {
    fn main(hart_id: usize);
    fn _start_secondary();
}

pub fn platform_dtb_ptr() -> usize {
    #[cfg(vf2)]
    return *starfive2_riscv::DTB.get().unwrap();
    #[cfg(qemu_riscv)]
    return *qemu_riscv::DTB.get().unwrap();
    #[cfg(k3)]
    return *k3_riscv::DTB.get().unwrap();
}

static MACHINE_INFO: Once<PlatformInfo> = Once::new();

pub fn platform_machine_info() -> PlatformInfo {
    MACHINE_INFO.get().unwrap().clone()
}

/// Hart that owns TCB initialization.
pub fn boot_hart() -> usize {
    BOOT_HART.load(Ordering::Relaxed)
}

/// CPU classes and masks parsed from the control device tree.
pub fn cpu_topology() -> CpuTopology {
    *CPU_TOPOLOGY.get().unwrap()
}

/// Record that a hart reached `main`. The boot hart calls this from
/// `platform_init`; secondary harts call it after their own initialization.
pub fn mark_cpu_online(hart: usize) {
    if hart < usize::BITS as usize {
        ONLINE_MASK.fetch_or(1usize << hart, Ordering::SeqCst);
    }
}

/// Harts that reached `main`, regardless of the expected topology.
pub fn online_mask() -> usize {
    ONLINE_MASK.load(Ordering::SeqCst)
}
