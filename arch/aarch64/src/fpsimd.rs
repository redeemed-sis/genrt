//! AArch64 EL0 FP/AdvSIMD access and eager register transfers.

use core::arch::{asm, global_asm};

const FPEN_EL0_EL1: u64 = 0b11 << 20;

/// Enable FP and AdvSIMD on this CPU before scheduler admission, IRQs masked.
/// No allocation or blocking. Do not opt in to SVE or SME.
/// # Returns
/// False for missing, reserved or inconsistent feature fields or failed readback.
pub(crate) fn init_local() -> bool {
    let features: u64;
    // SAFETY: EL1 owns this CPU's register setup on both entry paths.
    unsafe {
        asm!("mrs {}, ID_AA64PFR0_EL1", out(reg) features, options(nomem, nostack));
    }
    // FP[19:16] and AdvSIMD[23:20] must match. 0 = base, 1 = also FP16.
    let fp = (features >> 16) & 0xf;
    let simd = (features >> 20) & 0xf;
    if fp != simd || fp > 1 {
        return false;
    }
    let access: u64;
    // SAFETY: set only FPEN and synchronize the execution context before
    // any transfer or lower-EL entry. Neither platform uses other extensions.
    unsafe {
        asm!(
            "msr CPACR_EL1, {enable}",
            "isb",
            "mrs {readback}, CPACR_EL1",
            enable = in(reg) FPEN_EL0_EL1,
            readback = out(reg) access,
            options(nostack, preserves_flags),
        );
    }
    access & FPEN_EL0_EL1 == FPEN_EL0_EL1
}

/// User-only suffix of the persistent scheduler context. Never stacked on IRQ.
#[repr(C, align(16))]
pub(super) struct Bank {
    vectors: [u128; 32],
    fpcr: u64,
    fpsr: u64,
}

unsafe extern "C" {
    fn arch_user_registers_save(dst: *mut Bank);
    fn arch_user_registers_restore(src: *const Bank);
}

impl Bank {
    #[cfg(feature = "qemu-test-kernel-runtime")]
    pub(super) fn vectors_are_zero_for_test(&self) -> bool {
        self.vectors == [0; 32] && self.fpcr == 0 && self.fpsr == 0
    }

    pub(super) fn save(&mut self) {
        #[cfg(feature = "qemu-test-kernel-runtime")]
        SAVES.fetch_add(1, Ordering::Relaxed);
        // SAFETY: scheduler exclusion pins the executing user and this bank.
        unsafe { arch_user_registers_save(self) };
    }

    pub(super) fn restore(&self) {
        #[cfg(feature = "qemu-test-kernel-runtime")]
        RESTORES.fetch_add(1, Ordering::Relaxed);
        // SAFETY: first entry, committed exec or handoff with IRQs masked.
        unsafe { arch_user_registers_restore(self) };
    }

    pub(super) fn reset_live() {
        static ZERO: Bank = Bank {
            vectors: [0; 32],
            fpcr: 0,
            fpsr: 0,
        };
        ZERO.restore();
    }
}

#[cfg(feature = "qemu-test-kernel-runtime")]
use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(feature = "qemu-test-kernel-runtime")]
static SAVES: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "qemu-test-kernel-runtime")]
static RESTORES: AtomicUsize = AtomicUsize::new(0);

// Single-CPU kernel fixture samples actual transfers around the sole EL0 probe.
#[cfg(feature = "qemu-test-kernel-runtime")]
#[unsafe(no_mangle)]
extern "C" fn arch_user_transfers_for_test(save: bool) -> usize {
    if save { &SAVES } else { &RESTORES }.load(Ordering::Relaxed)
}

// SAFETY: only the soft-float kernel calls these leaf routines. x0 points at
// the complete aligned bank; x1/x2 are scratch. No kernel ABI value lives in
// any V register (including V8..V15). Never call from a hard-float ABI.
global_asm!(
    r#"
    .pushsection .text.fpsimd, "ax"
    .arch_extension fp
    .arch_extension simd
    .macro vector_bank op
        \op q0, q1, [x0, #0]
        \op q2, q3, [x0, #32]
        \op q4, q5, [x0, #64]
        \op q6, q7, [x0, #96]
        \op q8, q9, [x0, #128]
        \op q10, q11, [x0, #160]
        \op q12, q13, [x0, #192]
        \op q14, q15, [x0, #224]
        \op q16, q17, [x0, #256]
        \op q18, q19, [x0, #288]
        \op q20, q21, [x0, #320]
        \op q22, q23, [x0, #352]
        \op q24, q25, [x0, #384]
        \op q26, q27, [x0, #416]
        \op q28, q29, [x0, #448]
        \op q30, q31, [x0, #480]
    .endm

    .global arch_user_registers_save
    .type arch_user_registers_save, %function
arch_user_registers_save:
    mrs x1, FPCR
    mrs x2, FPSR
    vector_bank stp
    str x1, [x0, #{fpcr}]
    str x2, [x0, #{fpsr}]
    ret
    .size arch_user_registers_save, .-arch_user_registers_save

    .global arch_user_registers_restore
    .type arch_user_registers_restore, %function
arch_user_registers_restore:
    ldr x1, [x0, #{fpcr}]
    ldr x2, [x0, #{fpsr}]
    vector_bank ldp
    msr FPCR, x1
    msr FPSR, x2
    ret
    .size arch_user_registers_restore, .-arch_user_registers_restore
    .purgem vector_bank
    .popsection
    "#,
    fpcr = const core::mem::offset_of!(Bank, fpcr),
    fpsr = const core::mem::offset_of!(Bank, fpsr),
);
