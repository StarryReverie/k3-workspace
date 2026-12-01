#![no_std]
#![no_main]

extern crate alloc;

use alloc::{string::String, vec, vec::Vec};
use core::{arch::global_asm, hint::black_box};

use Mstd::{
    println, process,
    time::{self, TimeVal},
};

global_asm!(include_str!("aicore.asm"));

extern "C" {
    fn ac_vlenb() -> usize;
    fn ac_dot8(a: *const i8, b: *const i8, n: usize) -> i64;
    fn ac_fma32(y: *mut f32, x: *const f32, n: usize, alpha: f32);
}

/// 64 KiB per int8 array. Keeps the worst-case i32 dot-product accumulator
/// below 2^31 for the 65536 elements.
const N8: usize = 65_536;
/// 256 KiB per f32 array.
const NF: usize = 65_536;
/// Wall-clock budget for every benchmark kernel.
const BUDGET_US: u64 = 100_000;

fn now_us() -> u64 {
    let mut tv = TimeVal::default();
    time::get_time_of_day(&mut tv);
    tv.tv_sec as u64 * 1_000_000 + tv.tv_usec as u64
}

fn next_rand(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn fill_i8(buf: &mut [i8], mut state: u64) {
    for value in buf.iter_mut() {
        *value = next_rand(&mut state) as i8;
    }
}

fn fill_f32(buf: &mut [f32], mut state: u64) {
    for value in buf.iter_mut() {
        let raw = (next_rand(&mut state) >> 40) as u32;
        // 24-bit signed range mapped to [-1, 1).
        *value = (raw as i32 - (1 << 23)) as f32 / 8_388_608.0;
    }
}

fn scalar_dot8(a: &[i8], b: &[i8]) -> i64 {
    let mut sum = 0i64;
    for i in 0..a.len() {
        sum += a[i] as i64 * b[i] as i64;
    }
    sum
}

/// Run `kernel` until `budget_us` of wall clock has passed. Calls are batched
/// so the timer syscall does not dominate short vector passes; slow kernels
/// use a small batch and fast ones a large batch.
fn bench(mut kernel: impl FnMut(), budget_us: u64, batch: u64) -> (u64, u64) {
    kernel();
    let start = now_us();
    let mut reps = 0u64;
    loop {
        for _ in 0..batch {
            kernel();
        }
        reps += batch;
        let elapsed = now_us() - start;
        if elapsed >= budget_us {
            return (reps, elapsed);
        }
    }
}

fn abs64(x: f64) -> f64 {
    if x < 0.0 {
        -x
    } else {
        x
    }
}

fn mib_s(bytes: u64, us: u64) -> u64 {
    if us == 0 {
        return 0;
    }
    ((bytes as u128 * 1_000_000) / us as u128 / (1024 * 1024)) as u64
}

/// Giga-ops per second scaled by 100, printed as an integer.
fn gops_x100(ops: u64, us: u64) -> u64 {
    if us == 0 {
        return 0;
    }
    (ops as u128 * 100 / (us as u128 * 1000)) as u64
}

fn report(name: &str, bytes: u64, ops: u64, reps: u64, us: u64) {
    println!(
        "BENCH {} us={} reps={} mib_s={} gops_x100={}",
        name,
        us,
        reps,
        mib_s(bytes, us),
        gops_x100(ops, us)
    );
}

#[no_mangle]
fn main(_argc: usize, _argv: Vec<String>) -> isize {
    let cpu = process::getcpu();
    let vlenb = unsafe { ac_vlenb() };
    let mask = process::get_affinity();
    println!("AI_CORE cpu={} vlenb={} mask={:#x}", cpu, vlenb, mask);

    // Narrow to the current hart so the benchmark does not migrate inside the
    // same core class. This is allowed after vector use because the class does
    // not change.
    let ret = process::set_affinity(1usize << cpu);
    if ret != 0 {
        println!("AI_PIN_FAILED cpu={} ret={}", cpu, ret);
        return 1;
    }
    println!("AI_PIN cpu={} mask={:#x}", cpu, process::get_affinity());

    let mut a = vec![0i8; N8];
    let mut b = vec![0i8; N8];
    fill_i8(&mut a, 0x1234_5678_9abc_def0);
    fill_i8(&mut b, 0x0fed_cba9_8765_4321);

    let sum_vec = unsafe { ac_dot8(a.as_ptr(), b.as_ptr(), N8) };
    let sum_scalar = scalar_dot8(&a, &b);
    let mut ok = sum_vec == sum_scalar;
    if !ok {
        println!(
            "AI_FAIL dot8 vec={} scalar={} cpu={} vlenb={}",
            sum_vec, sum_scalar, cpu, vlenb
        );
        return 1;
    }

    let mut x = vec![0f32; NF];
    let mut y = vec![0f32; NF];
    let mut y_ref = vec![0f32; NF];
    fill_f32(&mut x, 0xdead_beef_0bad_f00d);
    fill_f32(&mut y, 0x0bad_f00d_dead_beef);
    y_ref.copy_from_slice(&y);
    unsafe {
        ac_fma32(y.as_mut_ptr(), x.as_ptr(), NF, 0.5);
    }

    let mut max_ppm = 0u64;
    for i in 0..NF {
        let reference = y_ref[i] as f64 + 0.5 * (x[i] as f64);
        let got = y[i] as f64;
        let scale = if abs64(reference) > 1.0 {
            abs64(reference)
        } else {
            1.0
        };
        let ppm = (abs64(got - reference) / scale * 1_000_000.0) as u64;
        if ppm > max_ppm {
            max_ppm = ppm;
        }
    }
    ok = max_ppm <= 100;
    if !ok {
        println!("AI_FAIL fma32 max_ppm={} cpu={}", max_ppm, cpu);
        return 1;
    }

    println!(
        "AI_OK sum8={} scalar8={} fma_ppm={} cpu={} vlenb={}",
        sum_vec, sum_scalar, max_ppm, cpu, vlenb
    );

    let (reps, us) = bench(
        || unsafe {
            ac_dot8(a.as_ptr(), b.as_ptr(), N8);
        },
        BUDGET_US,
        64,
    );
    report("dot8", reps * 2 * N8 as u64, reps * N8 as u64, reps, us);

    let (reps, us) = bench(
        || unsafe {
            ac_fma32(y.as_mut_ptr(), x.as_ptr(), NF, 0.000_000_953_674_316_406_25);
        },
        BUDGET_US,
        16,
    );
    report(
        "fma32",
        reps * 3 * NF as u64 * 4,
        reps * NF as u64 * 2,
        reps,
        us,
    );

    let (reps, us) = bench(
        || {
            black_box(scalar_dot8(&a, &b));
        },
        BUDGET_US,
        4,
    );
    report(
        "dot8_scalar",
        reps * 2 * N8 as u64,
        reps * N8 as u64,
        reps,
        us,
    );

    println!("AI_DONE cpu={} vlenb={} ok=1", cpu, vlenb);
    0
}
