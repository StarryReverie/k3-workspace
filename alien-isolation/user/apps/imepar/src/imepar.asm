.attribute arch, "rv64gcv"

    .section .text.imepar
    .globl ip_vlenb
    .globl ip_gemm_row
    .align 3

# SpacemiT IME int4 dense matrix multiply:
#   smt.vmadot vd, vs1, vs2, i4
# Encoded as .insn r 0x2b, 0x3, 0x61 (CUSTOM_1, signed x signed, DT=10).
# A100 int4 tile: 8 x 32 x 8, 2048 MACs per instruction.

ip_vlenb:
    csrr a0, vlenb
    ret

# void ip_gemm_row(const i8 *at, const i8 *wt, i32 *ct, usize nt, usize kt)
#
# One 8-row output band. at holds kt 128-byte A tiles. wt holds nt * kt
# 128-byte transposed-weight tiles. ct receives nt 64-element i32 blocks.
ip_gemm_row:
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
    .insn r 0x2b, 0x3, 0x61, x2, x0, x1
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
