//! Architecture-neutral kernel runtime configuration.

pub(crate) mod account;
mod limits;
pub use limits::*;

/// Round-robin scheduler quantum in milliseconds.
pub(crate) const SCHED_RR_QUANTUM_MS: u64 = 10;

/// Total preallocated kernel thread slots, including idle and bootstrap threads.
pub(crate) const KERNEL_THREAD_CAPACITY: usize = 12;

/// Maximum logical CPUs represented by fixed kernel execution-local storage.
///
/// CPU0 may register secondary CPUs up to this capacity. Each registered CPU
/// consumes one scheduler-owned idle slot during activation.
pub(crate) const KERNEL_CPU_CAPACITY: usize = 4;
