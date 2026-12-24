//! Device IRQs: one route per input, one or more explicitly enabled actions.
//! Control is serialized per line. Dispatch pins one immutable action set.
//! System interrupts and exception frames stay with the architecture.

use crate::{cpu::CpuId, sync::IrqSpinLock};
use alloc::sync::Arc;
use core::{
    cell::UnsafeCell,
    sync::atomic::{AtomicU8, AtomicU32, Ordering},
};

/// Outcome of checking the interrupt condition on one device.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum IrqResult {
    /// This device asserted the line and was serviced.
    Handled,
    /// No pending condition on this device.
    NotMine,
}

/// One IRQ-safe device instance.
pub trait IrqHandler: Sync {
    /// Check the device and clear only its own interrupt condition.
    /// # Returns
    /// Handled or NotMine. No allocation, wait, scheduling or line management.
    fn handle_irq(&self) -> IrqResult;
}

/// Device classes below the reserved scheduler IPI and timer priorities.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Priority {
    /// Urgent device work.
    High,
    /// Ordinary device work.
    Normal,
    /// Background device work.
    Low,
}

/// Boot policy supplied by the system, never by an individual subscriber.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Policy {
    /// Single logical recipient for this domain.
    pub affinity: CpuId,
    /// Initial class of all device inputs in the domain.
    pub priority: Priority,
}

/// Electrical semantics decoded by platform bootstrap, not raw firmware flags.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Trigger {
    /// Wiring fixed by the controller.
    Fixed,
    /// Asserted while high.
    LevelHigh,
    /// Latched on a rising edge.
    RisingEdge,
}

/// Controller side of one fixed device domain. All operations are bounded,
/// allocation-free and never call drivers or re-enter the registry.
pub trait LineController: Sync {
    /// # Arguments
    /// * `index` - Controller-local slot.
    /// * `trigger` - Decoded firmware trigger.
    /// # Returns
    /// True only for implemented device inputs, never private/system sources.
    fn valid(&self, index: u32, trigger: Trigger) -> bool;

    /// # Arguments
    /// * `index` - Validated input not yet owned by a driver.
    /// * `trigger` - Validated trigger.
    /// * `policy` - System routing and device priority for the first owner.
    /// # Returns
    /// True after masking and routing the input under its line lock.
    fn configure(&self, index: u32, trigger: Trigger, policy: Policy) -> bool;

    /// # Arguments
    /// * `index` - Validated input.
    /// * `enabled` - Unmask if true, mask otherwise.
    /// # Returns
    /// Whether the change succeeded. Must support masking from IRQ context.
    fn set_enabled(&self, index: u32, enabled: bool) -> bool;

    /// Check for delivery already acknowledged but not yet completed.
    /// # Arguments
    /// * `index` - Validated input after disabling the departing action.
    /// * `last` - Last owner, so the line is masked and stale pending state
    ///   can be discarded without losing a peer's interrupt.
    /// # Returns
    /// True if removal may proceed. Never waits for a remote IRQ to finish.
    fn retire(&self, index: u32, last: bool) -> bool;
}

/// Refusal to create or control an IRQ registration.
#[derive(Debug, Eq, PartialEq)]
pub enum IrqError {
    /// Not a supported device input or trigger.
    Invalid,
    /// Incompatible ownership, duplicate, full line or in-flight delivery.
    Busy,
    /// Controller configuration or mask update failed.
    Controller,
}

/// Admission contract for all participants on one physical line.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Sharing {
    /// Reject every further claim.
    Exclusive,
    /// Allow other distinct, explicitly shared handlers with the same trigger.
    Shared,
}

