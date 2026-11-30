#![no_std]
#![no_main]

extern crate alloc;

use alloc::{string::String, vec::Vec};
use core::arch::global_asm;

use Mstd::{println, process};

global_asm!(include_str!("vbind.asm"));

extern "C" {
    fn vbind_set(pattern: u64);
}

#[no_mangle]
fn main(_argc: usize, _argv: Vec<String>) -> isize {
    let cpu = process::getcpu();
    // Dirty the vector state before asking to move to the other core class.
    unsafe {
        vbind_set(0xfeed_0000_0000_0000 | cpu as u64);
    }

    let target = if cpu >= 8 { 0x1 } else { 0xff00 };
    let ret = process::set_affinity(target);
    if ret == -22 {
        println!("VBIND_REJECT cpu={} ret={}", cpu, ret);
        0
    } else {
        println!("VBIND_UNEXPECTED cpu={} ret={}", cpu, ret);
        1
    }
}
