#![no_std]
#![no_main]

extern crate alloc;

use alloc::{string::String, vec::Vec};
use core::arch::global_asm;

use Mstd::{println, process, thread::m_yield};

global_asm!(include_str!("vstate.asm"));

extern "C" {
    fn vec_vlenb() -> usize;
    fn vec_set(pattern: u64) -> usize;
    fn vec_store(buf: *mut u64) -> usize;
}

fn pattern_for(pid: isize) -> u64 {
    0x5a5a_0000_0000_0000 | ((pid as u64 & 0xffff) << 16) | 0x1234
}

fn run_pattern() -> bool {
    let pid = process::getpid();
    let cpu = process::getcpu();
    let vlenb = unsafe { vec_vlenb() };
    if vlenb == 0 {
        println!("VSTATE_NO_V cpu={}", cpu);
        return false;
    }

    let pattern = pattern_for(pid);
    let vl = unsafe { vec_set(pattern) };
    for _ in 0..200 {
        m_yield();
    }

    let mut buf = [0u64; 16];
    let stored = unsafe { vec_store(buf.as_mut_ptr()) };
    let mut ok = stored == vl && vl > 0 && vl <= buf.len();
    for word in buf.iter().take(vl.min(buf.len())) {
        if *word != pattern {
            ok = false;
        }
    }

    if ok {
        println!(
            "VSTATE_OK pid={} cpu={} vlenb={} vl={}",
            pid, cpu, vlenb, vl
        );
    } else {
        println!(
            "VSTATE_FAIL pid={} cpu={} vlenb={} vl={} stored={}",
            pid, cpu, vlenb, vl, stored
        );
    }
    ok
}

#[no_mangle]
fn main(_argc: usize, _argv: Vec<String>) -> isize {
    let child = process::fork();
    if child == 0 {
        let ok = run_pattern();
        process::exit(if ok { 0 } else { 1 });
    }

    if child < 0 {
        println!("VSTATE_FORK_FAILED");
        return 1;
    }

    let self_ok = run_pattern();
    let mut child_code = 1;
    process::waitpid(child as usize, &mut child_code);
    if self_ok && child_code == 0 {
        let cpu = process::getcpu();
        let vlenb = unsafe { vec_vlenb() };
        println!("VSTATE_DONE cpu={} vlenb={}", cpu, vlenb);
        0
    } else {
        println!("VSTATE_FAIL parent child_code={}", child_code);
        1
    }
}
