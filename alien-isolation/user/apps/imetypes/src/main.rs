#![no_std]
#![no_main]

extern crate alloc;

use alloc::{string::String, vec, vec::Vec};
use core::arch::global_asm;

use Mstd::{
    println, process,
    time::{self, TimeVal},
};

global_asm!(include_str!("imetypes.asm"));

extern "C" {
    fn it4_vlenb() -> usize;
    fn it4_peak(iters: usize);
    fn it4_gemm_row(at: *const i8, wt: *const i8, ct: *mut i32, nt: usize, kt: usize);
    fn f16_peak(iters: usize);
    fn f16_gemm_row(at: *const i8, wt: *const i8, ct: *mut f32, nt: usize, kt: usize);
}

const DIM: usize = 128;
const MT: usize = DIM / 8;
const TILE_BYTES: usize = 128;
const TILE_C: usize = 64;
/// int4: 8x32x8 tile.
const KT4: usize = DIM / 32;
/// bf16: 8x8x8 tile.
const KTF: usize = DIM / 8;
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

fn abs32(x: f32) -> f32 {
    if x < 0.0 {
        -x
    } else {
        x
    }
}

// ---------------------------------------------------------------- int4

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

fn run_i4(at: &[u8], wt: &[u8], ct: &mut [i32]) {
    for mt in 0..MT {
        let at_ptr = at[mt * KT4 * TILE_BYTES..].as_ptr() as *const i8;
        let ct_ptr = ct[mt * MT * TILE_C..].as_mut_ptr();
        unsafe {
            it4_gemm_row(at_ptr, wt.as_ptr() as *const i8, ct_ptr, MT, KT4);
        }
    }
}

// ---------------------------------------------------------------- half

const FMT_FP16: u8 = 0;
const FMT_BF16: u8 = 1;

fn half_from_i8(value: i8, fmt: u8) -> u16 {
    if fmt == FMT_FP16 {
        let sign = if value < 0 { 0x8000u16 } else { 0 };
        let magnitude = value.unsigned_abs() as u32;
        if magnitude == 0 {
            return sign;
        }
        let exp = 31 - magnitude.leading_zeros();
        let mantissa = (magnitude - (1 << exp)) << (10 - exp);
        sign | (((exp + 15) as u16) << 10) | mantissa as u16
    } else {
        ((value as f32).to_bits() >> 16) as u16
    }
}

fn half_to_f32(bits: u16, fmt: u8) -> f32 {
    if fmt == FMT_FP16 {
        let sign = ((bits as u32) & 0x8000) << 16;
        let exp = ((bits >> 10) & 0x1f) as u32;
        let mantissa = (bits & 0x3ff) as u32;
        let raw = if exp == 0 {
            // Only zero occurs in this test; subnormals are not generated.
            sign
        } else {
            sign | ((exp + 112) << 23) | (mantissa << 13)
        };
        f32::from_bits(raw)
    } else {
        f32::from_bits((bits as u32) << 16)
    }
}

fn fill_half(buf: &mut [u16], mut state: u64, fmt: u8) {
    for value in buf.iter_mut() {
        *value = half_from_i8(next_rand(&mut state) as i8, fmt);
    }
}

fn tile_half(src: &[u16]) -> Vec<u16> {
    let mut out = vec![0u16; MT * KTF * (TILE_BYTES / 2)];
    for mt in 0..MT {
        for kt in 0..KTF {
            let base = (mt * KTF + kt) * (TILE_BYTES / 2);
            for m in 0..8 {
                for k in 0..8 {
                    out[base + m * 8 + k] = src[(mt * 8 + m) * DIM + kt * 8 + k];
                }
            }
        }
    }
    out
}

fn reference_half(a: &[u16], w: &[u16], fmt: u8) -> Vec<f32> {
    let mut out = vec![0f32; DIM * DIM];
    for m in 0..DIM {
        for n in 0..DIM {
            let mut sum = 0f32;
            for k in 0..DIM {
                sum += half_to_f32(a[m * DIM + k], fmt) * half_to_f32(w[n * DIM + k], fmt);
            }
            out[m * DIM + n] = sum;
        }
    }
    out
}

