#![no_std]
#![no_main]

extern crate alloc;

use alloc::{string::String, vec::Vec};

use Mstd::{println, process};

#[no_mangle]
fn main(_argc: usize, _argv: Vec<String>) -> isize {
    let cpu = process::getcpu();
    let mask = process::get_affinity();
    println!("WHEREAMI cpu={} mask={:#x}", cpu, mask);
    0
}
