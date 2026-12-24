//! Controller registration, exclusive leases and finite operation ownership.
use super::{
    Capabilities, Descriptor, DmaAddress, DmaBuffer, DmaDirection, DmaError, Route, Transfer,
};
use crate::{
    irq::{IrqHandler, IrqResult},
    sync::{Completion, IrqSpinLock, OncePublication},
    time,
};
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicBool, Ordering};

/// Physical channel identity, independent of request and interrupt routing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChannelId {
    /// Controller identifier assigned during discovery.
    pub controller: u32,
    /// Physical channel within that controller.
    pub index: u32,
}

/// Acknowledged condition from the currently armed chain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    /// Acknowledge only; not a logical completion.
    Progress,
    /// Final descriptor and outstanding accesses completed.
    Complete,
    /// Error at any descriptor; requires task-context recovery.
    Fault,
}

/// One permanently bound hardware channel. No callback allocates or sleeps.
/// # Safety
/// Implementors exclusively own the channel. Never touch peer status or
/// retain CPU borrows. Complete and successful stop must guarantee quiescence,
/// including pending reads, outstanding writes and stale IRQ conditions.
pub unsafe trait Hardware: Send + Sync {
    /// # Returns
    /// Supported channel subset, immutable after registration.
    fn capabilities(&self) -> Capabilities;
    /// Validate backend-specific pacing and request wiring without MMIO.
    /// # Arguments
    /// * `route` - Requested operation.
    /// # Returns
    /// True if supported in addition to generic constraints.
    fn supports(&self, route: Route) -> bool;
    /// Encode a validated portion without submitting hardware work.
    /// # Arguments
    /// * `route` - Whole operation direction and pacing.
    /// * `part` - Checked descriptor including its link.
    /// * `slot` - Exactly one descriptor of preallocated, zeroed backing.
    /// # Returns
    /// An encoded slot, with success notification on the final link only.
    /// # Errors
    /// Invalid or unsupported field encoding.
    fn encode(&self, route: Route, part: Descriptor, slot: &mut [u8]) -> Result<(), DmaError>;
    /// Drain old conditions and arm under the short channel IRQ lock. No polling.
    /// # Arguments
    /// * `first` - Published descriptor chain address.
    /// # Returns
    /// True on admission; false only if no hardware access was initiated.
    /// # Safety
    /// All referenced memory must remain pinned until completion or stop.
    unsafe fn start(&self, first: DmaAddress) -> bool;
    /// Sample and acknowledge current live channel conditions under the IRQ lock.
    /// # Returns
    /// None for no event (including peer IRQs), otherwise the observed condition.
    fn sample(&self) -> Option<Event>;
    /// Perform one bounded recovery step under the short IRQ gate. Never
    /// poll here; task code drops the gate between steps.
    /// # Arguments
    /// * `first` - Start cancellation or fault recovery.
    /// * `expired` - Final permitted step. A pending result poisons the channel.
    /// # Returns
    /// A confirmed outcome or explicit uncertainty, including on late faults.
    fn stop(&self, first: bool, expired: bool) -> Stop;

    /// # Returns
    /// Maximum recovery interval in milliseconds, including reset.
    fn recovery_ms(&self) -> u64;
}

/// Controller recovery progress, never inferred from a timed-out wait.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stop {
    /// Further task-context sampling required.
    Pending,
    /// Cancelled and confirmed quiescent.
    Cancelled {
        /// Stop acknowledged an actual pending interrupt before the IRQ handler.
        acknowledged: bool,
    },
    /// Error detected and safely drained.
    Failed,
    /// Cannot establish quiescence.
    Uncertain,
}

/// Logical client state. IRQ results are collected in task context.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    /// Validated CPU-owned chain.
    Prepared,
    /// Hardware owns all backing, including uncollected terminal events.
    Active,
    /// Final result synchronized for CPU access.
    Completed,
    /// A fault was recovered and hardware drained.
    Failed,
    /// Exclusive task-context stop in progress.
    Cancelling,
    /// Stop confirmed.
    Cancelled,
    /// Permanent quarantine.
    Poisoned,
}

struct Gate {
    armed: bool,
    consumed: bool,
    stopping: bool,
    result: Option<Event>,
    // Always retain one reference here. The IRQ can never run the destructor.
    signal: Arc<Completion>,
}

