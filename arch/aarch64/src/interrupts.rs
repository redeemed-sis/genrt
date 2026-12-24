//! Static contract for the selected platform interrupt controller.
//!
//! GICv2 uses IAR/EOIR; BCM2837 uses local pending bits and mailbox clears.
//! Timer and IPI stay direct; only resolved peripheral inputs use the registry.

use crate::{
    platform::{PlatformInfo, interrupt_controller::Controller as Selected},
    timer,
};

use core::sync::atomic::{AtomicU32, Ordering};
use kernel::{
    cpu::CpuId,
    irq::{DeviceIrq, Domain, IrqError, LineController, Policy, Priority, Trigger},
};

/// Platform boot policy, independent of where the driver runs its probe.
pub(crate) const DEVICE_POLICY: Policy = Policy {
    affinity: CpuId::BOOT,
    priority: Priority::Normal,
};
static DEVICES: Domain<{ Selected::SLOTS }> = Domain::new(&Selected, DEVICE_POLICY);
static UNEXPECTED: AtomicU32 = AtomicU32::new(0);
static LAST_UNEXPECTED: AtomicU32 = AtomicU32::new(0);

/// # Arguments
/// * `index` - Platform-decoded input, not a raw DTB cell.
/// * `trigger` - Decoded trigger semantics.
/// # Returns
/// Validated resource without claiming or enabling it. Allocation-free.
/// # Errors
/// Invalid for a reserved or unsupported source or trigger.
pub(crate) fn device(index: u32, trigger: Trigger) -> Result<DeviceIrq, IrqError> {
    DEVICES.resolve(index, trigger)
}

/// At most one scheduler checkpoint is permitted per IRQ return.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Checkpoint {
    Timer,
    SchedulerIpi,
}

/// Sources reported by one controller acknowledgement.
///
/// Devices may accompany one timer or IPI. Each controller supplies a bounded
/// snapshot and retains its own acknowledgement token.
#[derive(Default)]
pub(crate) struct IrqEvents<D> {
    /// Validated inputs to visit once, without resampling hardware.
    pub(crate) devices: D,
    pub(crate) checkpoint: Option<Checkpoint>,
    pub(crate) unexpected: Option<u32>,
}

/// Controller operations required by architecture entry and boot.
pub(crate) trait InterruptController: LineController {
    /// Fixed storage bound including any holes in the controller's numbering.
    const SLOTS: usize;
    /// One bounded snapshot of controller-local device inputs.
    type Devices: IntoIterator<Item = u32>;

    /// Initialize CPU0-owned routing from validated `platform` MMIO ranges.
    /// Returns nothing; failure is fatal to boot.
    fn init_global(platform: &PlatformInfo);

    /// Initialize the executing CPU's private sources. Takes no arguments;
    /// returns whether timer and scheduler notification are ready.
    fn init_local() -> bool;

    /// Bind the executing interface to logical CPU `index`. Returns whether
    /// that CPU can receive targeted notifications.
    fn bind_cpu(index: usize) -> bool;

    /// Notify logical CPU `index` of scheduler work. Returns whether the
    /// target was valid and notification was sent.
    fn send_ipi(index: usize) -> bool;

    /// Controller-owned state required to complete one acknowledged IRQ.
    type Token;

    /// Read local pending state and acknowledge sources as required.
    /// # Returns
    /// None for a spurious IRQ, otherwise the controller token and bounded
    /// events for common dispatch. IRQ-only, no allocation or wait.
    fn acknowledge() -> Option<(Self::Token, IrqEvents<Self::Devices>)>;

    /// Complete controller-specific IRQ ordering using `token`.
    /// Returns nothing; QEMU EOIs the full IAR and Pi completes its MMIO
    /// acknowledgement barrier after common source handling.
    fn end(token: Self::Token);
}

/// Initialize CPU0-owned routing from validated `platform` ranges.
/// Returns nothing; the selected controller reports fatal boot failures.
pub(crate) fn init_global(platform: &PlatformInfo) {
    <Selected as InterruptController>::init_global(platform);
}

/// Initialize the executing CPU's private interrupt sources.
/// Takes no arguments; returns whether they are ready.
pub(crate) fn init_local() -> bool {
    <Selected as InterruptController>::init_local()
}

/// Bind executing controller state to logical CPU `index`.
/// Returns whether the target is valid and available.
pub(crate) fn bind_cpu(index: usize) -> bool {
    <Selected as InterruptController>::bind_cpu(index)
}

/// Notify logical CPU `index` of scheduler work.
/// Returns whether the target is bound and notification was sent.
pub(crate) fn send_ipi(index: usize) -> bool {
    <Selected as InterruptController>::send_ipi(index)
}

/// Service one controller event under local IRQ exclusion.
/// # Arguments
/// * `active` - Deferred selection, applied by IRQ exit only after EOI.
/// # Returns
/// After source handling and acknowledgement, without allocation or blocking.
pub(crate) fn dispatch(active: &mut kernel::sched::Handoff) {
    let Some((token, events)) = <Selected as InterruptController>::acknowledge() else {
        return;
    };
    #[cfg(feature = "wake-profile")]
    kernel::profile::irq_ack();
    events
        .devices
        .into_iter()
        .for_each(|index| DEVICES.dispatch(index));
    match events.checkpoint {
        Some(Checkpoint::Timer) => timer::on_timer_irq(active),
        Some(Checkpoint::SchedulerIpi) => kernel::sched::finish_scheduler_ipi(active),
        None => {}
    }
    if let Some(id) = events.unexpected {
        LAST_UNEXPECTED.store(id, Ordering::Relaxed);
        UNEXPECTED.fetch_add(1, Ordering::Relaxed);
    }
    <Selected as InterruptController>::end(token);
    #[cfg(feature = "wake-profile")]
    kernel::profile::interrupt_completed();
    #[cfg(feature = "qemu-test-smp-boot")]
    if events.checkpoint == Some(Checkpoint::Timer) {
        kernel::time::on_local_timer_probe_eoi_for_test();
    }
}
