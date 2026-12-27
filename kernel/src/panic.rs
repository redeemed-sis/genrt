#[cfg(not(test))]
use core::panic::PanicInfo;

#[cfg(not(test))]
unsafe extern "C" {
    fn arch_fatal_prepare();
    fn arch_fatal_finish() -> !;
}

/// Enter the common terminal path for a panic or unattributable exception.
/// # Arguments
/// * `reason` - Stable failure category for the test protocol.
/// * `diagnostics` - Best-effort emergency output; must not allocate, lock,
///   wait for IRQs, or require a current task.
/// # Returns
/// Never. Only the first owner reports diagnostics, after reset preparation.
#[cfg(not(test))]
pub fn fatal(reason: &'static str, diagnostics: impl FnOnce()) -> ! {
    // SAFETY: this CPU is abandoning execution, including the current frame.
    unsafe { arch_fatal_prepare() };
    #[cfg(feature = "qemu-test")]
    crate::test_support::protocol::abort("kernel", reason);
    #[cfg(not(feature = "qemu-test"))]
    let _ = reason;
    diagnostics();
    // SAFETY: only the terminal owner returns from prepare, on this same CPU.
    unsafe { arch_fatal_finish() }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    fatal("PANIC", || {
        crate::console::emergency_write(format_args!("[ERROR] panic: {info}\n"));
    })
}