enum Handler {
    Static(&'static dyn IrqHandler),
    Owned(Arc<dyn IrqHandler + Send>),
}

impl Handler {
    fn device(&self) -> &dyn IrqHandler {
        match self {
            Self::Static(handler) => *handler,
            Self::Owned(handler) => handler.as_ref(),
        }
    }
}

const ACTIONS: usize = 4;
const PIN: u8 = 1 << ACTIONS;
// A single stale delivery is normal when a device deasserts during entry.
// Bound repeated unclaimed work without resampling hardware in one IRQ.
const STORM_LIMIT: u8 = 8;

struct Owners {
    occupied: u8,
    sharing: Sharing,
    trigger: Trigger,
}

struct Slot {
    owners: IrqSpinLock<Owners>,
    handlers: [UnsafeCell<Option<Handler>>; ACTIONS],
    // Low bits are enabled participants. PIN protects every handler in the
    // reader's snapshot until the last callback returns.
    state: AtomicU8,
    unhandled: AtomicU32,
    consecutive: AtomicU8,
}

// SAFETY: writers hold owners and only mutate an unpublished cell. A reader
// pins the enabled bits in the same RMW that observes their publication.
// Removal clears the bit and checks PIN before taking or reusing the cell.
// Neither path creates a mutable reference to the entire handlers array.
unsafe impl Sync for Slot {}

/// Static storage sized by the selected controller, available before the heap.
pub struct Domain<const N: usize> {
    controller: &'static dyn LineController,
    policy: Policy,
    slots: [Slot; N],
}

impl<const N: usize> Domain<N> {
    /// # Arguments
    /// * `controller` - Permanent controller for this domain.
    /// * `policy` - Initial affinity and priority, independent of the probing CPU.
    /// # Returns
    /// Empty registry. Instantiate once per hardware domain, without allocation.
    pub const fn new(controller: &'static dyn LineController, policy: Policy) -> Self {
        Self {
            controller,
            policy,
            slots: [const {
                Slot {
                    owners: IrqSpinLock::new(Owners {
                        occupied: 0,
                        sharing: Sharing::Exclusive,
                        trigger: Trigger::Fixed,
                    }),
                    handlers: [const { UnsafeCell::new(None) }; ACTIONS],
                    state: AtomicU8::new(0),
                    unhandled: AtomicU32::new(0),
                    consecutive: AtomicU8::new(0),
                }
            }; N],
        }
    }

    /// # Arguments
    /// * `index` - Input decoded by the platform.
    /// * `trigger` - Corresponding trigger mode.
    /// # Returns
    /// Opaque resource for driver probe. Does not claim or change the line.
    /// # Errors
    /// `Invalid` for unsupported, reserved or out-of-domain inputs.
    pub fn resolve(&'static self, index: u32, trigger: Trigger) -> Result<DeviceIrq, IrqError> {
        let slot = self.slots.get(index as usize).ok_or(IrqError::Invalid)?;
        if !self.controller.valid(index, trigger) {
            return Err(IrqError::Invalid);
        }
        Ok(DeviceIrq {
            slot,
            controller: self.controller,
            index,
            trigger,
            policy: self.policy,
        })
    }

    /// Dispatch one validated device input on its routing CPU with IRQs masked.
    /// # Arguments
    /// * `index` - Same controller-local index used during resolution.
    /// # Returns
    /// Nothing. Visit every enabled participant once, without allocation,
    /// waiting or holding locks across callbacks. A persistent unclaimed
    /// source gets one non-waiting mask attempt per delivery past the limit.
    pub fn dispatch(&self, index: u32) {
        let Some(slot) = self.slots.get(index as usize) else {
            return;
        };
        let mut pending = slot.state.fetch_or(PIN, Ordering::AcqRel);
        if pending & PIN != 0 {
            // Only one non-nested recipient is supported. Never release a
            // different reader's pin, even on an erroneous second entry.
            return;
        }
        if pending == 0 {
            // First enable cannot publish over this pin until masking finishes.
            self.controller.set_enabled(index, false);
        }
        let enabled = pending;
        let mut handled = false;
        while pending != 0 {
            let i = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            // SAFETY: the pin above acquired this enabled cell and prevents
            // its removal. IRQ never clones or drops an owned handler.
            let action = unsafe { &*slot.handlers[i].get() }.as_ref().unwrap();
            handled |= action.device().handle_irq() == IrqResult::Handled;
        }
        if handled {
            slot.consecutive.store(0, Ordering::Relaxed);
        } else {
            slot.unhandled.fetch_add(1, Ordering::Relaxed);
            if enabled != 0 {
                let count = slot.consecutive.load(Ordering::Relaxed).saturating_add(1);
                slot.consecutive.store(count, Ordering::Relaxed);
                if count >= STORM_LIMIT {
                    // Never wait behind a remote writer. A changed set gets
                    // its own chance to service the source before masking.
                    if let Some(_owners) = slot.owners.try_lock() {
                        if slot.state.load(Ordering::Relaxed) == (PIN | enabled)
                            && self.controller.set_enabled(index, false)
                        {
                            slot.state.fetch_and(PIN, Ordering::Release);
                        }
                    }
                }
            }
        }
        slot.state.fetch_and(!PIN, Ordering::Release);
    }

