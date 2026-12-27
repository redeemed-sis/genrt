//! A fatal claim is permanent. A failed ordinary power operation may only
//! release its own bit, after undoing its platform register changes.

use core::sync::atomic::{AtomicU8, Ordering};

const REQUEST: u8 = 1;
const FATAL: u8 = 2;
const DENIED: i64 = 3;

struct Control(AtomicU8);

#[derive(Debug, PartialEq, Eq)]
enum Claim {
    Owner,
    DuringRequest,
    Lost,
}

impl Control {
    fn fatal(&self) -> Claim {
        match self.0.fetch_or(FATAL, Ordering::AcqRel) {
            0 => Claim::Owner,
            REQUEST => Claim::DuringRequest,
            _ => Claim::Lost,
        }
    }

    fn request(&self, operation: impl FnOnce() -> i64, on_fatal: impl FnOnce()) -> i64 {
        if self
            .0
            .compare_exchange(0, REQUEST, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return DENIED;
        }
        let error = operation();
        // A fatal arrival must not race a rollback that would disarm PM.
        if self.0.fetch_and(!REQUEST, Ordering::AcqRel) & FATAL != 0 {
            on_fatal();
        }
        error
    }
}

#[cfg(not(test))]
static CONTROL: Control = Control(AtomicU8::new(0));

// xtask supplies a validated policy. Standalone Cargo builds default to halt.
#[cfg(not(test))]
const TIMEOUT_MS: u32 = match option_env!("GENRT_PANIC_TIMEOUT_MS") {
    Some(value) => match u32::from_str_radix(value, 10) {
        Ok(ms) => ms,
        Err(_) => panic!("invalid GENRT_PANIC_TIMEOUT_MS"),
    },
    None => 0,
};

/// Run a regular power operation with exclusive access and local IRQs masked.
/// # Arguments
/// * `operation` - Platform reset or poweroff, returning only after failure.
/// # Returns
/// Architecture failure code, or never on success or concurrent fatal handoff.
/// No allocation or lock wait.
#[cfg(not(test))]
pub(super) fn request(operation: fn() -> i64) -> i64 {
    let saved = crate::arch_local_irq_save_and_disable();
    let error = CONTROL.request(operation, || {
        // Only a failing ordinary Pi request can owe the panic owner an arm.
        #[cfg(feature = "platform-raspberrypi-3b-plus")]
        crate::platform::pi_power::arm_fatal::<TIMEOUT_MS>();
        crate::arch_hard_fault()
    });
    crate::arch_local_irq_restore(saved);
    error
}

/// Claim terminal recovery before any UART access, including test reporting.
/// # Returns
/// Only the owner returns to report diagnostics. Other CPUs park immediately.
/// Neither allocates nor waits for other CPUs. Exceptions remain masked.
#[cfg(not(test))]
#[unsafe(no_mangle)]
pub extern "C" fn arch_fatal_prepare() {
    // SAFETY: this CPU is abandoning execution and never restores DAIF.
    unsafe {
        core::arch::asm!(
            "msr daifset, #0xf",
            "isb",
            options(nostack, preserves_flags)
        );
    }
    let claim = CONTROL.fatal();
    if claim == Claim::Lost {
        arch_fatal_finish();
    }
    let cpu = crate::arch_current_cpu_hardware_id();
    #[cfg(feature = "platform-raspberrypi-3b-plus")]
    let available =
        claim == Claim::DuringRequest || crate::platform::pi_power::arm_fatal::<TIMEOUT_MS>();
    #[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
    let available = delayed_reset::prepare(cpu, TIMEOUT_MS);

    let action = if TIMEOUT_MS == 0 { "halt" } else { "reboot" };
    let fallback = if TIMEOUT_MS != 0 && !available {
        " unavailable; halting"
    } else {
        ""
    };
    kernel::console::emergency_write(format_args!(
        "\n[ERROR] fatal: hw_cpu={cpu} policy={action} timeout_ms={TIMEOUT_MS}{fallback}\n"
    ));
}

