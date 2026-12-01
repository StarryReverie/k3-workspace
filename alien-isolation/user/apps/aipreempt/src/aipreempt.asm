.attribute arch, "rv64gcv"

    .section .text.aipreempt
    .globl ap_vlenb
    .globl ap_busy
    .align 3

ap_vlenb:
    csrr a0, vlenb
    ret

# void ap_busy(usize iters)
#
# CPU-bound vector work with no syscall and no yield. A timer interrupt is the
# only way another task on the same hart can run.
ap_busy:
    vsetvli t0, zero, e32, m1, ta, ma
    vmv.v.i v0, 1
    vmv.v.i v1, 2
    vmv.v.i v2, 0
1:
    vfmacc.vv v2, v0, v1
    addi a0, a0, -1
    bnez a0, 1b
    ret