fn run_half(at: &[u16], wt: &[u16], ct: &mut [f32]) {
    for mt in 0..MT {
        let at_ptr = at[mt * KTF * (TILE_BYTES / 2)..].as_ptr() as *const i8;
        let ct_ptr = ct[mt * MT * TILE_C..].as_mut_ptr();
        unsafe {
            f16_gemm_row(at_ptr, wt.as_ptr() as *const i8, ct_ptr, MT, KTF);
        }
    }
}

/// One A tile with a single 1.0 at [0][0], one B tile with 1.0 at [0][0].
/// The first accumulator element must be 1.0 and everything else must be 0.
/// This identifies whether the hardware interprets the instruction as FP16
/// or BF16 without relying on MCPM documentation.
fn probe_half(fmt: u8) -> (bool, u32, usize) {
    let one = half_from_i8(1, fmt);
    let mut a = vec![0u16; 64];
    let mut b = vec![0u16; 64];
    a[0] = one;
    b[0] = one;
    let mut c = vec![0f32; 64];
    unsafe {
        f16_gemm_row(
            a.as_ptr() as *const i8,
            b.as_ptr() as *const i8,
            c.as_mut_ptr(),
            1,
            1,
        );
    }
    let mut max = 0f32;
    let mut idx = 0;
    let mut nonzero = 0;
    for (i, value) in c.iter().enumerate() {
        let magnitude = abs32(*value);
        if magnitude > 0.5 {
            nonzero += 1;
        }
        if magnitude > max {
            max = magnitude;
            idx = i;
        }
    }
    let ok = nonzero == 1 && abs32(c[0] - 1.0) < 0.01;
    (ok, c[0].to_bits(), idx)
}