/// Boot-resident control plane. No payload pointers escape to IRQ context.
pub struct Channel {
    id: ChannelId,
    hardware: Box<dyn Hardware>,
    taken: AtomicBool,
    gate: IrqSpinLock<Gate>,
}

impl Channel {
    /// Bind one permitted hardware instance. Allocates once at configuration.
    /// # Arguments
    /// * `id` - Controller and physical index admitted by bootstrap.
    /// * `hardware` - Unique permanently bound backend.
    /// # Returns
    /// Unclaimed channel with a reusable latch.
    pub fn new(id: ChannelId, hardware: Box<dyn Hardware>) -> Self {
        Self {
            id,
            hardware,
            taken: AtomicBool::new(false),
            gate: IrqSpinLock::new(Gate {
                armed: false,
                consumed: false,
                stopping: false,
                result: None,
                signal: Arc::new(Completion::new()),
            }),
        }
    }

    /// # Returns
    /// Stable physical identity. No I/O.
    pub fn id(&self) -> ChannelId {
        self.id
    }
    /// # Returns
    /// Supported operations and limits. No allocation or I/O.
    pub fn capabilities(&self) -> Capabilities {
        self.hardware.capabilities()
    }

    // IRQ and task polling must read hardware *inside* the same arm gate.
    // An old controller delivery has no generation tag: only live status of
    // a drained/rearmed channel may claim a result, never the delivery alone.
    fn service(&self, irq: bool) -> bool {
        let signal = {
            let mut gate = self.gate.lock();
            // The controller may already have snapshotted a condition that
            // polling consumed. Credit one delivery, never a new completion.
            let retired = irq && core::mem::take(&mut gate.consumed);
            if !gate.armed {
                return retired;
            }
            let Some(event) = self.hardware.sample() else {
                return retired;
            };
            gate.consumed = !irq;
            if event == Event::Progress {
                return true;
            }
            gate.armed = false;
            // An interrupt from an aborted tail is not a successful copy.
            if gate.stopping && event == Event::Complete {
                return true;
            }
            gate.result = Some(event);
            gate.signal.clone()
        };
        signal.complete();
        true
    }

    #[cfg(feature = "qemu-test-smp-boot")]
    /// # Returns
    /// True for a published DMA waiter, under the IRQ gate. Test only.
    pub(crate) fn waiting(&self) -> bool {
        self.gate.lock().signal.has_waiter_for_test()
    }
}

impl IrqHandler for Channel {
    fn handle_irq(&self) -> IrqResult {
        if self.service(true) {
            IrqResult::Handled
        } else {
            IrqResult::NotMine
        }
    }
}

/// Frozen controller catalog. Only configuration extends the catalog.
#[derive(Default)]
pub struct Engine {
    channels: Vec<Arc<Channel>>,
    endpoints: Vec<super::Endpoint>,
    ports: Vec<(super::Endpoint, AtomicBool)>,
}

static ENGINE: OncePublication<Engine> = OncePublication::new();

impl Engine {
    /// Add a controller's permitted subset at bootstrap. May grow the catalog.
    /// # Arguments
    /// * `channels` - Distinct channels of one previously unregistered controller.
    /// # Returns
    /// After validating all capabilities, without any hardware access.
    /// # Errors
    /// Invalid for empty, mixed or duplicate identities or invalid limits.
    pub fn register(&mut self, channels: Vec<Channel>) -> Result<(), DmaError> {
        let id = channels.first().ok_or(DmaError::Invalid)?.id.controller;
        if self.channels.iter().any(|c| c.id.controller == id) {
            return Err(DmaError::Invalid);
        }
        for (i, ch) in channels.iter().enumerate() {
            let c = ch.capabilities();
            if ch.id.controller != id
                || channels[..i].iter().any(|p| p.id == ch.id)
                || !c.alignment.is_power_of_two()
                || c.max_bytes < c.alignment
                || !c.descriptor_alignment.is_power_of_two()
                || c.descriptor_size == 0
                || !c.descriptor_size.is_multiple_of(c.descriptor_alignment)
            {
                return Err(DmaError::Invalid);
            }
        }
        self.channels.extend(channels.into_iter().map(Arc::new));
        Ok(())
    }

