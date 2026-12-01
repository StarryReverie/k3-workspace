#![no_std]
#![no_main]

extern crate alloc;

use alloc::{string::String, vec, vec::Vec};
use core::arch::global_asm;

use Mstd::{
    fs, ipc, println, process,
    time::{self, TimeVal},
};

global_asm!(include_str!("imepar.asm"));

extern "C" {
    fn ip_vlenb() -> usize;
    fn ip_gemm_row(at: *const i8, wt: *const i8, ct: *mut i32, nt: usize, kt: usize);
    fn ip_gemm_row4(at: *const i8, wt4: *const i8, ct: *mut i32, nt: usize, kt: usize);
    fn ip_gemm_row8(at: *const i8, wt8: *const i8, ct: *mut i32, nt: usize, kt: usize);
}

const DIM: usize = 128;
const MT: usize = DIM / 8;
const KT4: usize = DIM / 32;
const TILE_BYTES: usize = 128;
const TILE_C: usize = 64;
/// MACs in one full 128^3 GEMM.
const GEMM_MACS: u64 = (DIM * DIM * DIM) as u64;
/// Single-accumulator baseline passes. 4096 is about 190 ms per hart.
const OLD_REPS: usize = 4_096;
/// Four-accumulator passes. Sized so each sweep point stays a few hundred ms.
const REPS: usize = 8_192;
/// A100 harts in the 16-hart K3 build.
const HART_BASE: usize = 8;
const HART_COUNT: usize = 8;
const A100_MASK: usize = 0xff00;
/// Cluster0 is harts 8-11 and cluster1 is harts 12-15. The "4spread" point
/// puts two harts on each cluster to tell a per-cluster shared IME limit
/// apart from a global one.
const POINTS: [(&str, &[usize]); 5] = [
    ("1", &[8]),
    ("2", &[8, 9]),
    ("4same", &[8, 9, 10, 11]),
    ("4spread", &[8, 9, 12, 13]),
    ("8", &[8, 9, 10, 11, 12, 13, 14, 15]),
];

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

/// Pack one 8x32 int4 tile for output row `nt`, k tile `kt`.
fn pack_tile_i4(src: &[i8], dst: &mut [u8], nt: usize, kt: usize) {
    for m in 0..8 {
        for k in 0..16 {
            let lo = src[(nt * 8 + m) * DIM + kt * 32 + 2 * k] as u8 & 0xf;
            let hi = src[(nt * 8 + m) * DIM + kt * 32 + 2 * k + 1] as u8 & 0xf;
            dst[m * 16 + k] = lo | (hi << 4);
        }
    }
}

/// Weight layout for the single-tile kernel: [nt][kt].
fn tile_i4(src: &[i8]) -> Vec<u8> {
    let mut out = vec![0u8; MT * KT4 * TILE_BYTES];
    for nt in 0..MT {
        for kt in 0..KT4 {
            let base = (nt * KT4 + kt) * TILE_BYTES;
            pack_tile_i4(src, &mut out[base..base + TILE_BYTES], nt, kt);
        }
    }
    out
}

/// Weight layout for the four-tile kernel: [group][kt][tile-in-group].
fn tile_i4_w4(src: &[i8]) -> Vec<u8> {
    let mut out = vec![0u8; MT * KT4 * TILE_BYTES];
    for group in 0..MT / 4 {
        for kt in 0..KT4 {
            for j in 0..4 {
                let base = ((group * KT4 + kt) * 4 + j) * TILE_BYTES;
                pack_tile_i4(src, &mut out[base..base + TILE_BYTES], group * 4 + j, kt);
            }
        }
    }
    out
}

