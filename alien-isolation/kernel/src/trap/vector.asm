.attribute arch, "rv64gcv"

    .section .text.vector
    .globl save_vector_state
    .globl restore_vector_state
    .align 3

# a0 = 4 KiB vector data buffer (64-byte aligned)
# a1 = VectorCsrs: vl, vtype, vstart, vcsr, fcsr
save_vector_state:
    csrr t0, vl
    sd t0, 0(a1)
    csrr t0, vtype
    sd t0, 8(a1)
    csrr t0, vstart
    sd t0, 16(a1)
    csrr t0, vcsr
    sd t0, 24(a1)
    csrr t0, fcsr
    sd t0, 32(a1)

    vs8r.v v0, (a0)
    addi a0, a0, 1024
    vs8r.v v8, (a0)
    addi a0, a0, 1024
    vs8r.v v16, (a0)
    addi a0, a0, 1024
    vs8r.v v24, (a0)
    ret

# a0 = 4 KiB vector data buffer (64-byte aligned)
# a1 = VectorCsrs: vl, vtype, vstart, vcsr, fcsr
restore_vector_state:
    ld t0, 0(a1)
    ld t1, 8(a1)
    vsetvl x0, t0, t1

    # Whole-register loads must not resume from a stale vstart; restore the
    # saved vstart after the register file has been loaded.
    csrw vstart, zero

    vl8r.v v0, (a0)
    addi a0, a0, 1024
    vl8r.v v8, (a0)
    addi a0, a0, 1024
    vl8r.v v16, (a0)
    addi a0, a0, 1024
    vl8r.v v24, (a0)

    ld t0, 16(a1)
    csrw vstart, t0
    ld t0, 24(a1)
    csrw vcsr, t0
    ld t0, 32(a1)
    csrw fcsr, t0
    ret