    /// Retain a discovered peripheral endpoint, without claiming a channel.
    /// # Arguments
    /// * `endpoint` - Validated bus address and request wiring.
    /// # Returns
    /// After bootstrap catalog growth. No I/O.
    pub fn add_endpoint(&mut self, endpoint: super::Endpoint) {
        self.endpoints.push(endpoint);
    }
    /// # Returns
    /// Immutable endpoint inventory for device initialization. No I/O.
    pub fn endpoints(&self) -> &[super::Endpoint] {
        &self.endpoints
    }

    /// Authorize one exclusively delegated hardware port during bootstrap.
    /// Metadata for a PIO-only peripheral must remain unbound.
    /// # Arguments
    /// * `endpoint` - Previously discovered endpoint.
    /// # Returns
    /// After allocating a port claim slot, with no I/O.
    /// # Errors
    /// Invalid for unknown wiring or a duplicate bus port.
    /// # Safety
    /// The driver permanently delegates the port and its accessible address
    /// span to this engine, including the permitted directions. No PIO,
    /// competing driver, or alias may access it while delegated.
    pub unsafe fn authorize(&mut self, endpoint: super::Endpoint) -> Result<(), DmaError> {
        if !self.endpoints.contains(&endpoint)
            || self
                .ports
                .iter()
                .any(|(e, _)| e.address() == endpoint.address())
        {
            return Err(DmaError::Invalid);
        }
        self.ports.push((endpoint, AtomicBool::new(false)));
        Ok(())
    }

    /// Publish once after configuration. No allocation or blocking.
    /// # Returns
    /// Permanent boot catalog for IRQ registration and device clients.
    /// # Errors
    /// Busy if already published.
    pub fn install(self) -> Result<&'static Self, DmaError> {
        ENGINE.publish(self).map_err(|_| DmaError::Busy)?;
        ENGINE.get().ok_or(DmaError::Busy)
    }

    /// # Returns
    /// Boot catalog, or None without a DMA engine. No allocation or blocking.
    pub fn get() -> Option<&'static Self> {
        ENGINE.get()
    }

    /// # Returns
    /// Stable channel inventory for discovery and IRQ wiring. No allocation.
    pub fn channels(&self) -> &[Arc<Channel>] {
        &self.channels
    }

    /// Exclusively acquire a compatible channel. No allocation, MMIO or waiting.
    /// # Arguments
    /// * `route` - Direction and optional initialized endpoint.
    /// * `accept` - Additional client requirements on identity and capabilities.
    /// # Returns
    /// One exclusive lease, with no global lock.
    /// # Errors
    /// Unsupported if no match; Busy if all matches are leased or poisoned.
    pub fn request(
        &self,
        route: Route,
        accept: impl Fn(ChannelId, Capabilities) -> bool,
    ) -> Result<Lease<'_>, DmaError> {
        let port = match route.endpoint() {
            None => None,
            Some(e) => Some(
                &self
                    .ports
                    .iter()
                    .find(|(key, _)| *key == e)
                    .ok_or(DmaError::Unsupported)?
                    .1,
            ),
        };
        let mut error = DmaError::Unsupported;
        for channel in &self.channels {
            let c = channel.capabilities();
            if route.matches(channel.id.controller, &c)
                && channel.hardware.supports(route)
                && accept(channel.id, c)
            {
                if channel
                    .taken
                    .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
                {
                    if port.is_some_and(|p| p.swap(true, Ordering::Acquire)) {
                        channel.taken.store(false, Ordering::Release);
                        return Err(DmaError::Busy);
                    }
                    return Ok(Lease {
                        port,
                        channel,
                        route,
                        poisoned: false,
                    });
                }
                error = DmaError::Busy;
            }
        }
        Err(error)
    }
}

/// Exclusive right to arm one channel. Never transferred to the IRQ handler.
pub struct Lease<'a> {
    channel: &'a Channel,
    port: Option<&'a AtomicBool>,
    route: Route,
    poisoned: bool,
}
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        if !self.poisoned {
            if let Some(port) = self.port {
                port.store(false, Ordering::Release);
            }
            self.channel.taken.store(false, Ordering::Release);
        }
    }
}

impl<'a> Lease<'a> {
    /// # Returns
    /// Selected channel, including its memory aperture. No I/O.
    pub fn channel(&self) -> &Channel {
        self.channel
    }

