.attribute arch, "rv64gcv"

    .section .text.imecore
    .globl ime_vlenb
    .globl ime_peak
    .globl ime_peak_ilp4
    .globl ime_gemm_row
    .align 3

# SpacemiT IME int8 matrix multiply: C += A * B^T.
#
# Encoding from the SpacemiT IME specification, chapter 8:
#   opcode 0x2b, funct3 011 (signed x signed), funct7 0x71 (DT=11 int8)
#   vd must be even and must not overlap vs1/vs2.
# The mnemonic is smt.vmadot v2, v0, v1, i8; binutils 2.46 does not know it,
# so it is emitted as a raw .insn. A100 tiles are 8x16x8: vs1/vs2 hold 128
# bytes each, vd/vd+1 hold an 8x8 int32 accumulator.

ime_vlenb:
    csrr a0, vlenb
    ret

# void ime_peak(usize iters)
#
# Issue the IME instruction back to back with operands resident in vector
# registers. v0/v1 are all ones, so each instruction adds K=16 per lane.
ime_peak:
    vsetvli t0, zero, e32, m2, ta, ma
    vmv.v.i v2, 0
    vsetvli t0, zero, e8, m1, ta, ma
    vmv.v.i v0, 1
    vmv.v.i v1, 1
1:
    .insn r 0x2b, 0x3, 0x71, x2, x0, x1
    addi a0, a0, -1
    bnez a0, 1b
    ret

# void ime_peak_ilp4(usize iters)
#
# Four independent accumulator pairs hide the vd dependency latency. This is
# the closest microbenchmark to the IME issue throughput; the single-chain
# variant above only measures restart latency.
ime_peak_ilp4:
    vsetvli t0, zero, e32, m2, ta, ma
    vmv.v.i v2, 0
    vmv.v.i v4, 0
    vmv.v.i v6, 0
    vmv.v.i v8, 0
    vsetvli t0, zero, e8, m1, ta, ma
    vmv.v.i v0, 1
    vmv.v.i v1, 1
1:
    .insn r 0x2b, 0x3, 0x71, x2, x0, x1
    .insn r 0x2b, 0x3, 0x71, x4, x0, x1
    .insn r 0x2b, 0x3, 0x71, x6, x0, x1
    .insn r 0x2b, 0x3, 0x71, x8, x0, x1
    addi a0, a0, -1
    bnez a0, 1b
    ret

# void ime_gemm_row(const i8 *at, const i8 *wt, i32 *ct, usize nt, usize kt)
#
# at points at kt 128-byte A tiles for one 8-row output band.
# wt points at nt * kt 128-byte transposed-weight tiles.
# ct receives nt 64-element int32 accumulators.
#
# Each A tile is 8x16 row-major. Each weight tile is 8x16 row-major for eight
# output columns, which is the B^T layout the instruction expects.
ime_gemm_row:
    mv t2, a3
    mv t3, a4
2:
    vsetvli t0, zero, e32, m2, ta, ma
    vmv.v.i v2, 0
    vsetvli t0, zero, e8, m1, ta, ma
    mv t4, a0
    mv t5, a1
    mv t6, t3
1:
    vle8.v v0, (t4)
    vle8.v v1, (t5)
    .insn r 0x2b, 0x3, 0x71, x2, x0, x1
    addi t4, t4, 128
    addi t5, t5, 128
    addi t6, t6, -1
    bnez t6, 1b
    vsetvli t0, zero, e32, m2, ta, ma
    vse32.v v2, (a2)
    addi a2, a2, 256
    slli t0, t3, 7
    add a1, a1, t0
    addi t2, t2, -1
    bnez t2, 2b
    ret