#[no_mangle]
fn main(_argc: usize, _argv: Vec<String>) -> isize {
    let cpu = process::getcpu();
    let vlenb = unsafe { it4_vlenb() };
    println!(
        "IME_CORE cpu={} vlenb={} mask={:#x}",
        cpu,
        vlenb,
        process::get_affinity()
    );
    if vlenb != 128 {
        println!("IME_SKIP cpu={} vlenb={}", cpu, vlenb);
        return 0;
    }
    let ret = process::set_affinity(1usize << cpu);
    if ret != 0 {
        println!("IME_PIN_FAILED cpu={} ret={}", cpu, ret);
        return 1;
    }

    // ---- int4
    let mut a4 = vec![0i8; DIM * DIM];
    let mut w4 = vec![0i8; DIM * DIM];
    fill_i4(&mut a4, 0x1234_5678_9abc_def0);
    fill_i4(&mut w4, 0x0fed_cba9_8765_4321);
    let at4 = tile_i4(&a4);
    let wt4 = tile_i4(&w4);
    let mut ct4 = vec![0i32; MT * MT * TILE_C];
    run_i4(&at4, &wt4, &mut ct4);
    let ref4 = reference_i4(&a4, &w4);
    let mut bad4 = 0u64;
    let mut sum4 = 0i64;
    for mt in 0..MT {
        for nt in 0..MT {
            for m in 0..8 {
                for n in 0..8 {
                    let got = ct4[(mt * MT + nt) * TILE_C + m * 8 + n];
                    let want = ref4[(mt * 8 + m) * DIM + nt * 8 + n];
                    sum4 += got as i64;
                    if got != want {
                        bad4 += 1;
                    }
                }
            }
        }
    }
    if bad4 != 0 {
        println!("IME_FAIL int4 bad={} cpu={}", bad4, cpu);
        return 1;
    }
    println!(
        "IME_INT4 dim={} sum={} bad=0 cpu={} vlenb={}",
        DIM, sum4, cpu, vlenb
    );

    let (reps, us) = bench(|| unsafe { it4_peak(PEAK_ITERS) }, BUDGET_US, 1);
    let macs = reps * PEAK_ITERS as u64 * 2048;
    println!(
        "IME_BENCH int4_peak us={} reps={} macs_s={} tops_x100={}",
        us,
        reps,
        macs_s(macs, us),
        tops_x100(macs, us)
    );

    let (reps, us) = bench(|| run_i4(&at4, &wt4, &mut ct4), BUDGET_US, 32);
    let macs = reps * (DIM * DIM * DIM) as u64;
    let bytes = reps * (MT * MT * KT4 * 2 * TILE_BYTES + MT * MT * TILE_C * 4) as u64;
    println!(
        "IME_BENCH int4_gemm us={} reps={} macs_s={} mib_s={}",
        us,
        reps,
        macs_s(macs, us),
        mib_s(bytes, us)
    );

    // ---- fp16 / bf16
    let fp = probe_half(FMT_FP16);
    let bf = probe_half(FMT_BF16);
    println!(
        "IME_PROBE fp16_ok={} fp16_bits={:#x} fp16_idx={} bf16_ok={} bf16_bits={:#x} bf16_idx={}",
        fp.0 as u8, fp.1, fp.2, bf.0 as u8, bf.1, bf.2
    );
    let fmt = if fp.0 {
        FMT_FP16
    } else if bf.0 {
        FMT_BF16
    } else {
        println!("IME_FAIL half probe cpu={}", cpu);
        return 1;
    };
    let fmt_name = if fmt == FMT_FP16 { "fp16" } else { "bf16" };

    let mut ah = vec![0u16; DIM * DIM];
    let mut wh = vec![0u16; DIM * DIM];
    fill_half(&mut ah, 0x1234_5678_9abc_def0, fmt);
    fill_half(&mut wh, 0x0fed_cba9_8765_4321, fmt);
    let ath = tile_half(&ah);
    let wth = tile_half(&wh);
    let mut cth = vec![0f32; MT * MT * TILE_C];
    run_half(&ath, &wth, &mut cth);
    let refh = reference_half(&ah, &wh, fmt);
    let mut badh = 0u64;
    let mut max_ppm = 0u64;
    for mt in 0..MT {
        for nt in 0..MT {
            for m in 0..8 {
                for n in 0..8 {
                    let got = cth[(mt * MT + nt) * TILE_C + m * 8 + n];
                    let want = refh[(mt * 8 + m) * DIM + nt * 8 + n];
                    let scale = if abs32(want) > 1.0 { abs32(want) } else { 1.0 };
                    let ppm = (abs32(got - want) / scale * 1_000_000.0) as u64;
                    if ppm > max_ppm {
                        max_ppm = ppm;
                    }
                    if ppm > 100 {
                        badh += 1;
                    }
                }
            }
        }
    }
    if badh != 0 {
        println!(
            "IME_FAIL half fmt={} bad={} max_ppm={} cpu={}",
            fmt_name, badh, max_ppm, cpu
        );
        return 1;
    }
    println!(
        "IME_HALF fmt={} dim={} max_ppm={} bad=0 cpu={} vlenb={}",
        fmt_name, DIM, max_ppm, cpu, vlenb
    );

    let (reps, us) = bench(|| unsafe { f16_peak(PEAK_ITERS) }, BUDGET_US, 1);
    let macs = reps * PEAK_ITERS as u64 * 512;
    println!(
        "IME_BENCH half_peak us={} reps={} macs_s={} tops_x100={}",
        us,
        reps,
        macs_s(macs, us),
        tops_x100(macs, us)
    );

    let (reps, us) = bench(|| run_half(&ath, &wth, &mut cth), BUDGET_US, 32);
    let macs = reps * (DIM * DIM * DIM) as u64;
    let bytes = reps * (MT * MT * KTF * 2 * TILE_BYTES + MT * MT * TILE_C * 4) as u64;
    println!(
        "IME_BENCH half_gemm us={} reps={} macs_s={} mib_s={}",
        us,
        reps,
        macs_s(macs, us),
        mib_s(bytes, us)
    );

    println!("IME_DONE cpu={} vlenb={} ok=1", cpu, vlenb);
    0
}
