#![feature(naked_functions)]
#![feature(box_into_inner)]
#![feature(trait_upcasting)]
#![feature(allocator_api)]
#![feature(alloc_layout_extra)]
#![feature(ptr_metadata)]
#![feature(let_chains)]
#![allow(clippy::declare_interior_mutable_const)]
#![no_std]
#![no_main]
#![feature(lang_items)]
#![allow(internal_features)]
mod panic;

#[macro_use]
extern crate platform;
#[macro_use]
extern crate log;
extern crate alloc;
mod bus;
mod domain;
mod domain_helper;
mod domain_loader;
mod domain_proxy;
mod error;
mod sync;
mod task;
mod timer;
mod trap;

use core::{
    hint::spin_loop,
    sync::atomic::{AtomicBool, Ordering},
};

/// Set by the boot hart after the kernel address space and the domain set are
/// ready. Secondary harts must not touch paging or the frame allocator before
/// this point.
static BOOT_DONE: AtomicBool = AtomicBool::new(false);

#[no_mangle]
fn main(hart_id: usize) {
    #[cfg(feature = "k3-diag")]
    diag_main(hart_id);
    #[cfg(not(feature = "k3-diag"))]
    normal_main(hart_id);
}

/// K3 diagnostic path: verify DTB, memory, paging and secondary harts.
///
/// The domain set still assumes PLIC, virtio and the QEMU UART, so it is not
/// started here. M3 replaces the interrupt and console paths before domains
/// are enabled on K3.
#[cfg(feature = "k3-diag")]
fn hart_class_and_vlen(hart: usize) -> (platform::CpuClass, usize) {
    let topology = platform::cpu_topology();
    let vlenb = if topology.has_vector(hart) {
        platform::read_vlenb().unwrap_or(0)
    } else {
        0
    };
    (topology.class(hart), vlenb)
}

#[cfg(feature = "k3-diag")]
fn diag_main(hart_id: usize) {
    if platform::boot_hart() == hart_id {
        println!("Boot hart {}", hart_id);
        let machine_info = platform::platform_machine_info();
        println!("{:#?}", machine_info);
        mem::init_memory_system(machine_info.memory.end, true);
        arch::allow_access_user_memory();
        #[cfg(feature = "k3-pcie-probe")]
        bus::pci::probe_k3_registers();
        #[cfg(feature = "k3-pcie-init")]
        bus::pci::init_port4_phy();
        let (class, vlenb) = hart_class_and_vlen(hart_id);
        println!("hart {} class={:?} vlenb={}", hart_id, class, vlenb);
        println!("K3_BOOT_OK");
        BOOT_DONE.store(true, Ordering::SeqCst);

        // Wait for every hart that this build is expected to start. A short
        // timeout keeps a failed A100 start visible instead of hanging the
        // whole diagnostic image.
        let expected = platform::cpu_topology().online_mask();
        let deadline = arch::read_timer() + platform::config::CLOCK_FREQ * 5;
        while platform::online_mask() & expected != expected {
            if arch::read_timer() >= deadline {
                break;
            }
            spin_loop();
        }
        let online = platform::online_mask() & expected;
        println!("K3_SMP_READY={}", online.count_ones());
        if online != expected {
            println!("K3_SMP_MISSING={:#x}", expected & !online);
        }
    } else {
        while !BOOT_DONE.load(Ordering::SeqCst) {
            spin_loop();
        }
        mem::init_memory_system(0, false);
        arch::allow_access_user_memory();
        let (class, vlenb) = hart_class_and_vlen(arch::hart_id());
        println!(
            "hart {} start... class={:?} vlenb={}",
            arch::hart_id(),
            class,
            vlenb
        );
        platform::mark_cpu_online(arch::hart_id());
    }
    loop {
        spin_loop();
    }
}

#[cfg(not(feature = "k3-diag"))]
fn normal_main(hart_id: usize) {
    if platform::boot_hart() == hart_id {
        println!("Boot hart {}", hart_id);
        let machine_info = platform::platform_machine_info();
        println!("{:#?}", machine_info);
        mem::init_memory_system(machine_info.memory.end, true);
        arch::allow_access_user_memory();
        bus::init_with_dtb().unwrap();
        trap::init_trap_subsystem();

        domain::load_domains().unwrap();
        BOOT_DONE.store(true, Ordering::SeqCst);
    } else {
        while !BOOT_DONE.load(Ordering::SeqCst) {
            spin_loop();
        }
        mem::init_memory_system(0, false);
        arch::allow_access_user_memory();
        trap::init_trap_subsystem();
        println!("hart {} start...", arch::hart_id());
    }
    #[cfg(feature = "test")]
    panic::test_unwind();
    timer::set_next_trigger();
    println!("Begin run task...");
    task::run_task();
}