/// Complete fatal recovery after best-effort diagnostics or on re-entry.
/// # Returns
/// Never. Pi parks without touching PM again. Only the QEMU fatal owner may
/// invoke PSCI at the original deadline. No allocation or IRQs.
#[cfg(not(test))]
#[unsafe(no_mangle)]
pub extern "C" fn arch_fatal_finish() -> ! {
    #[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
    if TIMEOUT_MS != 0 {
        delayed_reset::finish(crate::arch_current_cpu_hardware_id());
    }
    crate::arch_hard_fault()
}

#[cfg(all(not(test), not(feature = "platform-raspberrypi-3b-plus")))]
mod delayed_reset {
    use core::sync::atomic::{AtomicU64, Ordering};

    static OWNER: AtomicU64 = AtomicU64::new(u64::MAX);
    static DEADLINE: AtomicU64 = AtomicU64::new(0);

    /// Publish the original counter deadline before attempting diagnostics.
    /// # Arguments
    /// * `cpu` - Unique hardware ID, available even before logical binding.
    /// * `timeout_ms` - Configured delay; zero disables reset.
    /// # Returns
    /// True if the counter and PSCI are available and reset is enabled.
    /// Only the first fatal caller may publish. Does not wait or allocate.
    pub(super) fn prepare(cpu: u64, timeout_ms: u32) -> bool {
        if timeout_ms == 0 || !crate::platform::psci::reset_available() {
            return false;
        }
        let hz = u64::from(crate::timer::frequency_hz() as u32);
        if hz == 0 {
            return false;
        }
        let ticks = (hz * u64::from(timeout_ms)).div_ceil(1000);
        DEADLINE.store(
            crate::timer::counter().wrapping_add(ticks),
            Ordering::Relaxed,
        );
        OWNER.store(cpu, Ordering::Release);
        true
    }

    /// Attempt reset once, including on recursive entry by the same CPU.
    /// # Arguments
    /// * `cpu` - Current hardware ID.
    /// # Returns
    /// Only on a different CPU, absent policy, or unsuccessful reset.
    /// Busy-waits at most the remaining counter interval without allocation.
    pub(super) fn finish(cpu: u64) {
        if OWNER.load(Ordering::Acquire) != cpu {
            return;
        }
        let deadline = DEADLINE.load(Ordering::Relaxed);
        while (crate::timer::counter().wrapping_sub(deadline) as i64) < 0 {
            core::hint::spin_loop();
        }
        // A fault in the firmware call itself must not issue another call.
        OWNER.store(u64::MAX, Ordering::Release);
        let _ = crate::platform::system_restart();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Barrier, thread};

    #[test]
    fn one_fatal_owner_even_on_recursive_entry() {
        let control = Control(AtomicU8::new(0));
        let barrier = Barrier::new(4);
        let winners = thread::scope(|scope| {
            let cpus = std::array::from_fn::<_, 4, _>(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    control.fatal()
                })
            });
            cpus.into_iter()
                .map(|cpu| cpu.join().unwrap())
                .filter(|c| *c == Claim::Owner)
                .count()
        });
        assert_eq!(winners, 1);
        assert_eq!(control.fatal(), Claim::Lost);
        assert_eq!(
            control.request(|| panic!("must not touch PM"), || unreachable!()),
            DENIED
        );
    }

    #[test]
    fn failed_power_request_hands_off_after_rollback() {
        let control = Control(AtomicU8::new(0));
        assert_eq!(control.request(|| 1, || unreachable!()), 1);
        let mut arms = 0;
        control.request(
            || {
                assert_eq!(control.fatal(), Claim::DuringRequest);
                assert_eq!(control.fatal(), Claim::Lost);
                1
            },
            || arms += 1,
        );
        assert_eq!(arms, 1);
        assert_eq!(control.fatal(), Claim::Lost);
    }
}
