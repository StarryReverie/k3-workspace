#![no_std]
#![no_main]

extern crate alloc;

use alloc::{format, string::String, vec::Vec};

use Mstd::{println, process};

/// K3 A100 hart mask. hart 8-15 are the AI cores on the 16-hart build.
const AI_MASK: usize = 0xff00;

#[no_mangle]
fn main(_argc: usize, argv: Vec<String>) -> isize {
    if argv.len() != 2 {
        println!("Usage: ai <absolute-path>");
        return 2;
    }

    let ret = process::set_affinity(AI_MASK);
    if ret != 0 {
        println!("AI_BIND_FAILED ret={}", ret);
        return 1;
    }

    let path = format!("{}\0", argv[1]);
    let args = [path.as_ptr(), core::ptr::null()];
    let env = [core::ptr::null()];
    let ret = process::exec(&path, &args, &env);
    println!("AI_EXEC_FAILED ret={}", ret);
    1
}
