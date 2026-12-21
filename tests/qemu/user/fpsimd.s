// Capture the kernel's entry state before the C allocator can use SIMD.
.text
.macro vectors op, base
    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        \op q\n, [\base, #(16 * \n)]
    .endr
.endm

.macro capture
    vectors str, x6
    mrs x9, fpcr
    mrs x10, fpsr
    str x9, [x6, #512]
    str x10, [x6, #520]
.endm

.global fp_entry
.type fp_entry, %function
fp_entry:
    adrp x6, entry_bank
    add x6, x6, :lo12:entry_bank
    capture
    b _start
.size fp_entry, .-fp_entry

// x0..x3: syscall arguments, x4: number or -1 for a busy interval,
// x5/x6: expected/observed banks. Keep C out of the measured interval.
.global fp_probe
.type fp_probe, %function
fp_probe:
    stp d8, d9, [sp, #-80]!
    stp d10, d11, [sp, #16]
    stp d12, d13, [sp, #32]
    stp d14, d15, [sp, #48]
    mrs x9, fpcr
    mrs x10, fpsr
    stp x9, x10, [sp, #64]

    vectors ldr, x5
    ldr x9, [x5, #512]
    ldr x10, [x5, #520]
    msr fpcr, x9
    msr fpsr, x10
    cmn x4, #1
    b.eq 1f
    mov x8, x4
    svc #0
    b 3f
1:
    // Sample entry after installing the full pattern and return whether
    // the interval overlapped the other CPU0 thread's probe.
    isb
    mrs x9, cntpct_el0
    cmp x9, x0
    cset x9, lo
2:
    isb
    mrs x10, cntpct_el0
    cmp x10, x0
    b.lo 2b
    mov x0, x9
3:
    capture
    ldp x9, x10, [sp, #64]
    msr fpcr, x9
    msr fpsr, x10
    ldp d14, d15, [sp, #48]
    ldp d12, d13, [sp, #32]
    ldp d10, d11, [sp, #16]
    ldp d8, d9, [sp], #80
    ret
.size fp_probe, .-fp_probe
