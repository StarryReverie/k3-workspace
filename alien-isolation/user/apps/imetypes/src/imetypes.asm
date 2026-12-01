.attribute arch, "rv64gcv"

    .section .text.imetypes
    .globl it4_vlenb
    .globl it4_peak
    .globl it4_gemm_row
    .globl f16_peak
    .globl f16_gemm_row
    .align 3

# SpacemiT IME dense matrix multiply encodings (spec chapter 8):
#   int8: funct3 011, funct7 0x71 (DT=11)
#   int4: funct3 011, funct7 0x61 (DT=10)
#   fp16: funct3 100, funct7 0x4f
# All use opcode 0x2b (CUSTOM_1), LMUL=1, and an even vd that does not
# overlap vs1/vs2. binutils 2.46 has no mnemonics, so these are raw .insn.

it4_vlenb:
    csrr a0, vlenb
    ret

# void it4_peak(usize iters)
#
# Four independent int4 accumulators. Each instruction does 8x8x32 = 2048
# MACs; v0/v1 are all ones so each lane gains 16 per instruction.
it4_peak:
    vsetvli t0, zero, e32, m2, ta, ma
    vmv.v.i v2, 0
    vmv.v.i v4, 0
    vmv.v.i v6, 0
    vmv.v.i v8, 0
    vsetvli t0, zero, e8, m1, ta, ma
    vmv.v.i v0, 1
    vmv.v.i v1, 1
1:
    .insn r 0x2b, 0x3, 0x61, x2, x0, x1
    .insn r 0x2b, 0x3, 0x61, x4, x0, x1
    .insn r 0x2b, 0x3, 0x61, x6, x0, x1
    .insn r 0x2b, 0x3, 0x61, x8, x0, x1
    addi a0, a0, -1
    bnez a0, 1b
    ret

# void f16_peak(usize iters)
#
# Four independent FP16->FP32 accumulators. FP16 1.0 is 0x3c00; each lane
# gains 8 per instruction.
f16_peak:
    vsetvli t0, zero, e32, m2, ta, ma
    vmv.v.i v2, 0
    vmv.v.i v4, 0
    vmv.v.i v6, 0
    vmv.v.i v8, 0
    vsetvli t0, zero, e16, m1, ta, ma
    li t1, 0x3c00
    vmv.v.x v0, t1
    vmv.v.x v1, t1
1:
    .insn r 0x2b, 0x4, 0x4f, x2, x0, x1
    .insn r 0x2b, 0x4, 0x4f, x4, x0, x1
    .insn r 0x2b, 0x4, 0x4f, x6, x0, x1
    .insn r 0x2b, 0x4, 0x4f, x8, x0, x1
    addi a0, a0, -1
    bnez a0, 1b
    ret

# Emit a row kernel:
#   void name(const i8 *at, const i8 *wt, i32 *ct, usize nt, usize kt)
#
# at holds kt 128-byte A tiles for one 8-row band. wt holds nt * kt 128-byte
# transposed-weight tiles. ct receives nt 64-element int32 accumulators.
# `sew` is the vtype element width used at issue time (e8 for int types,
# e16 for 16-bit float), and `load` is the matching vector load width.
.macro IME_ROW name, f3, f7, sew, load
    .globl \name
\name:
    mv t2, a3
    mv t3, a4
2:
    vsetvli t0, zero, e32, m2, ta, ma
    vmv.v.i v2, 0
    vsetvli t0, zero, \sew, m1, ta, ma
    mv t4, a0
    mv t5, a1
    mv t6, t3
1:
    \load v0, (t4)
    \load v1, (t5)
    .insn r 0x2b, \f3, \f7, x2, x0, x1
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
.endm

    IME_ROW it4_gemm_row, 0x3, 0x61, e8, vle8.v
    IME_ROW f16_gemm_row, 0x4, 0x4f, e16, vle16.v
