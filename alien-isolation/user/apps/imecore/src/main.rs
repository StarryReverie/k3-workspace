#![no_std]
#![no_main]

extern crate alloc;

use alloc::{string::String, vec, vec::Vec};
use core::arch::global_asm;

use Mstd::{
    println, process,
    time::{self, TimeVal},
};

global_asm!(include_str!("imecore.asm"));

extern "C" {
    fn ime_vlenb() -> usize;
    fn ime_peak(iters: usize);
    fn ime_peak_ilp4(iters: usize);
    fn ime_gemm_row(at: *const i8, wt: *const i8, ct: *mut i32, nt: usize, kt: usize);
}

/// GEMM side length. 128 x 128 x 128 = 2 Mi MACs per pass.
const DIM: usize = 128;
/// 8x8 output tiles per side.
const MT: usize = DIM / 8;
/// 16-deep reduction tiles.
const KT: usize = DIM / 16;
/// One A or B tile: 8 x 16 int8.
const TILE_BYTES: usize = 128;
/// One C tile: 8 x 8 int32.
const TILE_C: usize = 64;
/// IME instructions per peak call.
const PEAK_ITERS: usize = 1_000_000;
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

fn tile_a(src: &[i8]) -> Vec<i8> {
    let mut out = vec![0i8; MT * KT * TILE_BYTES];
    for mt in 0..MT {
        for kt in 0..KT {
            let base = (mt * KT + kt) * TILE_BYTES;
            for m in 0..8 {
                for k in 0..16 {
                    out[base + m * 16 + k] = src[(mt * 8 + m) * DIM + kt * 16 + k];
                }
            }
        }
    }
    out
}

fn tile_w(src: &[i8]) -> Vec<i8> {
    let mut out = vec![0i8; MT * KT * TILE_BYTES];
    for nt in 0..MT {
        for kt in 0..KT {
            let base = (nt * KT + kt) * TILE_BYTES;
            for n in 0..8 {
                for k in 0..16 {
                    out[base + n * 16 + k] = src[(nt * 8 + n) * DIM + kt * 16 + k];
                }
            }
        }
    }
    out
}

fn reference(a: &[i8], w: &[i8]) -> Vec<i32> {
    let mut out = vec![0i32; DIM * DIM];
    for m in 0..DIM {
        for n in 0..DIM {
            let mut sum = 0i64;
            for k in 0..DIM {
                sum += a[m * DIM + k] as i64 * w[n * DIM + k] as i64;
            }
            out[m * DIM + n] = sum as i32;
        }
    }
    out
}

fn run_gemm(at: &[i8], wt: &[i8], ct: &mut [i32]) {
    for mt in 0..MT {
        let at_ptr = at[mt * KT * TILE_BYTES..].as_ptr();
        let ct_ptr = ct[mt * MT * TILE_C..].as_mut_ptr();
        unsafe {
            ime_gemm_row(at_ptr, wt.as_ptr(), ct_ptr, MT, KT);
        }
    }
}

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

fn macs_s(macs: u64, us: u64) -> u64 {
    if us == 0 {
        return 0;
    }
    ((macs as u128 * 1_000_000) / us as u128) as u64
}

/// TOPS scaled by 100: one MAC is two operations.
fn tops_x100(macs: u64, us: u64) -> u64 {
    if us == 0 {
        return 0;
    }
    ((macs as u128 * 200) / (us as u128 * 1_000_000)) as u64
}

fn mib_s(bytes: u64, us: u64) -> u64 {
    if us == 0 {
        return 0;
    }
    ((bytes as u128 * 1_000_000) / us as u128 / (1024 * 1024)) as u64
}

#[no_mangle]
fn main(_argc: usize, _argv: Vec<String>) -> isize {
    let cpu = process::getcpu();
    let vlenb = unsafe { ime_vlenb() };
    println!(
        "IME_CORE cpu={} vlenb={} mask={:#x}",
        cpu,
        vlenb,
        process::get_affinity()
    );

    // The IME tile geometry is part of the A100 profile. X100 has a different
    // VLEN and a different tile, so never feed it the same instruction.
    if vlenb != 128 {
        println!("IME_SKIP cpu={} vlenb={}", cpu, vlenb);
        return 0;
    }

    let ret = process::set_affinity(1usize << cpu);
    if ret != 0 {
        println!("IME_PIN_FAILED cpu={} ret={}", cpu, ret);
        return 1;
    }

    let mut a = vec![0i8; DIM * DIM];
    let mut w = vec![0i8; DIM * DIM];
    fill_i8(&mut a, 0x1234_5678_9abc_def0);
    // w is W^T: w[n * DIM + k] is the weight from input k to output n.
    fill_i8(&mut w, 0x0fed_cba9_8765_4321);

    let at = tile_a(&a);
    let wt = tile_w(&w);
    let mut ct = vec![0i32; MT * MT * TILE_C];
    run_gemm(&at, &wt, &mut ct);

    let reference = reference(&a, &w);
    let mut bad = 0u64;
    let mut first: Option<(usize, usize, i32, i32)> = None;
    for mt in 0..MT {
        for nt in 0..MT {
            for m in 0..8 {
                for n in 0..8 {
                    let got = ct[(mt * MT + nt) * TILE_C + m * 8 + n];
                    let want = reference[(mt * 8 + m) * DIM + nt * 8 + n];
                    if got != want {
                        bad += 1;
                        if first.is_none() {
                            first = Some((mt * 8 + m, nt * 8 + n, got, want));
                        }
                    }
                }
            }
        }
    }

    let mut sum = 0i64;
    let mut want_sum = 0i64;
    for value in ct.iter() {
        sum += *value as i64;
    }
    for value in reference.iter() {
        want_sum += *value as i64;
    }

    if bad != 0 {
        let (m, n, got, want) = first.unwrap();
        println!(
            "IME_FAIL bad={} first={}x{} got={} want={} cpu={}",
            bad, m, n, got, want, cpu
        );
        return 1;
    }
    println!(
        "IME_GEMM dim={} sum={} scalar={} bad=0 cpu={} vlenb={}",
        DIM, sum, want_sum, cpu, vlenb
    );

    let (reps, us) = bench(|| unsafe { ime_peak(PEAK_ITERS) }, BUDGET_US, 1);
    let macs = reps * PEAK_ITERS as u64 * 1024;
    println!(
        "IME_BENCH peak_dep us={} reps={} macs_s={} tops_x100={}",
        us,
        reps,
        macs_s(macs, us),
        tops_x100(macs, us)
    );

    let (reps, us) = bench(|| unsafe { ime_peak_ilp4(PEAK_ITERS) }, BUDGET_US, 1);
    let macs = reps * PEAK_ITERS as u64 * 4 * 1024;
    println!(
        "IME_BENCH peak_ilp4 us={} reps={} macs_s={} tops_x100={}",
        us,
        reps,
        macs_s(macs, us),
        tops_x100(macs, us)
    );

    let (reps, us) = bench(|| run_gemm(&at, &wt, &mut ct), BUDGET_US, 32);
    let macs = reps * (DIM * DIM * DIM) as u64;
    let bytes = reps * (MT * MT * KT * 2 * TILE_BYTES + MT * MT * TILE_C * 4) as u64;
    println!(
        "IME_BENCH gemm us={} reps={} macs_s={} mib_s={}",
        us,
        reps,
        macs_s(macs, us),
        mib_s(bytes, us)
    );

    println!("IME_DONE cpu={} vlenb={} ok=1", cpu, vlenb);
    0
}
