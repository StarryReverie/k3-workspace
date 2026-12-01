.attribute arch, "rv64gcv"

    .section .text.aicore
    .globl ac_vlenb
    .globl ac_dot8
    .globl ac_fma32
    .align 3

ac_vlenb:
    csrr a0, vlenb
    ret

# i64 ac_dot8(const i8 *a, const i8 *b, usize n)
#
# Sign-extend both i8 chunks to i16 with vwadd (EMUL=2), then widen-accumulate
# the products into an i32 register group with vwmacc (EMUL=4). The i32 lanes
# are reduced once at the end, so the result does not depend on VLEN.
#
# For n = 65536 and |a*b| <= 16384 the worst-case total is below 2^31:
#   65536 * 16384 = 2^30.
ac_dot8:
    # Zero the four-register i32 accumulator v8-v11.
    vsetvli t0, zero, e16, m4, ta, ma
    vmv.v.i v8, 0
1:
    vsetvli t0, a2, e8, m1, ta, ma
    vle8.v v0, (a0)
    vle8.v v1, (a1)
    vwadd.vx v2, v0, zero
    vwadd.vx v4, v1, zero
    vsetvli zero, t0, e16, m2, ta, ma
    vwmacc.vv v8, v2, v4
    add a0, a0, t0
    add a1, a1, t0
    sub a2, a2, t0
    bnez a2, 1b
    # Reduce the m4 i32 accumulator into element 0 of v13.
    vsetvli t0, zero, e32, m4, ta, ma
    vmv.v.i v12, 0
    vredsum.vs v13, v8, v12
    vmv.x.s a0, v13
    ret

# void ac_fma32(f32 *y, const f32 *x, usize n, f32 alpha)
#
# y[i] += alpha * x[i]
ac_fma32:
1:
    vsetvli t0, a2, e32, m1, ta, ma
    vle32.v v0, (a1)
    vle32.v v1, (a0)
    vfmacc.vf v1, fa0, v0
    vse32.v v1, (a0)
    slli t1, t0, 2
    add a0, a0, t1
    add a1, a1, t1
    sub a2, a2, t0
    bnez a2, 1b
    ret
