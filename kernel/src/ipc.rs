use crate::sync::{IrqSpinLock, WaitQueue};
use alloc::collections::VecDeque;

#[derive(Debug, Eq, PartialEq)]
pub enum SendError<T> {
    Full(T),
}
#[derive(Debug, Eq, PartialEq)]
pub enum SendTimeoutError<T> {
    Timeout(T),
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RecvError {
    Empty,
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RecvTimeoutError {
    Timeout,
}

/// Bounded mailbox. The lock protects only the ring; readiness is advisory.
pub struct Mailbox<T> {
    capacity: usize,
    buffer: IrqSpinLock<VecDeque<T>>,
    readable: WaitQueue,
    writable: WaitQueue,
}

impl<T> Mailbox<T> {
    /// Preallocate the ring in task or bootstrap context.
    /// # Arguments
    /// * `capacity` - Maximum number of messages; waiters are bounded by thread capacity.
    /// # Returns
    /// An empty mailbox with two independent condition queues. Does not block.
    /// # Panics
    /// On zero capacity or an unrepresentable allocation.
    pub fn with_capacity(capacity: usize) -> Self {
        if capacity == 0 {
            panic!("ipc: mailbox capacity must be non-zero");
        }
        Self {
            capacity,
            buffer: IrqSpinLock::new(VecDeque::with_capacity(capacity)),
            readable: WaitQueue::new(),
            writable: WaitQueue::new(),
        }
    }

    /// Inspect the fixed ring size.
    /// # Returns
    /// Message capacity without locking, allocation or blocking.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Inspect current occupancy.
    /// # Returns
    /// A snapshot under brief IRQ exclusion, without allocation or blocking.
    pub fn len(&self) -> usize {
        self.buffer.lock().len()
    }

    /// Observe readability without claiming a message.
    /// # Returns
    /// True if empty at observation time. No allocation or blocking.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Observe writability without reserving a slot.
    /// # Returns
    /// True if full at observation time. No allocation or blocking.
    pub fn is_full(&self) -> bool {
        self.len() == self.capacity()
    }

    /// Publish a message before notifying a reader outside the ring lock.
    /// # Arguments
    /// * `msg` - Value to transfer.
    /// # Returns
    /// On insertion. IRQ-safe, allocation-free and nonblocking.
    /// # Errors
    /// Returns the original value in `Full` if no slot was available.
    pub fn try_send(&self, msg: T) -> Result<(), SendError<T>> {
        let len = {
            let mut buffer = self.buffer.lock();
            // The configured limit may be smaller than the reserved capacity.
            if buffer.len() == self.capacity {
                return Err(SendError::Full(msg));
            }
            buffer.push_back(msg);
            buffer.len()
        };
        self.readable.wake_one();
        crate::trace!("ipc: send success len={len}");
        Ok(())
    }

    /// Remove the oldest message before notifying a writer outside the ring lock.
    /// # Returns
    /// The value claimed. IRQ-safe, allocation-free and nonblocking.
    /// # Errors
    /// Returns `Empty` if there was no message.
    pub fn try_recv(&self) -> Result<T, RecvError> {
        let (msg, len) = {
            let mut buffer = self.buffer.lock();
            let msg = buffer.pop_front().ok_or(RecvError::Empty)?;
            (msg, buffer.len())
        };
        self.writable.wake_one();
        crate::trace!("ipc: recv success len={len}");
        Ok(msg)
    }

    /// Send from task context, retrying after competing writers.
    /// # Arguments
    /// * `msg` - Message to transfer.
    /// # Returns
    /// On publication. May block without allocation.
    /// # Panics
    /// On blocking from IRQ or under preemption exclusion.
    pub fn send(&self, mut msg: T) {
        loop {
            match self.try_send(msg) {
                Ok(()) => return,
                Err(SendError::Full(value)) => {
                    msg = value;
                    self.writable.wait_until(|| !self.is_full());
                }
            }
        }
    }

    /// Receive in task context, retrying after competing readers.
    /// # Returns
    /// The oldest message claimed. May block without allocation.
    /// # Panics
    /// On blocking from IRQ or under preemption exclusion.
    pub fn recv(&self) -> T {
        loop {
            if let Ok(msg) = self.try_recv() {
                return msg;
            }
            self.readable.wait_until(|| !self.is_empty());
        }
    }

    /// Send from task context, retrying after competing writers.
    /// # Arguments
    /// * `msg` - Message to transfer.
    /// * `deadline` - Absolute counter deadline, not renewed on retry.
    /// # Returns
    /// On publication. May block without allocation.
    /// # Errors
    /// Returns `Timeout` with the unsent value if the deadline wins.
    /// # Panics
    /// On blocking from IRQ or under preemption exclusion.
    pub fn send_until_counter(&self, mut msg: T, deadline: u64) -> Result<(), SendTimeoutError<T>> {
        loop {
            match self.try_send(msg) {
                Ok(()) => return Ok(()),
                Err(SendError::Full(value)) => msg = value,
            }
            if deadline <= crate::time::now_counter() {
                return Err(SendTimeoutError::Timeout(msg));
            }
            if !self
                .writable
                .wait_until_counter(deadline, || !self.is_full())
            {
                return Err(SendTimeoutError::Timeout(msg));
            }
        }
    }

    /// Receive in task context, retrying after competing readers.
    /// # Arguments
    /// * `deadline` - Absolute counter deadline, not renewed on retry.
    /// # Returns
    /// The oldest message claimed. May block without allocation.
    /// # Errors
    /// Returns `Timeout` if the deadline wins.
    /// # Panics
    /// On blocking from IRQ or under preemption exclusion.
    pub fn recv_until_counter(&self, deadline: u64) -> Result<T, RecvTimeoutError> {
        loop {
            if let Ok(msg) = self.try_recv() {
                return Ok(msg);
            }
            if deadline <= crate::time::now_counter() {
                return Err(RecvTimeoutError::Timeout);
            }
            if !self
                .readable
                .wait_until_counter(deadline, || !self.is_empty())
            {
                return Err(RecvTimeoutError::Timeout);
            }
        }
    }

    /// Send from task context, retrying after competing writers.
    /// # Arguments
    /// * `msg` - Message to transfer.
    /// * `timeout_ticks` - Timeout in counter ticks, not renewed on retry.
    /// # Returns
    /// On publication. May block without allocation.
    /// # Errors
    /// Returns `Timeout` with the unsent value if the deadline wins.
    /// # Panics
    /// On blocking from IRQ or under preemption exclusion.
    pub fn send_timeout_ticks(
        &self,
        msg: T,
        timeout_ticks: u64,
    ) -> Result<(), SendTimeoutError<T>> {
        self.send_until_counter(msg, crate::time::now_counter().wrapping_add(timeout_ticks))
    }

    /// Receive in task context, retrying after competing readers.
    /// # Arguments
    /// * `timeout_ticks` - Timeout in counter ticks, not renewed on retry.
    /// # Returns
    /// The oldest message claimed. May block without allocation.
    /// # Errors
    /// Returns `Timeout` if the deadline wins.
    /// # Panics
    /// On blocking from IRQ or under preemption exclusion.
    pub fn recv_timeout_ticks(&self, timeout_ticks: u64) -> Result<T, RecvTimeoutError> {
        self.recv_until_counter(crate::time::now_counter().wrapping_add(timeout_ticks))
    }

    /// Send from task context, retrying after competing writers.
    /// # Arguments
    /// * `msg` - Message to transfer.
    /// * `timeout_ms` - Timeout in milliseconds, not renewed on retry.
    /// # Returns
    /// On publication. May block without allocation.
    /// # Errors
    /// Returns `Timeout` with the unsent value if the deadline wins.
    /// # Panics
    /// On blocking from IRQ or under preemption exclusion.
    pub fn send_timeout_ms(&self, msg: T, timeout_ms: u64) -> Result<(), SendTimeoutError<T>> {
        self.send_timeout_ticks(msg, crate::time::ms_to_counts(timeout_ms))
    }

    /// Receive in task context, retrying after competing readers.
    /// # Arguments
    /// * `timeout_ms` - Timeout in milliseconds, not renewed on retry.
    /// # Returns
    /// The oldest message claimed. May block without allocation.
    /// # Errors
    /// Returns `Timeout` if the deadline wins.
    /// # Panics
    /// On blocking from IRQ or under preemption exclusion.
    pub fn recv_timeout_ms(&self, timeout_ms: u64) -> Result<T, RecvTimeoutError> {
        self.recv_timeout_ticks(crate::time::ms_to_counts(timeout_ms))
    }

    /// Send from task context, retrying after competing writers.
    /// # Arguments
    /// * `msg` - Message to transfer.
    /// * `timeout_us` - Timeout in microseconds, not renewed on retry.
    /// # Returns
    /// On publication. May block without allocation.
    /// # Errors
    /// Returns `Timeout` with the unsent value if the deadline wins.
    /// # Panics
    /// On blocking from IRQ or under preemption exclusion.
    pub fn send_timeout_us(&self, msg: T, timeout_us: u64) -> Result<(), SendTimeoutError<T>> {
        self.send_timeout_ticks(msg, crate::time::us_to_counts(timeout_us))
    }

    /// Receive in task context, retrying after competing readers.
    /// # Arguments
    /// * `timeout_us` - Timeout in microseconds, not renewed on retry.
    /// # Returns
    /// The oldest message claimed. May block without allocation.
    /// # Errors
    /// Returns `Timeout` if the deadline wins.
    /// # Panics
    /// On blocking from IRQ or under preemption exclusion.
    pub fn recv_timeout_us(&self, timeout_us: u64) -> Result<T, RecvTimeoutError> {
        self.recv_timeout_ticks(crate::time::us_to_counts(timeout_us))
    }

    #[cfg(any(feature = "qemu-test-kernel-runtime", feature = "qemu-test-smp-boot"))]
    /// Sample both condition queues for test coordination.
    /// # Returns
    /// Combined registration count without allocation or blocking.
    pub(crate) fn waiter_count_for_test(&self) -> usize {
        self.readable.len_for_test() + self.writable.len_for_test()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, thread};

    #[test]
    fn mailbox_buffer_survives_host_contention() {
        const ITEMS: usize = 2_000;
        let mailbox = Arc::new(Mailbox::with_capacity(8));
        let producer_mailbox = Arc::clone(&mailbox);
        let producer = thread::spawn(move || {
            for value in 0..ITEMS {
                let mut pending = value;
                loop {
                    match producer_mailbox.try_send(pending) {
                        Ok(()) => break,
                        Err(SendError::Full(value)) => {
                            pending = value;
                            thread::yield_now();
                        }
                    }
                }
            }
        });
        let consumer = thread::spawn(move || {
            let mut sum = 0usize;
            for _ in 0..ITEMS {
                loop {
                    match mailbox.try_recv() {
                        Ok(value) => {
                            sum += value;
                            break;
                        }
                        Err(RecvError::Empty) => thread::yield_now(),
                    }
                }
            }
            sum
        });

        producer.join().unwrap();
        assert_eq!(consumer.join().unwrap(), (0..ITEMS).sum());
    }
}
