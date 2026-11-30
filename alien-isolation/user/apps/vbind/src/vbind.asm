.attribute arch, "rv64gcv"

    .section .text.vbind
    .globl vbind_set
    .align 3

# a0 = pattern
vbind_set:
    vsetvli t0, zero, e64, m1, ta, ma
    vmv.v.x v0, a0
    ret
