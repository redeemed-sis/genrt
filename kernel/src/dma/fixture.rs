//! Test-only live status model. The real channel gate, frame owner and
//! scheduler completion are exercised without issuing device transactions.
use super::*;
use crate::sync::IrqSpinLock;
use alloc::{boxed::Box, vec};
use core::sync::atomic::{AtomicBool, Ordering};

/// Bounded mock hardware status shared with a test IRQ producer.
pub(crate) struct Model {
    pub(crate) event: IrqSpinLock<Option<Event>>,
    pub(crate) stuck: AtomicBool,
    #[cfg(test)]
    pub(crate) refuse: AtomicBool,
    #[cfg(test)]
    pub(crate) reject_tail: AtomicBool,
    #[cfg(test)]
    pub(crate) parts: std::sync::Mutex<std::vec::Vec<Descriptor>>,
}

impl Model {
    /// # Returns
    /// An idle model, without allocation or I/O.
    pub(crate) const fn new() -> Self {
        Self {
            event: IrqSpinLock::new(None),
            stuck: AtomicBool::new(false),
            #[cfg(test)]
            refuse: AtomicBool::new(false),
            #[cfg(test)]
            reject_tail: AtomicBool::new(false),
            #[cfg(test)]
            parts: std::sync::Mutex::new(std::vec::Vec::new()),
        }
    }

    /// Allocate a test channel before IRQ publication.
    /// # Arguments
    /// * `index` - Test bank index.
    /// * `cache` - Optional synchronization observer.
    /// # Returns
    /// A finite-chain channel with a synthetic status register.
    pub(crate) fn channel(
        &'static self,
        index: u32,
        cache: Option<unsafe fn(usize, usize, DmaDirection, bool)>,
    ) -> Channel {
        // SAFETY: synthetic direct addresses; the model never dereferences them.
        let memory = unsafe { DmaDevice::new(0, 0, u64::MAX, cache).unwrap() };
        Channel::new(
            ChannelId {
                controller: 1,
                index,
            },
            Box::new(Backend(self, memory)),
        )
    }
}

struct Backend(&'static Model, DmaDevice);

// SAFETY: no external bus accesses and one synthetic status register per channel.
unsafe impl Hardware for Backend {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            memory: self.1,
            copy: true,
            transmit: true,
            receive: true,
            alignment: 4,
            widths: &[4],
            max_burst: 1,
            max_bytes: 65532,
            descriptor_size: 32,
            descriptor_alignment: 32,
            chaining: true,
        }
    }
    fn supports(&self, route: Route) -> bool {
        route.endpoint().is_none_or(|e| e.pacing().0 == 13)
    }
    fn encode(&self, _: Route, part: Descriptor, slot: &mut [u8]) -> Result<(), DmaError> {
        #[cfg(test)]
        if part.next.is_none() && self.0.reject_tail.load(Ordering::Acquire) {
            return Err(DmaError::Unsupported);
        }
        #[cfg(test)]
        self.0.parts.lock().unwrap().push(part);
        slot[..8].copy_from_slice(&part.bytes.to_le_bytes());
        Ok(())
    }
    unsafe fn start(&self, _: DmaAddress) -> bool {
        #[cfg(test)]
        if self.0.refuse.load(Ordering::Acquire) {
            return false;
        }
        self.0.event.lock().take();
        true
    }
    fn sample(&self) -> Option<Event> {
        self.0.event.lock().take()
    }
    fn recovery_ms(&self) -> u64 {
        0
    }
    fn stop(&self, _: bool, _: bool) -> Stop {
        let acknowledged = self.0.event.lock().take().is_some();
        if self.0.stuck.load(Ordering::Acquire) {
            Stop::Uncertain
        } else {
            Stop::Cancelled { acknowledged }
        }
    }
}

/// # Arguments
/// * `memory` - Test device aperture.
/// * `len` - Payload bytes.
/// # Returns
/// One allocated CPU-owned test segment.
/// # Errors
/// Invalid extent or unavailable test backing.
pub(crate) fn segment(memory: DmaDevice, len: usize) -> Result<Segment, DmaError> {
    Segment::new(DmaBuffer::allocate(&memory, len, 4)?, 0, len)
}

/// # Arguments
/// * `engine` - Published test inventory.
/// * `index` - Requested synthetic channel.
/// # Returns
/// A two-descriptor operation, allocated in task context.
/// # Errors
/// Unavailable channel, invalid configuration or exhausted frames.
pub(crate) fn operation(engine: &Engine, index: u32) -> Result<Prepared<'_>, DmaError> {
    let lease = engine.request(Route::MemoryToMemory, |id, _| id.index == index)?;
    let memory = lease.channel().capabilities().memory;
    lease.prepare(
        Transfer {
            source: vec![segment(memory, 16)?],
            destination: vec![segment(memory, 8)?, segment(memory, 8)?],
        },
        2,
    )
}
