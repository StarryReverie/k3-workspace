.attribute arch, "rv64gcv"

    .section .text.vstate
    .globl vec_vlenb
    .globl vec_set
    .globl vec_store
    .align 3

vec_vlenb:
    csrr a0, vlenb
    ret

# a0 = pattern, returns vl
vec_set:
    vsetvli t0, zero, e64, m1, ta, ma
    vmv.v.x v0, a0
    mv a0, t0
    ret

# a0 = buffer, returns vl
vec_store:
    vsetvli t0, zero, e64, m1, ta, ma
    vse64.v v0, (a0)
    mv a0, t0
    ret
