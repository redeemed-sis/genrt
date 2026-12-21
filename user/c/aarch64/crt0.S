.section .text.start, "ax"
.global _start
.extern genrt_heap_init
.extern main

.equ SYS_EXIT, 2

_start:
    bl genrt_heap_init
    cbnz w0, .Lexit
    // The initial argc and argv still reside on the original stack.
    ldr x0, [sp]
    add x1, sp, #8
    bl main
.Lexit:
    mov x8, #SYS_EXIT
    svc #0

1:
    wfe
    b 1b
