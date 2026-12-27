//! Owned device-visible memory, independent of finite transfer engines.

mod buffer;
mod chain;
mod engine;

pub use buffer::{DmaAddress, DmaBuffer, DmaDevice, DmaDirection};
pub use chain::{Capabilities, Descriptor, Endpoint, Route, Segment, Transfer};
pub use engine::{
    Channel, ChannelId, Engine, Event, Hardware, Lease, PioGuard, Prepared, State, Stop,
};

/// Configuration, resource or terminal transfer error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DmaError {
    /// Invalid extent, alignment, endpoint or transfer shape.
    Invalid,
    /// Insufficient backing frames or descriptor storage.
    Capacity,
    /// Device ownership or another operation prevents access.
    Busy,
    /// No permitted channel supports this request.
    Unsupported,
    /// Deadline elapsed; hardware may still own the transfer.
    Timeout,
    /// Controller fault with confirmed quiescence.
    Failed,
    /// Unconfirmed stop: backing and channel permanently quarantined.
    Poisoned,
}

#[cfg(any(test, feature = "qemu-test-smp-boot"))]
pub(crate) mod fixture;
#[cfg(test)]
mod tests;