    /// # Arguments
    /// * `index` - Controller-local slot to inspect.
    /// # Returns
    /// Wrapping count of deliveries nobody handled, or None outside
    /// the domain. No controller access, allocation or blocking.
    pub fn unhandled(&self, index: u32) -> Option<u32> {
        self.slots
            .get(index as usize)
            .map(|s| s.unhandled.load(Ordering::Relaxed))
    }
}

/// Validated device resource. Copies refer to the same physical input.
#[derive(Clone, Copy)]
pub struct DeviceIrq {
    slot: &'static Slot,
    controller: &'static dyn LineController,
    index: u32,
    trigger: Trigger,
    policy: Policy,
}

/// Unique participant capability. Drop intentionally leaves boot handlers
/// installed; use explicit unregister for removable devices.
pub struct IrqRegistration {
    irq: DeviceIrq,
    action: Option<usize>,
}

/// Claim one device input before or after heap initialization.
/// # Arguments
/// * `irq` - Resource resolved by bootstrap.
/// * `handler` - Permanent device instance, published before enablement.
/// # Returns
/// Exclusive control of an initially masked source. Local IRQ state is restored
/// on return. No allocation, sleep or device callback.
/// # Errors
/// `Busy` for an existing owner, or
/// `Controller` if setup failed before publication.
pub fn register(
    irq: DeviceIrq,
    handler: &'static dyn IrqHandler,
) -> Result<IrqRegistration, IrqError> {
    claim(irq, Handler::Static(handler), Sharing::Exclusive)
}

/// Join a shared input without reconfiguring or disabling existing participants.
/// # Arguments
/// * `irq` - Validated input with matching trigger.
/// * `handler` - Distinct permanent device instance that checks its own status.
/// # Returns
/// A disabled participant. Uses the line lock, no allocation or sleep.
/// # Errors
/// Invalid for zero-sized shared instances (no unique address), Busy for
/// duplicate, incompatible or full lines; Controller on setup failure.
pub fn register_shared(
    irq: DeviceIrq,
    handler: &'static dyn IrqHandler,
) -> Result<IrqRegistration, IrqError> {
    claim(irq, Handler::Static(handler), Sharing::Shared)
}

/// Install an already allocated device in task context. Retain the returned
/// capability: the registry holds the Arc until explicit unregister.
/// # Arguments
/// * `irq` - Validated input.
/// * `handler` - Instance transferred to the registry on success.
/// * `sharing` - Exclusive or explicitly shared ownership.
/// # Returns
/// A disabled participant. No allocation or sleep; drops failed claims unlocked.
/// # Errors
/// Invalid for zero-sized shared instances, Busy for duplicate, incompatible
/// or full lines; Controller on setup failure.
pub fn register_owned(
    irq: DeviceIrq,
    handler: Arc<dyn IrqHandler + Send>,
    sharing: Sharing,
) -> Result<IrqRegistration, IrqError> {
    claim(irq, Handler::Owned(handler), sharing)
}

fn claim(irq: DeviceIrq, handler: Handler, sharing: Sharing) -> Result<IrqRegistration, IrqError> {
    if sharing == Sharing::Shared && core::mem::size_of_val(handler.device()) == 0 {
        return Err(IrqError::Invalid);
    }
    let slot = irq.slot;
    let mut owners = slot.owners.lock();
    if owners.occupied == 0 {
        if !irq.controller.configure(irq.index, irq.trigger, irq.policy) {
            return Err(IrqError::Controller);
        }
        owners.sharing = sharing;
        owners.trigger = irq.trigger;
    } else if sharing == Sharing::Exclusive
        || owners.sharing != sharing
        || owners.trigger != irq.trigger
    {
        return Err(IrqError::Busy);
    }
    for cell in &slot.handlers {
        // SAFETY: owners excludes writers; dispatch only borrows immutably.
        if let Some(other) = unsafe { &*cell.get() } {
            if core::ptr::addr_eq(other.device(), handler.device()) {
                return Err(IrqError::Busy);
            }
        }
    }
    let i = owners.occupied.trailing_ones() as usize;
    let cell = slot.handlers.get(i).ok_or(IrqError::Busy)?;
    // SAFETY: vacant, never enabled since the last quiescent removal.
    unsafe { *cell.get() = Some(handler) };
    owners.occupied |= 1 << i;
    Ok(IrqRegistration {
        irq,
        action: Some(i),
    })
}

impl IrqRegistration {
    /// # Returns
    /// Publish this action; unmask hardware only on first enable. Takes
    /// the line lock without allocation or sleep. Idempotent.
    /// # Errors
    /// Invalid after removal, Busy during stray masking, Controller on failure.
    pub fn enable(&self) -> Result<(), IrqError> {
        let bit = 1 << self.action.ok_or(IrqError::Invalid)?;
        let irq = self.irq;
        let _owners = irq.slot.owners.lock();
        let state = &irq.slot.state;
        if state.load(Ordering::Relaxed) & !PIN != 0 {
            state.fetch_or(bit, Ordering::Release);
            return Ok(());
        }
        irq.slot.consecutive.store(0, Ordering::Relaxed);
        state
            .compare_exchange(0, bit, Ordering::AcqRel, Ordering::Relaxed)
            .map_err(|_| IrqError::Busy)?;
        if !irq.controller.set_enabled(irq.index, true) {
            state.fetch_and(!bit, Ordering::AcqRel);
            return Err(IrqError::Controller);
        }
        Ok(())
    }