/// Weight layout for the eight-tile kernel: [group][kt][tile-in-group].
fn tile_i4_w8(src: &[i8]) -> Vec<u8> {
    let mut out = vec![0u8; MT * KT4 * TILE_BYTES];
    for group in 0..MT / 8 {
        for kt in 0..KT4 {
            for j in 0..8 {
                let base = ((group * KT4 + kt) * 8 + j) * TILE_BYTES;
                pack_tile_i4(src, &mut out[base..base + TILE_BYTES], group * 8 + j, kt);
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

fn run_gemm4(at: &[u8], wt4: &[u8], ct: &mut [i32]) {
    for mt in 0..MT {
        let at_ptr = at[mt * KT4 * TILE_BYTES..].as_ptr() as *const i8;
        let ct_ptr = ct[mt * MT * TILE_C..].as_mut_ptr();
        unsafe {
            ip_gemm_row4(at_ptr, wt4.as_ptr() as *const i8, ct_ptr, MT, KT4);
        }
    }
}

fn run_gemm8(at: &[u8], wt8: &[u8], ct: &mut [i32]) {
    for mt in 0..MT {
        let at_ptr = at[mt * KT4 * TILE_BYTES..].as_ptr() as *const i8;
        let ct_ptr = ct[mt * MT * TILE_C..].as_mut_ptr();
        unsafe {
            ip_gemm_row8(at_ptr, wt8.as_ptr() as *const i8, ct_ptr, MT, KT4);
        }
    }
}

fn run_reps(at: &[u8], wt: &[u8], ct: &mut [i32], reps: usize) {
    for _ in 0..reps {
        run_gemm(at, wt, ct);
    }
}

fn run_reps4(at: &[u8], wt4: &[u8], ct: &mut [i32], reps: usize) {
    for _ in 0..reps {
        run_gemm4(at, wt4, ct);
    }
}

fn run_reps8(at: &[u8], wt8: &[u8], ct: &mut [i32], reps: usize) {
    for _ in 0..reps {
        run_gemm8(at, wt8, ct);
    }
}

fn check_gemm(at: &[u8], wt: &[u8], ct: &mut [i32], reference: &[i32]) -> u64 {
    run_gemm(at, wt, ct);
    count_bad(ct, reference)
}

fn check_gemm4(at: &[u8], wt4: &[u8], ct: &mut [i32], reference: &[i32]) -> u64 {
    run_gemm4(at, wt4, ct);
    count_bad(ct, reference)
}

fn check_gemm8(at: &[u8], wt8: &[u8], ct: &mut [i32], reference: &[i32]) -> u64 {
    run_gemm8(at, wt8, ct);
    count_bad(ct, reference)
}

fn count_bad(ct: &[i32], reference: &[i32]) -> u64 {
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

fn sweep_point(
    harts: &[usize],
    at: &[u8],
    wt4: &[u8],
    wt8: &[u8],
    ct: &mut [i32],
    reference: &[i32],
    use8: bool,
) -> Option<(u64, u64, u64)> {
    let wt = if use8 { wt8 } else { wt4 };
    let reps: fn(&[u8], &[u8], &mut [i32], usize) = if use8 { run_reps8 } else { run_reps4 };
    let check: fn(&[u8], &[u8], &mut [i32], &[i32]) -> u64 =
        if use8 { check_gemm8 } else { check_gemm4 };

    if harts.len() == 1 {
        if check(at, wt, ct, reference) != 0 {
            return None;
        }
        let start = now_us();
        reps(at, wt, ct, REPS);
        let us = now_us() - start;
        return Some((us, macs_s(REPS as u64 * GEMM_MACS, us), 0));
    }

    let mut ready = [0u32; 2];
    let mut gate = [0u32; 2];
    if ipc::pipe(&mut ready) != 0 || ipc::pipe(&mut gate) != 0 {
        println!("PAR_PIPE_FAIL harts={}", harts.len());
        return None;
    }

    let mut pids = [0isize; HART_COUNT];
    for i in 1..harts.len() {
        let pid = process::fork();
        if pid == 0 {
            let hart = harts[i];
            let mut status = 1u8;
            if process::set_affinity(1usize << hart) == 0 && check(at, wt, ct, reference) == 0 {
                status = 0;
            }
            let _ = fs::write(ready[1] as usize, &[status]);
            // Block until the parent opens the gate, so every hart starts
            // inside the timing window.
            let mut byte = [0u8; 1];
            let _ = fs::read(gate[0] as usize, &mut byte);
            if status != 0 {
                process::exit(1);
            }
            reps(at, wt, ct, REPS);
            process::exit(0);
        }
        if pid < 0 {
            println!("PAR_FORK_FAIL harts={} i={} ret={}", harts.len(), i, pid);
            let _ = fs::write(gate[1] as usize, &vec![1u8; i - 1]);
            return None;
        }
        pids[i - 1] = pid;
    }

    if process::set_affinity(1usize << harts[0]) != 0 {
        println!("PAR_PIN_FAILED harts={} hart={}", harts.len(), harts[0]);
        return None;
    }

    let mut ready_count = 0usize;
    let mut failed = 0u64;
    while ready_count < harts.len() - 1 {
        let mut byte = [0u8; 1];
        let got = fs::read(ready[0] as usize, &mut byte);
        if got <= 0 {
            break;
        }
        if byte[0] != 0 {
            failed += 1;
        }
        ready_count += 1;
    }

    let start = now_us();
    let _ = fs::write(gate[1] as usize, &vec![1u8; harts.len() - 1]);
    reps(at, wt, ct, REPS);
    let mut bad_children = failed;
    for pid in pids[..harts.len() - 1].iter() {
        let mut code = 1;
        process::waitpid(*pid as usize, &mut code);
        if code != 0 {
            bad_children += 1;
        }
    }
    let us = now_us() - start;

    let _ = fs::close(ready[0] as usize);
    let _ = fs::close(ready[1] as usize);
    let _ = fs::close(gate[0] as usize);
    let _ = fs::close(gate[1] as usize);

    let macs = harts.len() as u64 * REPS as u64 * GEMM_MACS;
    let throughput = macs_s(macs, us);
    Some((us, throughput, bad_children))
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
    let wt4 = tile_i4_w4(&w);
    let wt8 = tile_i4_w8(&w);
    let mut ct = vec![0i32; MT * MT * TILE_C];
    let reference = reference_i4(&a, &w);

    let ret = process::set_affinity(1usize << HART_BASE);
    if ret != 0 {
        println!("PAR_PIN_FAILED cpu={} ret={}", cpu, ret);
        return 1;
    }
    if check_gemm(&at, &wt, &mut ct, &reference) != 0 {
        println!("PAR_FAIL old bad cpu={}", process::getcpu());
        return 1;
    }
    if check_gemm4(&at, &wt4, &mut ct, &reference) != 0 {
        println!("PAR_FAIL w4 bad cpu={}", process::getcpu());
        return 1;
    }
    if check_gemm8(&at, &wt8, &mut ct, &reference) != 0 {
        println!("PAR_FAIL w8 bad cpu={}", process::getcpu());
        return 1;
    }

    let start = now_us();
    run_reps(&at, &wt, &mut ct, OLD_REPS);
    let old_us = now_us() - start;
    let old_macs_s = macs_s(OLD_REPS as u64 * GEMM_MACS, old_us);

    let start = now_us();
    run_reps4(&at, &wt4, &mut ct, REPS);
    let new_us = now_us() - start;
    let new_macs_s = macs_s(REPS as u64 * GEMM_MACS, new_us);
    let ratio = if old_macs_s == 0 {
        0
    } else {
        (new_macs_s as u128 * 100 / old_macs_s as u128) as u64
    };

    let start = now_us();
    run_reps8(&at, &wt8, &mut ct, REPS);
    let w8_us = now_us() - start;
    let w8_macs_s = macs_s(REPS as u64 * GEMM_MACS, w8_us);
    let w8_ratio = if old_macs_s == 0 {
        0
    } else {
        (w8_macs_s as u128 * 100 / old_macs_s as u128) as u64
    };
    println!(
        "PAR_IMPL old_reps={} old_us={} old_macs_s={} w4_reps={} w4_us={} w4_macs_s={} w4_ratio_x100={} w8_reps={} w8_us={} w8_macs_s={} w8_ratio_x100={}",
        OLD_REPS, old_us, old_macs_s, REPS, new_us, new_macs_s, ratio, REPS, w8_us, w8_macs_s,
        w8_ratio
    );

    // Widen before forking so children inherit the full A100 mask and can pick
    // their own hart. Then the parent narrows back to hart 8.
    if process::set_affinity(A100_MASK) != 0 {
        println!("PAR_PIN_FAILED widen cpu={}", cpu);
        return 1;
    }

    let mut ok = true;
    let mut bad_total = 0u64;
    let mut last_us = 0u64;
    let mut last_macs_s = 0u64;
    let use8 = w8_macs_s > new_macs_s;
    let baseline = if use8 { w8_macs_s } else { new_macs_s };
    println!(
        "PAR_KERNEL sweep={} baseline_macs_s={}",
        if use8 { 8 } else { 4 },
        baseline
    );
    for (name, harts) in POINTS {
        let Some((us, throughput, bad)) =
            sweep_point(harts, &at, &wt4, &wt8, &mut ct, &reference, use8)
        else {
            println!("PAR_FAIL name={} cpu={}", name, process::getcpu());
            ok = false;
            break;
        };
        bad_total += bad;
        let scale = if baseline == 0 {
            0
        } else {
            (throughput as u128 * 100 / baseline as u128) as u64
        };
        println!(
            "PAR_SCALE name={} harts={} reps={} us={} macs_s={} scale_x100={} bad={}",
            name,
            harts.len(),
            REPS,
            us,
            throughput,
            scale,
            bad
        );
        if bad != 0 {
            ok = false;
        }
        last_us = us;
        last_macs_s = throughput;
    }

    println!(
        "PAR_DONE harts={} reps={} us={} macs_s={} bad={} ok={}",
        HART_COUNT,
        REPS,
        last_us,
        last_macs_s,
        bad_total,
        if ok { 1 } else { 0 }
    );

    if ok {
        0
    } else {
        1
    }
}
