#![no_std]
#![no_main]

extern crate alloc;

use alloc::{string::String, vec, vec::Vec};
use core::arch::global_asm;

use Mstd::{
    println, process,
    time::{self, TimeVal},
};

global_asm!(include_str!("imepar.asm"));

extern "C" {
    fn ip_vlenb() -> usize;
    fn ip_gemm_row(at: *const i8, wt: *const i8, ct: *mut i32, nt: usize, kt: usize);
}

const DIM: usize = 128;
const MT: usize = DIM / 8;
const KT4: usize = DIM / 32;
const TILE_BYTES: usize = 128;
const TILE_C: usize = 64;
/// GEMM passes per task. 16384 * 2 Mi MACs is about 750 ms per hart, which
/// keeps fork and startup overhead below a few percent.
const REPS: usize = 16_384;
/// A100 harts in the 16-hart K3 build.
const HART_BASE: usize = 8;
const HART_COUNT: usize = 8;
const A100_MASK: usize = 0xff00;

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

fn fill_i4(buf: &mut [i8], mut state: u64) {
    for value in buf.iter_mut() {
        let nibble = (next_rand(&mut state) & 0xf) as i16;
        *value = if nibble >= 8 {
            (nibble - 16) as i8
        } else {
            nibble as i8
        };
    }
}

fn tile_i4(src: &[i8]) -> Vec<u8> {
    let mut out = vec![0u8; MT * KT4 * TILE_BYTES];
    for mt in 0..MT {
        for kt in 0..KT4 {
            let base = (mt * KT4 + kt) * TILE_BYTES;
            for m in 0..8 {
                for k in 0..16 {
                    let lo = src[(mt * 8 + m) * DIM + kt * 32 + 2 * k] as u8 & 0xf;
                    let hi = src[(mt * 8 + m) * DIM + kt * 32 + 2 * k + 1] as u8 & 0xf;
                    out[base + m * 16 + k] = lo | (hi << 4);
                }
            }
        }
    }
    out
}

fn reference_i4(a: &[i8], w: &[i8]) -> Vec<i32> {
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

fn run_gemm(at: &[u8], wt: &[u8], ct: &mut [i32]) {
    for mt in 0..MT {
        let at_ptr = at[mt * KT4 * TILE_BYTES..].as_ptr() as *const i8;
        let ct_ptr = ct[mt * MT * TILE_C..].as_mut_ptr();
        unsafe {
            ip_gemm_row(at_ptr, wt.as_ptr() as *const i8, ct_ptr, MT, KT4);
        }
    }
}

fn run_reps(at: &[u8], wt: &[u8], ct: &mut [i32], reps: usize) {
    for _ in 0..reps {
        run_gemm(at, wt, ct);
    }
}

fn check(at: &[u8], wt: &[u8], ct: &mut [i32], reference: &[i32]) -> u64 {
    run_gemm(at, wt, ct);
    let mut bad = 0u64;
    for mt in 0..MT {
        for nt in 0..MT {
            for m in 0..8 {
                for n in 0..8 {
                    let got = ct[(mt * MT + nt) * TILE_C + m * 8 + n];
                    let want = reference[(mt * 8 + m) * DIM + nt * 8 + n];
                    if got != want {
                        bad += 1;
                    }
                }
            }
        }
    }
    bad
}

fn macs_s(macs: u64, us: u64) -> u64 {
    if us == 0 {
        return 0;
    }
    ((macs as u128 * 1_000_000) / us as u128) as u64
}

#[no_mangle]
fn main(_argc: usize, _argv: Vec<String>) -> isize {
    let cpu = process::getcpu();
    let vlenb = unsafe { ip_vlenb() };
    println!(
        "PAR_CORE cpu={} vlenb={} mask={:#x}",
        cpu,
        vlenb,
        process::get_affinity()
    );
    if vlenb != 128 {
        println!("PAR_SKIP cpu={} vlenb={}", cpu, vlenb);
        return 0;
    }

    let mut a = vec![0i8; DIM * DIM];
    let mut w = vec![0i8; DIM * DIM];
    fill_i4(&mut a, 0x1234_5678_9abc_def0);
    fill_i4(&mut w, 0x0fed_cba9_8765_4321);
    let at = tile_i4(&a);
    let wt = tile_i4(&w);
    let mut ct = vec![0i32; MT * MT * TILE_C];
    let reference = reference_i4(&a, &w);

    // Single-hart baseline on the first A100 hart.
    let ret = process::set_affinity(1usize << HART_BASE);
    if ret != 0 {
        println!("PAR_PIN_FAILED cpu={} ret={}", cpu, ret);
        return 1;
    }
    let bad = check(&at, &wt, &mut ct, &reference);
    if bad != 0 {
        println!("PAR_FAIL single bad={} cpu={}", bad, process::getcpu());
        return 1;
    }

    let start = now_us();
    run_reps(&at, &wt, &mut ct, REPS);
    let single_us = now_us() - start;
    let single_macs = REPS as u64 * (DIM * DIM * DIM) as u64;
    println!(
        "PAR_SINGLE reps={} us={} macs_s={}",
        REPS,
        single_us,
        macs_s(single_macs, single_us)
    );

    // Widen before forking so children inherit the full A100 mask and can pick
    // their own hart. Then the parent narrows back to hart 8.
    if process::set_affinity(A100_MASK) != 0 {
        println!("PAR_PIN_FAILED widen cpu={}", cpu);
        return 1;
    }

    let mut pids = [0isize; HART_COUNT - 1];
    let par_start = now_us();
    for i in 1..HART_COUNT {
        let pid = process::fork();
        if pid == 0 {
            let hart = HART_BASE + i;
            if process::set_affinity(1usize << hart) != 0 {
                println!("PAR_CHILD_FAIL hart={} reason=pin", hart);
                process::exit(1);
            }
            let bad = check(&at, &wt, &mut ct, &reference);
            if bad != 0 {
                println!("PAR_CHILD_FAIL cpu={} bad={}", process::getcpu(), bad);
                process::exit(1);
            }
            // Stay quiet on success: concurrent console writes from eight
            // tasks mangle each other. The parent reports exit codes.
            run_reps(&at, &wt, &mut ct, REPS);
            process::exit(0);
        }
        if pid < 0 {
            println!("PAR_FORK_FAIL i={} ret={}", i, pid);
            return 1;
        }
        pids[i - 1] = pid;
    }

    if process::set_affinity(1usize << HART_BASE) != 0 {
        println!("PAR_PIN_FAILED parent cpu={}", cpu);
        return 1;
    }
    run_reps(&at, &wt, &mut ct, REPS);

    let mut ok = true;
    let mut bad_children = 0u64;
    for pid in pids.iter() {
        let mut code = 1;
        process::waitpid(*pid as usize, &mut code);
        println!("PAR_CHILD pid={} code={}", pid, code);
        if code != 0 {
            ok = false;
            bad_children += 1;
        }
    }
    let par_us = now_us() - par_start;
    let par_macs = HART_COUNT as u64 * REPS as u64 * (DIM * DIM * DIM) as u64;
    let par_macs_s = macs_s(par_macs, par_us);
    let scaling = if single_macs > 0 && single_us > 0 {
        (par_macs_s as u128 * 100) / macs_s(single_macs, single_us) as u128
    } else {
        0
    };
    println!(
        "PAR_DONE harts={} reps={} us={} macs_s={} scaling_x100={} bad={} ok={}",
        HART_COUNT,
        REPS,
        par_us,
        par_macs_s,
        scaling,
        bad_children,
        if ok { 1 } else { 0 }
    );

    if ok {
        0
    } else {
        1
    }
}