    /// Quiesce this device's own interrupt source first on a shared line.
    /// # Returns
    /// Disable this action and mask the last subscriber. Already pinned
    /// callbacks may finish. Takes the line lock without allocation or sleep.
    /// # Errors
    /// Invalid after removal or Controller on hardware failure.
    pub fn disable(&self) -> Result<(), IrqError> {
        let bit = 1 << self.action.ok_or(IrqError::Invalid)?;
        let _owners = self.irq.slot.owners.lock();
        self.disable_locked(bit)
    }

    fn disable_locked(&self, bit: u8) -> Result<(), IrqError> {
        let irq = self.irq;
        if irq.slot.state.load(Ordering::Relaxed) & !PIN == bit
            && !irq.controller.set_enabled(irq.index, false)
        {
            return Err(IrqError::Controller);
        }
        irq.slot.state.fetch_and(!bit, Ordering::AcqRel);
        Ok(())
    }

    /// Remove one participant after quiescing its peripheral. Task context
    /// only; never waits for callbacks. Releases owned storage outside locks.
    /// # Returns
    /// Success invalidates this unique capability. No further callback can
    /// reference the removed action.
    /// # Errors
    /// Busy leaves the action disabled for retry after a pinned delivery;
    /// Invalid after removal or Controller on failure to mask.
    pub fn unregister(&mut self) -> Result<(), IrqError> {
        let i = self.action.ok_or(IrqError::Invalid)?;
        let bit = 1 << i;
        let slot = self.irq.slot;
        let retired = {
            let mut owners = slot.owners.lock();
            self.disable_locked(bit)?;
            if slot.state.load(Ordering::Acquire) & PIN != 0
                || !self
                    .irq
                    .controller
                    .retire(self.irq.index, owners.occupied == bit)
            {
                return Err(IrqError::Busy);
            }
            self.action = None;
            owners.occupied &= !bit;
            // SAFETY: prior snapshots have finished and new ones exclude
            // this disabled bit. Only this capability can remove the action.
            unsafe { (*slot.handlers[i].get()).take() }
        };
        drop(retired);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
