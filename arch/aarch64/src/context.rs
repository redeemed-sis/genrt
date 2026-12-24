use core::{ffi::c_void, ptr::NonNull};

use kernel::arch::{ActiveContext, KernelContext, SyscallRequest};

use crate::{fpsimd::Bank, trap_frame::TrapFrame};

// The integer prefix is the AAPCS64 kernel continuation. EL0 ownership
// survives even an IRQ interrupting a syscall in EL1.
#[repr(C)]
struct Registers {
    callee: [u64; 12], // x19..x30
    sp: usize,
    user: u64,
    bank: Bank,
}

const _: () = {
    assert!(size_of::<Registers>() == KernelContext::STORAGE_BYTES);
    assert!(align_of::<Registers>() == KernelContext::STORAGE_ALIGN);
    assert!(core::mem::offset_of!(Registers, sp) == 96);
    assert!(core::mem::offset_of!(Registers, bank) == 112);
    assert!(TrapFrame::STACK_SIZE_BYTES <= 512);
};

const SYSCALL_NUMBER_REGISTER: usize = 8;
const SYSCALL_ARGUMENT_REGISTERS: core::ops::Range<usize> = 0..6;
const SVC_INSTRUCTION_BYTES: u64 = 4;

unsafe extern "C" {
    fn trap_restore_frame() -> !;
    fn arch_switch_registers(previous: *mut Registers, next: *const Registers);
}

/// Wrap the live AArch64 trap frame for generic kernel handling.
///
/// # Arguments
///
/// * `frame` - Exclusively borrowed frame saved by the active exception entry.
///
/// # Returns
///
/// Returns an opaque context with the same exclusive lifetime. Construction is
/// bounded and does not allocate, block, or alter IRQ state.
///
/// # Safety
///
/// `frame` must be the one live frame owned by the current exception entry, not
/// scheduler-saved storage, and no second context may be created for it.
pub(crate) unsafe fn active_context(frame: &mut TrapFrame) -> ActiveContext<'_> {
    let frame = NonNull::from(frame).cast::<c_void>();
    // SAFETY: upheld by this adapter's caller at the architecture entry point.
    unsafe { ActiveContext::from_raw(frame) }
}

