use core::arch::asm;

use crate::{context, esr, interrupts, trap_frame::TrapFrame};

const VECTOR_CURRENT_EL_SPX_SYNC: u64 = 4;
const ISS_SVC_SCHED_CALL: u32 = 0;

#[unsafe(no_mangle)]
pub extern "C" fn irq_entry(frame: *mut TrapFrame) {
    #[cfg(feature = "wake-profile")]
    kernel::profile::irq_entry(live_profile_entry(frame));
    // SAFETY: exception assembly supplies the live frame for this entry.
    let frame = unsafe { live_trap_frame(frame) };
    // SAFETY: exception assembly owns this one live frame for the complete IRQ
    // entry and no other ActiveContext is created before return.
    let mut active = unsafe { context::active_context(frame) };

    interrupts::dispatch(&mut active);
}

#[cfg(feature = "qemu-test-kernel-runtime")]
static USER_IRQS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[cfg(feature = "qemu-test-kernel-runtime")]
#[unsafe(no_mangle)]
extern "C" fn arch_user_irqs_for_test() -> usize {
    USER_IRQS.load(core::sync::atomic::Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub extern "C" fn lower_el_irq_entry(frame: *mut TrapFrame) {
    #[cfg(feature = "qemu-test-kernel-runtime")]
    USER_IRQS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    // Lower-EL IRQ frames have the same GPR/ELR/SPSR shape as current-EL
    // frames, but `TrapFrame.sp` contains the saved user `SP_EL0` and
    // `TrapFrame.kernel_sp` contains the EL1 stack to reinstall on return.
    irq_entry(frame);
}

#[unsafe(no_mangle)]
pub extern "C" fn sync_entry(vector: u64, frame: *mut TrapFrame) {
    let raw_esr = read_esr_el1();
    let ec = esr::ec(raw_esr);
    let iss = esr::iss(raw_esr);

    // `sync_entry` is the narrow Rust-side dispatcher for controlled synchronous
    // traps that originate from kernel thread code. We currently accept
    // scheduler-controlled `svc` calls from the current EL1 thread path;
    // any other synchronous exception remains fatal and goes through
    // `exception_entry()` for diagnostics + halt.
    if vector == VECTOR_CURRENT_EL_SPX_SYNC
        && ec == esr::EC_SVC_AARCH64
        && iss == ISS_SVC_SCHED_CALL
    {
        // SAFETY: exception assembly supplies the live frame for this entry.
        let frame = unsafe { live_trap_frame(frame) };
        // SAFETY: `exceptions.s` saved a live trap frame for the current EL1 thread before
        // calling into Rust. `x0` carries a pointer to the typed sched-call request
        // from `arch_sched_call()`.
        let request = frame.x[0] as *const core::ffi::c_void;
        // SAFETY: this controlled current-EL SVC owns one live frame until the
        // sched-call dispatcher returns or replaces it through the scheduler.
        let mut active = unsafe { context::active_context(frame) };
        kernel::sched::call::on_arch_sched_call(&mut active, request);
        return;
    }

    exception_entry(vector, frame as *const TrapFrame)
}

#[unsafe(no_mangle)]
/// Handle a lower-EL syscall or synchronous fault using its exclusive frame.
///
/// Known syscalls take an allocation-free dispatch path without a diagnostic
/// frame copy or FAR read. Handlers may allocate or block under their existing
/// contracts. Fault diagnostics run before process termination replaces the
/// live return context.
///
/// # Arguments
///
/// * `vector` - Exception-vector identity used by the fatal fallback.
/// * `frame` - Non-null, aligned live frame saved by exception assembly.
///
/// # Returns
///
/// Returns after handling the syscall or replacing the faulting process's
/// return context. An unattributed fault enters the non-returning fatal path.
///
/// # Panics
///
/// Panics if `frame` is null.
///
/// # Safety
///
/// Exception assembly must exclusively own the writable frame and keep it
/// resident until this entry returns; no other reference may access it.
pub extern "C" fn lower_el_sync_entry(vector: u64, frame: *mut TrapFrame) {
    let raw_esr = read_esr_el1();
    let ec = esr::ec(raw_esr);
    // Read from the original assembly allocation before creating a 280-byte
    // TrapFrame reference; padding is not part of that reference's extent.
    #[cfg(feature = "wake-profile")]
    let profile_entry = live_profile_entry(frame);

    // This is the userspace syscall/fault boundary. It is deliberately separate
    // from `sync_entry()`, whose SVC #0 ABI is reserved for controlled EL1 thread
    // calls such as sleep, mailbox wait, exit, and join.
    // SAFETY: exception assembly supplies the live frame for this entry.
    let frame = unsafe { live_trap_frame(frame) };
    let fault = if ec == esr::EC_SVC_AARCH64 {
        let request = context::syscall_request(frame);
        #[cfg(feature = "wake-profile")]
        kernel::profile::svc_entry(profile_entry);
        // SAFETY: lower-EL synchronous entry owns this one live frame for the
        // complete syscall and any scheduler handoff before return.
        let mut active = unsafe { context::active_context(frame) };
        match kernel::syscall::dispatch(&mut active, request) {
            Ok(()) => return,
            Err(kernel::syscall::DispatchError::UnknownSyscall(nr)) => {
                // Unknown dispatch leaves the frame untouched. Ending this
                // borrow lets the cold path log it before fault handoff.
                kernel::process::UserFault::unknown_syscall(nr)
            }
        }
    } else {
        kernel::process::UserFault::sync_exception(user_fault_kind(raw_esr))
    };
    handle_lower_el_user_fault(vector, frame, raw_esr, fault);
}

#[cfg(feature = "wake-profile")]
fn live_profile_entry(frame: *const TrapFrame) -> u64 {
    // SAFETY: called only by live IRQ/lower-EL SVC entry before frame handoff.
    // Assembly allocated 288 bytes and initialized the +280 padding probe;
    // saved contexts use +280 for the owner tag and never reach this helper.
    unsafe { frame.cast::<u8>().add(280).cast::<u64>().read() }
}

#[cold]
#[inline(never)]
fn handle_lower_el_user_fault(
    vector: u64,
    frame: &mut TrapFrame,
    raw_esr: u64,
    fault: kernel::process::UserFault,
) {
    let label = match fault.kind {
        kernel::process::UserFaultKind::UnknownSyscall(_) => "unknown syscall",
        _ => "sync fault",
    };
    // Diagnose the original frame before process termination can replace it.
    // Successful SVC entry needs neither FAR nor a diagnostic frame copy.
    log_lower_el_user_fault(label, &fault, raw_esr, read_far_el1(), frame);
    let frame_ptr = frame as *const TrapFrame;
    // SAFETY: this cold path owns the same exception frame after syscall
    // dispatch (if any) has released its exclusive active-context borrow.
    let mut active = unsafe { context::active_context(frame) };
    if kernel::process::kill_current_process_on_user_fault(&mut active, fault).is_ok() {
        return;
    }

    match fault.kind {
        kernel::process::UserFaultKind::UnknownSyscall(nr) => {
            kernel::error!("exception: lower EL syscall fault without current process nr={nr}");
        }
        _ => {
            let ec = esr::ec(raw_esr);
            let iss = esr::iss(raw_esr);
            kernel::error!(
                "exception: lower EL sync fault without current process EC=0x{ec:02x} ({}) ISS=0x{iss:08x}",
                esr::ec_name(ec)
            );
        }
    }
    drop(active);
    exception_entry(vector, frame_ptr)
}

/// Borrow the frame supplied by exception assembly for one entry invocation.
///
/// # Safety
///
/// `frame` must be non-null, aligned, writable, and exclusively owned by the
/// current exception entry for the returned lifetime.
unsafe fn live_trap_frame<'a>(frame: *mut TrapFrame) -> &'a mut TrapFrame {
    // SAFETY: every Rust exception entry is called by `exceptions.s` with a
    // non-null, aligned, writable frame that remains live until entry returns.
    unsafe { frame.as_mut() }.unwrap_or_else(|| panic!("exception: null live trap frame"))
}

fn log_lower_el_user_fault(
    label: &str,
    fault: &kernel::process::UserFault,
    raw_esr: u64,
    far: u64,
    frame: &TrapFrame,
) {
    kernel::warn!(
        "exception: lower EL {label} kind={:?} esr=0x{:x} far=0x{:x} elr=0x{:x} spsr=0x{:x} sp_el0=0x{:x} x8=0x{:x}",
        fault.kind,
        raw_esr,
        far,
        frame.elr,
        frame.spsr,
        frame.sp,
        frame.x[8]
    );
}

#[unsafe(no_mangle)]
pub extern "C" fn exception_entry(vector: u64, frame: *const TrapFrame) -> ! {
    // SAFETY: fatal exception handling is terminal; masking interrupts makes
    // the diagnostic path deterministic even if a future caller forgets to.
    unsafe {
        asm!(
            "msr daifset, #0xf",
            options(nomem, nostack, preserves_flags)
        );
        asm!("isb", options(nomem, nostack, preserves_flags));
    }

    let (source, kind) = vector_source_kind(vector);
    let raw_esr = read_esr_el1();
    let raw_far = read_far_el1();
    let raw_current_el = read_current_el();
    let raw_spsr = read_spsr_el1();
    let ec = esr::ec(raw_esr);
    let iss = esr::iss(raw_esr);

    // CPU0 may never service TX again. Bypass both the normal queue and
    // its lock, including when a fault interrupted an active raw session.
    macro_rules! fatal {
        ($($args:tt)*) => {
            kernel::console::emergency_write(format_args!("{}\n", format_args!($($args)*)))
        };
    }
    fatal!("\n[ERROR] exception: fatal");
    fatal!("exception: source={source} kind={kind}");
    fatal!(
        "exception: CurrentEL=0x{raw_current_el:016x} EL={}",
        (raw_current_el >> 2) & 0x3
    );
    fatal!(
        "exception: ESR_EL1=0x{raw_esr:016x} EC=0x{ec:02x} ({}) ISS=0x{iss:08x}",
        esr::ec_name(ec)
    );
    fatal!("exception: FAR_EL1=0x{raw_far:016x}");
    fatal!("exception: ELR_EL1=0x{:016x}", read_elr_el1());
    fatal!("exception: SPSR_EL1=0x{raw_spsr:016x}");

    if frame.is_null() {
        fatal!("exception: trap_frame=<null>");
    } else {
        // SAFETY: exception entry assembly passes a live saved trap frame.
        let tf = unsafe { &*frame };
        fatal!(
            "exception: tf.x0=0x{:016x} tf.x1=0x{:016x} tf.x2=0x{:016x} tf.x3=0x{:016x}",
            tf.x[0],
            tf.x[1],
            tf.x[2],
            tf.x[3]
        );
        fatal!(
            "exception: tf.x29=0x{:016x} tf.x30=0x{:016x}",
            tf.x[29],
            tf.x[30]
        );
        fatal!(
            "exception: tf.mode={:?} tf.sp=0x{:016x} tf.kernel_sp=0x{:016x}",
            tf.frame_mode(),
            tf.sp,
            tf.kernel_sp
        );
        fatal!(
            "exception: tf.elr=0x{:016x} tf.spsr=0x{:016x}",
            tf.elr,
            tf.spsr
        );
        if is_lower_el_vector(vector) {
            fatal!("exception: saved SP_EL0=0x{:016x}", tf.sp);
        }
    }

    crate::arch_hard_fault()
}

#[inline(always)]
fn is_lower_el_vector(vector: u64) -> bool {
    (8..=15).contains(&vector)
}

#[inline(always)]
fn vector_source_kind(vector: u64) -> (&'static str, &'static str) {
    match vector {
        0 => ("current_el_sp0", "sync"),
        1 => ("current_el_sp0", "irq"),
        2 => ("current_el_sp0", "fiq"),
        3 => ("current_el_sp0", "serror"),
        4 => ("current_el_spx", "sync"),
        5 => ("current_el_spx", "irq"),
        6 => ("current_el_spx", "fiq"),
        7 => ("current_el_spx", "serror"),
        8 => ("lower_el_aarch64", "sync"),
        9 => ("lower_el_aarch64", "irq"),
        10 => ("lower_el_aarch64", "fiq"),
        11 => ("lower_el_aarch64", "serror"),
        12 => ("lower_el_aarch32", "sync"),
        13 => ("lower_el_aarch32", "irq"),
        14 => ("lower_el_aarch32", "fiq"),
        15 => ("lower_el_aarch32", "serror"),
        _ => ("unknown", "unknown"),
    }
}

fn user_fault_kind(raw_esr: u64) -> kernel::process::UserFaultKind {
    let ec = esr::ec(raw_esr);
    let iss = esr::iss(raw_esr);
    let fault_status = iss & 0x3f;

    match ec {
        esr::EC_INST_ABORT_LOWER if is_translation_fault(fault_status) => {
            kernel::process::UserFaultKind::InstructionTranslationFault
        }
        esr::EC_DATA_ABORT_LOWER if is_translation_fault(fault_status) => {
            kernel::process::UserFaultKind::DataTranslationFault
        }
        esr::EC_INST_ABORT_LOWER if is_permission_fault(fault_status) => {
            kernel::process::UserFaultKind::InstructionPermissionFault
        }
        esr::EC_DATA_ABORT_LOWER if is_permission_fault(fault_status) => {
            kernel::process::UserFaultKind::DataPermissionFault
        }
        esr::EC_INST_ABORT_LOWER => kernel::process::UserFaultKind::InstructionAbort,
        esr::EC_DATA_ABORT_LOWER => kernel::process::UserFaultKind::DataAbort,
        _ => kernel::process::UserFaultKind::OtherSync,
    }
}

fn is_translation_fault(fault_status: u32) -> bool {
    matches!(fault_status, 0b000100..=0b000111)
}

fn is_permission_fault(fault_status: u32) -> bool {
    matches!(fault_status, 0b001100..=0b001111)
}

#[inline(always)]
fn read_esr_el1() -> u64 {
    let value: u64;
    // SAFETY: reading system register for exception diagnostics in EL1.
    unsafe {
        asm!(
            "mrs {value}, ESR_EL1",
            value = out(reg) value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

#[inline(always)]
fn read_far_el1() -> u64 {
    let value: u64;
    // SAFETY: reading system register for exception diagnostics in EL1.
    unsafe {
        asm!(
            "mrs {value}, FAR_EL1",
            value = out(reg) value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

#[inline(always)]
fn read_elr_el1() -> u64 {
    let value: u64;
    // SAFETY: reading system register for exception diagnostics in EL1.
    unsafe {
        asm!(
            "mrs {value}, ELR_EL1",
            value = out(reg) value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

#[inline(always)]
fn read_spsr_el1() -> u64 {
    let value: u64;
    // SAFETY: reading system register for exception diagnostics in EL1.
    unsafe {
        asm!(
            "mrs {value}, SPSR_EL1",
            value = out(reg) value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

#[inline(always)]
fn read_current_el() -> u64 {
    let value: u64;
    // SAFETY: reading current exception level for diagnostics.
    unsafe {
        asm!(
            "mrs {value}, CurrentEL",
            value = out(reg) value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}
