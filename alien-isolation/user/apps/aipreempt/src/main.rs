#![no_std]
#![no_main]

extern crate alloc;

use alloc::{string::String, vec::Vec};
use core::arch::global_asm;

use Mstd::{
    println, process,
    time::{self, TimeVal},
};

global_asm!(include_str!("aipreempt.asm"));

extern "C" {
    fn ap_vlenb() -> usize;
    fn ap_busy(iters: usize);
}

/// How long each task keeps sampling.
const RUN_US: u64 = 700_000;
/// The kernel timer quantum is 100 ms. A task that is descheduled for one full
/// slice observes a gap near that value. Without timer preemption both tasks
/// run back-to-back and every gap stays at the sampling interval.
const MIN_GAP_US: u64 = 60_000;
/// Vector work between two samples.
const ITERS: usize = 100_000;

fn now_us() -> u64 {
    let mut tv = TimeVal::default();
    time::get_time_of_day(&mut tv);
    tv.tv_sec as u64 * 1_000_000 + tv.tv_usec as u64
}

/// Run CPU-bound vector work for RUN_US and return (samples, max gap).
fn probe() -> (u64, u64) {
    let start = now_us();
    let mut last = start;
    let mut max_gap = 0u64;
    let mut samples = 0u64;
    loop {
        unsafe {
            ap_busy(ITERS);
        }
        let now = now_us();
        let gap = now - last;
        if gap > max_gap {
            max_gap = gap;
        }
        last = now;
        samples += 1;
        if now - start >= RUN_US {
            return (samples, max_gap);
        }
    }
}

#[no_mangle]
fn main(_argc: usize, _argv: Vec<String>) -> isize {
    let cpu = process::getcpu();
    let vlenb = unsafe { ap_vlenb() };
    println!(
        "PREEMPT_START cpu={} vlenb={} mask={:#x}",
        cpu,
        vlenb,
        process::get_affinity()
    );

    // Put the whole test on one hart. The child inherits the mask, so two
    // CPU-bound tasks compete for the same timer-driven scheduler.
    let ret = process::set_affinity(1usize << cpu);
    if ret != 0 {
        println!("PREEMPT_PIN_FAILED cpu={} ret={}", cpu, ret);
        return 1;
    }

    let child = process::fork();
    if child == 0 {
        let (samples, gap) = probe();
        let ok = gap >= MIN_GAP_US;
        println!(
            "PREEMPT_PID pid={} cpu={} samples={} max_gap_us={} preempted={}",
            process::getpid(),
            process::getcpu(),
            samples,
            gap,
            if ok { 1 } else { 0 }
        );
        process::exit(if ok { 0 } else { 1 });
    }

    if child < 0 {
        println!("PREEMPT_FORK_FAILED ret={}", child);
        return 1;
    }

    let (samples, gap) = probe();
    let mut child_code = 1;
    process::waitpid(child as usize, &mut child_code);
    let ok = gap >= MIN_GAP_US && child_code == 0;
    println!(
        "PREEMPT_DONE cpu={} samples={} max_gap_us={} child={} ok={}",
        cpu,
        samples,
        gap,
        child_code,
        if ok { 1 } else { 0 }
    );
    if ok {
        0
    } else {
        1
    }
}