/// Decode the AArch64 userspace syscall ABI from a saved trap frame.
///
/// # Arguments
///
/// * `frame` - Live lower-EL trap frame saved immediately after `svc`.
///
/// # Returns
///
/// Returns a request containing `x8` as the syscall number and `x0..x5` as
/// arguments. Decoding is bounded and does not allocate, block, or alter IRQ
/// state.
pub(crate) fn syscall_request(frame: &TrapFrame) -> SyscallRequest {
    let mut args = [0usize; 6];
    for (arg, register) in args.iter_mut().zip(SYSCALL_ARGUMENT_REGISTERS) {
        *arg = frame.x[register] as usize;
    }
    SyscallRequest::new(frame.x[SYSCALL_NUMBER_REGISTER] as usize, args)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_active_context_set_syscall_result(frame: *mut c_void, value: isize) {
    // SAFETY: the kernel facade passes its exclusively borrowed live frame.
    let frame = unsafe { active_frame_from_raw(frame) };
    frame.x[0] = value as u64;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_active_context_restart_syscall(frame: *mut c_void) {
    // SAFETY: the kernel facade passes its exclusively borrowed live frame.
    let frame = unsafe { active_frame_from_raw(frame) };
    frame.elr = frame
        .elr
        .checked_sub(SVC_INSTRUCTION_BYTES)
        .unwrap_or_else(|| panic!("arch: cannot restart syscall at ELR=0"));
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_active_context_replace_user(
    frame: *mut c_void,
    user_entry: usize,
    user_sp: usize,
) {
    // SAFETY: the kernel facade passes its exclusively borrowed live frame.
    let frame = unsafe { active_frame_from_raw(frame) };
    let kernel_sp = frame.kernel_sp as usize;
    frame.init_user_el0(user_entry, user_sp, kernel_sp, 0);
    // Only the infallible exec commit reaches here. The next switch-out
    // refreshes the saved copy from the new image's live state.
    Bank::reset_live();
}

// Initial RET enters the common register restore with a synthetic frame on
// the new stack. Thereafter the switch saves only a kernel call continuation.
unsafe fn initialize(saved: *mut KernelContext, top: usize, frame: TrapFrame, user: bool) {
    // SAFETY: the facade supplies exclusive zeroed storage and an aligned,
    // unpublished stack with room for a full exception frame.
    unsafe {
        let regs = &mut *saved.cast::<Registers>();
        regs.sp = top - TrapFrame::STACK_SIZE_BYTES;
        regs.callee[11] = trap_restore_frame as *const () as u64;
        regs.user = user as u64;
        (regs.sp as *mut TrapFrame).write(frame);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_kernel_context_init_kernel(
    saved: *mut KernelContext,
    top: usize,
    entry: usize,
    arg: usize,
    bootstrap: usize,
) {
    let mut frame = TrapFrame::zeroed();
    frame.init_kernel_el1(bootstrap, top, entry, arg);
    // SAFETY: constructor owns this unpublished stack and context.
    unsafe { initialize(saved, top, frame, false) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_kernel_context_init_user(
    saved: *mut KernelContext,
    entry: usize,
    sp: usize,
    top: usize,
    arg: usize,
) {
    let mut frame = TrapFrame::zeroed();
    frame.init_user_el0(entry, sp, top, arg);
    // SAFETY: fresh context has an initialized, zero user register bank.
    unsafe { initialize(saved, top, frame, true) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_kernel_context_init_fork_child(
    saved: *mut KernelContext,
    active: *const c_void,
    top: usize,
) {
    // SAFETY: parent frame and live user registers are pinned on this CPU;
    // only the child gets a distinct copy, before publication.
    unsafe {
        let mut frame = *active.cast::<TrapFrame>();
        frame.x[0] = 0;
        frame.kernel_sp = top as u64;
        initialize(saved, top, frame, true);
        (*saved.cast::<Registers>()).bank.save();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_prepare_switch(previous: *mut KernelContext, next: *const KernelContext) {
    let previous = previous.cast::<Registers>();
    let next = next.cast::<Registers>();
    // SAFETY: only this home CPU may transfer either continuation. Both
    // allocations stay pinned until this switch has left the outgoing stack.
    // No Rust borrows of either register bank span the actual switch.
    unsafe {
        if !previous.is_null() && (*previous).user != 0 {
            (*previous).bank.save();
        }
        if (*next).user != 0 {
            (*next).bank.restore();
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_switch_to(previous: *mut KernelContext, next: *const KernelContext) {
    // SAFETY: both stack allocations remain pinned by the committed local
    // selection. No scheduler lock or Rust register borrow spans this call.
    unsafe { arch_switch_registers(previous.cast(), next.cast()) }
}

#[cfg(feature = "qemu-test-kernel-runtime")]
#[unsafe(no_mangle)]
extern "C" fn arch_initial_frame_for_test() -> bool {
    #[repr(C, align(16))]
    struct Probe {
        before: [u64; 2],
        frame: TrapFrame,
        padding: u64,
        after: [u64; 2],
    }
    let guard = [0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210];
    let mut probe = Probe {
        before: guard,
        frame: TrapFrame::zeroed(),
        padding: 1,
        after: guard,
    };
    let top = (&raw mut probe.frame) as usize + TrapFrame::STACK_SIZE_BYTES;
    // SAFETY: Probe provides the aligned frame allocation immediately below
    // top. Registers has an all-zero valid representation.
    let mut regs: Registers = unsafe { core::mem::zeroed() };
    // SAFETY: both stores are exclusive for the synthetic first entry.
    unsafe { arch_kernel_context_init_user((&raw mut regs).cast(), 123, 0x1000, top, 42) };
    regs.sp == (&raw const probe.frame) as usize
        && regs.user == 1
        && regs.bank.vectors_are_zero_for_test()
        && probe.frame.x[0] == 42
        && probe.frame.elr == 123
        && probe.frame.kernel_sp == top as u64
        && probe.before == guard
        && probe.after == guard
        && probe.padding == 1
}

unsafe fn active_frame_from_raw<'a>(frame: *mut c_void) -> &'a mut TrapFrame {
    let frame = NonNull::new(frame)
        .unwrap_or_else(|| panic!("arch: active context hook received null frame"));
    // SAFETY: only `kernel::arch::ActiveContext` invokes these hooks, and its
    // constructor contract guarantees a live, exclusive AArch64 TrapFrame.
    unsafe { &mut *frame.cast::<TrapFrame>().as_ptr() }
}

// Read physical words, not Rust values: stack slots may contain uninitialized
// padding. No stack contents are exported, only the untouched prefix length.
#[cfg(any(feature = "qemu-test-kernel-runtime", feature = "qemu-test-smp-boot"))]
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_stack_unused_for_test(base: usize, size: usize) -> usize {
    let mut n = 0;
    while n < size {
        let word: u64;
        // SAFETY: permanently resident aligned stack; bounded single word
        // observation without creating an alias to another thread's locals.
        unsafe {
            core::arch::asm!("ldr {}, [{}]", out(reg) word, in(reg) base+n, options(nostack, readonly, preserves_flags))
        }
        if word != u64::from_ne_bytes([0xa5; 8]) {
            break;
        }
        n += 8;
    }
    n
}