    /// Validate streams and encode a reusable finite chain, in task context.
    /// # Arguments
    /// * `transfer` - Owned payload segments in stream order.
    /// * `capacity` - Caller-selected descriptor count to preallocate.
    /// # Returns
    /// CPU-owned, reusable operation. Allocates frame backing only here.
    /// # Errors
    /// Invalid ranges, unsupported encodings or insufficient descriptor capacity.
    pub fn prepare(self, transfer: Transfer, capacity: usize) -> Result<Prepared<'a>, DmaError> {
        let c = self.channel.capabilities();
        let size = capacity
            .checked_mul(c.descriptor_size)
            .filter(|n| *n > 0)
            .ok_or(DmaError::Capacity)?;
        let mut chain = DmaBuffer::allocate(&c.memory, size, c.descriptor_alignment)?;
        let count = transfer.build(self.route, &c, &mut chain, self.channel.hardware.as_ref())?;
        Ok(Prepared {
            lease: self,
            chain,
            transfer,
            count,
            state: State::Prepared,
        })
    }
}

/// One movable operation, including the lease, descriptors and every buffer.
/// Dropping an active handle attempts bounded stop in task context.
pub struct Prepared<'a> {
    lease: Lease<'a>,
    chain: DmaBuffer,
    transfer: Transfer,
    count: usize,
    state: State,
}

