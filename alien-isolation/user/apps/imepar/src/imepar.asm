.attribute arch, "rv64gcv"

    .section .text.imepar
    .globl ip_vlenb
    .globl ip_gemm_row
    .globl ip_gemm_row4
    .globl ip_gemm_row8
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
# One 8-row output band, one output tile at a time. at holds kt 128-byte A
# tiles. wt holds nt * kt 128-byte transposed-weight tiles. ct receives nt
# 64-element i32 blocks. Kept as the single-accumulator baseline.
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

# void ip_gemm_row4(const i8 *at, const i8 *wt4, i32 *ct, usize nt, usize kt)
#
# Four output tiles per pass. `wt4` is packed as
#   [group][k][tile-in-group][128 bytes]
# so the four B tiles for one k are 512 contiguous bytes. `nt` must be a
# multiple of four.
#
# Registers:
#   v0            A tile, reused by all four products
#   v1 v10 v11 v12 B tiles
#   v2/v3 v4/v5 v6/v7 v8/v9   four independent i32 accumulators
#
# Four independent accumulators hide the IME latency that serializes
# ip_gemm_row, and q0/q1/q2/q3 alias none of the operands.
ip_gemm_row4:
    srli t2, a3, 2
    mv t3, a4
2:
    vsetvli t0, zero, e32, m2, ta, ma
    vmv.v.i v2, 0
    vmv.v.i v4, 0
    vmv.v.i v6, 0
    vmv.v.i v8, 0
    vsetvli t0, zero, e8, m1, ta, ma
    mv t4, a0
    mv t5, a1
    addi a5, t5, 128
    addi a6, t5, 256
    addi a7, t5, 384
    mv t6, t3
1:
    vle8.v v0, (t4)
    vle8.v v1, (t5)
    vle8.v v10, (a5)
    vle8.v v11, (a6)
    vle8.v v12, (a7)
    .insn r 0x2b, 0x3, 0x61, x2, x0, x1
    .insn r 0x2b, 0x3, 0x61, x4, x0, x10
    .insn r 0x2b, 0x3, 0x61, x6, x0, x11
    .insn r 0x2b, 0x3, 0x61, x8, x0, x12
    addi t4, t4, 128
    addi t5, t5, 512
    addi a5, a5, 512
    addi a6, a6, 512
    addi a7, a7, 512
    addi t6, t6, -1
    bnez t6, 1b
    vsetvli t0, zero, e32, m2, ta, ma
    vse32.v v2, (a2)
    addi a3, a2, 256
    vse32.v v4, (a3)
    addi a3, a2, 512
    vse32.v v6, (a3)
    addi a3, a2, 768
    vse32.v v8, (a3)
    addi a2, a2, 1024
    # Next output group: kt * 4 * 128 bytes of weights.
    slli t0, t3, 9
    add a1, a1, t0
    addi t2, t2, -1
    bnez t2, 2b
    ret

# void ip_gemm_row8(const i8 *at, const i8 *wt8, i32 *ct, usize nt, usize kt)
#
# Eight output tiles per pass. `wt8` is packed as [group][k][tile-in-group]
# with eight tiles per group. Accumulators are v2 v4 v6 v8 v18 v20 v22 v24;
# B tiles are v1 v10 v11 v12 v13 v14 v15 v16. Because each k advances every
# B pointer by 8 * 128 bytes, a1 ends on the next group base and no separate
# group-stride add is needed.
ip_gemm_row8:
    srli t2, a3, 3
    mv t3, a4
2:
    vsetvli t0, zero, e32, m2, ta, ma
    vmv.v.i v2, 0
    vmv.v.i v4, 0
    vmv.v.i v6, 0
    vmv.v.i v8, 0
    vmv.v.i v18, 0
    vmv.v.i v20, 0
    vmv.v.i v22, 0
    vmv.v.i v24, 0
    vsetvli t0, zero, e8, m1, ta, ma
    mv t4, a0
    addi a4, a1, 128
    addi a5, a1, 256
    addi a6, a1, 384
    addi a7, a1, 512
    addi t0, a1, 640
    addi t1, a1, 768
    addi t5, a1, 896
    mv t6, t3
1:
    vle8.v v0, (t4)
    vle8.v v1, (a1)
    vle8.v v10, (a4)
    vle8.v v11, (a5)
    vle8.v v12, (a6)
    vle8.v v13, (a7)
    vle8.v v14, (t0)
    vle8.v v15, (t1)
    vle8.v v16, (t5)
    .insn r 0x2b, 0x3, 0x61, x2, x0, x1
    .insn r 0x2b, 0x3, 0x61, x4, x0, x10
    .insn r 0x2b, 0x3, 0x61, x6, x0, x11
    .insn r 0x2b, 0x3, 0x61, x8, x0, x12
    .insn r 0x2b, 0x3, 0x61, x18, x0, x13
    .insn r 0x2b, 0x3, 0x61, x20, x0, x14
    .insn r 0x2b, 0x3, 0x61, x22, x0, x15
    .insn r 0x2b, 0x3, 0x61, x24, x0, x16
    addi t4, t4, 128
    addi a1, a1, 1024
    addi a4, a4, 1024
    addi a5, a5, 1024
    addi a6, a6, 1024
    addi a7, a7, 1024
    addi t0, t0, 1024
    addi t1, t1, 1024
    addi t5, t5, 1024
    addi t6, t6, -1
    bnez t6, 1b
    vsetvli t0, zero, e32, m2, ta, ma
    vse32.v v2, (a2)
    addi a3, a2, 256
    vse32.v v4, (a3)
    addi a3, a2, 512
    vse32.v v6, (a3)
    addi a3, a2, 768
    vse32.v v8, (a3)
    addi a3, a2, 1024
    vse32.v v18, (a3)
    addi a3, a2, 1280
    vse32.v v20, (a3)
    addi a3, a2, 1536
    vse32.v v22, (a3)
    addi a3, a2, 1792
    vse32.v v24, (a3)
    addi a2, a2, 1024
    addi a2, a2, 1024
    addi t2, t2, -1
    bnez t2, 2b
    ret