impl Prepared<'_> {
    /// # Returns
    /// Current client state without sampling registers.
    pub fn state(&self) -> State {
        self.state
    }
    /// # Returns
    /// Source and destination segment counts in stream order, without I/O.
    pub fn segment_counts(&self) -> (usize, usize) {
        (self.transfer.source.len(), self.transfer.destination.len())
    }

    /// # Returns
    /// Used and allocated descriptor counts, without I/O.
    pub fn descriptors(&self) -> (usize, usize) {
        (
            self.count,
            self.chain.len() / self.lease.channel.capabilities().descriptor_size,
        )
    }

    /// # Arguments
    /// * `index` - Zero-based source segment index.
    /// # Returns
    /// Mutable CPU-owned source range, without allocation or waiting.
    /// # Errors
    /// Invalid index or Busy while hardware may own the bytes.
    pub fn source(&mut self, index: usize) -> Result<&mut [u8], DmaError> {
        self.transfer.bytes(false, index)
    }
    /// # Arguments
    /// * `index` - Zero-based destination segment index.
    /// # Returns
    /// Mutable CPU-owned destination range, without allocation or waiting.
    /// # Errors
    /// Invalid index or Busy while hardware may own the bytes.
    pub fn destination(&mut self, index: usize) -> Result<&mut [u8], DmaError> {
        self.transfer.bytes(true, index)
    }

    /// Synchronize and arm without allocation or sleeping. Task context.
    /// # Returns
    /// After asynchronous admission; completion may already be pending.
    /// # Errors
    /// Poisoned, or Busy during another submission, retiring signal, or
    /// refusal before hardware admission.
    pub fn submit(&mut self) -> Result<(), DmaError> {
        let channel = self.lease.channel;
        match self.state {
            State::Poisoned => return Err(DmaError::Poisoned),
            State::Active | State::Cancelling => return Err(DmaError::Busy),
            _ => {}
        }
        {
            let mut gate = channel.gate.lock();
            // Even a remote waiter can resume before complete() returns.
            // A producer still holding the old latch prevents rearming it.
            Arc::get_mut(&mut gate.signal)
                .ok_or(DmaError::Busy)?
                .reset();
            gate.result = None;
            gate.stopping = false;
        }
        self.transfer.publish();
        let first = self
            .chain
            .publish(DmaDirection::ToDevice)
            .expect("CPU-owned chain");
        let admitted = {
            let mut gate = channel.gate.lock();
            // SAFETY: all segments and descriptors are pinned by this owner.
            gate.armed = unsafe { channel.hardware.start(first) };
            gate.armed
        };
        if !admitted {
            // SAFETY: backend rejected before initiating any accesses.
            unsafe {
                self.reclaim();
            }
            return Err(DmaError::Busy);
        }
        self.state = State::Active;
        Ok(())
    }

    /// Collect completion or recover a fault in task context. No allocation;
    /// any bounded recovery and cache work runs outside the gate.
    /// # Returns
    /// True for completed data, false while hardware remains active.
    /// # Errors
    /// Invalid before submission/after cancellation, Failed for a drained
    /// fault, Poisoned on uncertain recovery.
    pub fn poll(&mut self) -> Result<bool, DmaError> {
        match self.state {
            State::Completed => return Ok(true),
            State::Poisoned => return Err(DmaError::Poisoned),
            State::Failed => return Err(DmaError::Failed),
            State::Active => {}
            _ => return Err(DmaError::Invalid),
        }
        self.lease.channel.service(false);
        self.collect(false)
    }

    /// Wait on the common latched completion, then collect in task context.
    /// # Arguments
    /// * `timeout_ms` - Relative milliseconds; zero only polls.
    /// # Returns
    /// After full synchronization. No allocation; may block without owner locks.
    /// # Errors
    /// Timeout leaves ownership active. Other errors match poll.
    /// # Panics
    /// If blocking from IRQ or under preemption exclusion.
    pub fn wait(&mut self, timeout_ms: u64) -> Result<(), DmaError> {
        if self.state == State::Active && timeout_ms != 0 {
            let signal = self.lease.channel.gate.lock().signal.clone();
            if !signal.wait_timeout(time::ms_to_counts(timeout_ms)) {
                return Err(DmaError::Timeout);
            }
        }
        if self.poll()? {
            Ok(())
        } else {
            Err(DmaError::Timeout)
        }
    }

    /// Stop a live chain in task context. A terminal result already claimed
    /// by IRQ or polling takes precedence. Bounded and allocation-free.
    /// # Returns
    /// After cancellation or previously completed transfer.
    /// # Errors
    /// Failed on a recovered fault, Poisoned on unconfirmed stop.
    pub fn cancel(&mut self) -> Result<(), DmaError> {
        match self.state {
            State::Active => {
                self.lease.channel.service(false);
                self.collect(true).map(|_| ())
            }
            State::Poisoned => Err(DmaError::Poisoned),
            State::Failed => Err(DmaError::Failed),
            _ => Ok(()),
        }
    }

    fn collect(&mut self, cancel: bool) -> Result<bool, DmaError> {
        let channel = self.lease.channel;
        let mut result = {
            let gate = channel.gate.lock();
            if gate.armed && !cancel {
                return Ok(false);
            }
            gate.result
        };
        if result != Some(Event::Complete) {
            self.state = State::Cancelling;
            let start = time::now_counter();
            let limit = time::ms_to_counts(channel.hardware.recovery_ms());
            let mut first = true;
            loop {
                let expired = time::now_counter().wrapping_sub(start) >= limit;
                {
                    let mut gate = channel.gate.lock();
                    // A retiring transfer can still interrupt. The gate stays
                    // armed between stop steps until a terminal claim.
                    if gate.result == Some(Event::Complete) {
                        result = gate.result;
                        break;
                    }
                    gate.stopping = true;
                    let outcome = channel.hardware.stop(first, expired);
                    if !matches!(outcome, Stop::Pending) || expired {
                        gate.armed = false;
                        match outcome {
                            Stop::Cancelled { acknowledged } => {
                                gate.consumed |= acknowledged;
                                result = gate.result;
                            }
                            Stop::Failed => result = Some(Event::Fault),
                            Stop::Uncertain | Stop::Pending => {
                                self.lease.poisoned = true;
                                self.state = State::Poisoned;
                                return Err(DmaError::Poisoned);
                            }
                        }
                        break;
                    }
                }
                first = false;
                core::hint::spin_loop();
            }
        }
        // SAFETY: hardware completion or confirmed stop covers the whole chain.
        unsafe {
            self.reclaim();
        }
        self.state = match result {
            Some(Event::Complete) => State::Completed,
            Some(_) => State::Failed,
            None => State::Cancelled,
        };
        if self.state == State::Failed {
            Err(DmaError::Failed)
        } else {
            Ok(true)
        }
    }

    unsafe fn reclaim(&mut self) {
        // SAFETY: caller proved quiescence for descriptors and payloads.
        unsafe {
            self.chain.reclaim();
            self.transfer.reclaim();
        }
    }
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        // Failed stop leaves each DmaBuffer device-owned and the lease poisoned.
        if self.state == State::Active {
            let _ = self.cancel();
        }
    }
}
