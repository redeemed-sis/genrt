//! Logical text terminals. The transport owns its queues and serializes
//! delivery; a terminal knows neither the hardware nor a particular open.

use crate::{
    device::{Access, Device, DeviceFile},
    errno::{self, Errno},
    fs::poll::{IN, OUT, Readiness},
    sync::WaitSet,
};
use alloc::{boxed::Box, collections::TryReserveError, sync::Arc};
use core::{
    ffi::CStr,
    sync::atomic::{AtomicBool, Ordering},
};

/// The byte stream used by a terminal. Readiness is observed independently
/// of the mutable file lease. The transport serializes its queue and drain.
pub(crate) trait Transport: Readiness {
    /// # Returns
    /// Maximum logical write size. Constant, allocation-free and nonblocking.
    fn write_limit(&self) -> usize;

    /// Read into preallocated staging in task context.
    /// # Arguments
    /// * `out` - Destination for received bytes.
    /// * `nonblock` - Return immediately instead of waiting for input.
    /// # Returns
    /// Bytes delivered. May sleep, never allocates.
    /// # Errors
    /// `EAGAIN` if not ready in nonblocking mode, or a transport error.
    fn read(&self, out: &mut [u8], nonblock: bool) -> Result<usize, Errno>;

    /// Queue a text transfer in task context.
    /// # Arguments
    /// * `bytes` - Logical input bytes, before output processing.
    /// * `output` - Shared cursor for a synchronous drain, if needed.
    /// * `nonblock` - Accept an available prefix instead of waiting for space.
    /// # Returns
    /// Source bytes accepted. May sleep, never allocates.
    /// # Errors
    /// `EAGAIN` if no progress in nonblocking mode, or a transport error.
    fn write(&self, bytes: &[u8], output: &Output, nonblock: bool) -> Result<usize, Errno>;
}

/// Shared identity and text state of one terminal.
pub struct Terminal {
    name: &'static CStr,
    transport: &'static dyn Transport,
    pub(crate) output: Output,
}

/// Output cursor shared across opens and borrowed only for a drain.
pub(crate) struct Output {
    // Only the transport's single output pump advances this cursor, even
    // when successive batches run on different CPUs. Never lock across TX.
    pending_lf: AtomicBool,
}

/// Text input is byte-oriented. Editing and echo belong to the shell.
pub(crate) const INPUT_CAPACITY: usize = 256;

impl Terminal {
    /// Create a terminal before publishing its device.
    /// # Arguments
    /// * `name` - Canonical absolute path, independent of lookup spelling.
    /// * `transport` - Byte stream shared by every open of this terminal.
    /// # Returns
    /// An idle terminal. No allocation, I/O or blocking.
    pub(crate) const fn new(name: &'static CStr, transport: &'static dyn Transport) -> Self {
        Self {
            name,
            transport,
            output: Output {
                pending_lf: AtomicBool::new(false),
            },
        }
    }

    /// # Returns
    /// The stable terminal name without waiting for any transfer or allocating.
    pub(crate) fn name(&self) -> &CStr {
        self.name
    }
}

impl Output {
    /// Deliver one serialized batch. A partially transmitted LF stays at
    /// the queue head until the transport accepts the second byte of CRLF.
    /// # Arguments
    /// * `bytes` - Queued text, including any previously unconsumed suffix.
    /// * `emit` - Bounded transport operation; false stops this batch.
    /// # Returns
    /// Source bytes consumed, not wire bytes. No allocation or sleeping;
    /// at most two attempts per byte. The caller serializes pumps.
    pub(crate) fn transmit(&self, bytes: &[u8], mut emit: impl FnMut(u8) -> bool) -> usize {
        let mut pending = self.pending_lf.load(Ordering::Relaxed);
        let mut consumed = 0;
        for &byte in bytes {
            if byte == b'\n' && !pending {
                if !emit(b'\r') {
                    break;
                }
                pending = true;
            }
            if !emit(byte) {
                break;
            }
            pending = false;
            consumed += 1;
        }
        self.pending_lf.store(pending, Ordering::Relaxed);
        consumed
    }

    /// Discard the cursor when the sole pump discards the associated queue.
    /// # Returns
    /// Nothing. IRQ-safe, allocation-free and nonblocking.
    pub(crate) fn discard(&self) {
        self.pending_lf.store(false, Ordering::Relaxed);
    }
}

impl Device for &'static Terminal {
    fn terminal(&self) -> Option<&Terminal> {
        Some(self)
    }

    fn open(self: Arc<Self>, access: Access, _: bool) -> Result<Box<dyn DeviceFile>, Errno> {
        Ok(Box::new(Arc::new(Open {
            terminal: *self,
            access,
        })))
    }
}

struct Open {
    terminal: &'static Terminal,
    access: Access,
}

impl Readiness for Open {
    fn events(&self) -> i16 {
        let events = self.terminal.transport.events();
        match self.access {
            Access::Read => events & !OUT,
            Access::Write => events & !IN,
            Access::ReadWrite => events,
        }
    }

    fn sources<'a>(&'a self, interest: i16, set: &mut WaitSet<'a>) -> Result<(), TryReserveError> {
        self.terminal.transport.sources(interest, set)
    }
}

impl DeviceFile for Arc<Open> {
    fn readiness(&self) -> Option<Arc<dyn Readiness>> {
        Some(self.clone())
    }

    fn transfer_limit(&self, write: bool) -> Option<usize> {
        Some(if write {
            self.terminal.transport.write_limit()
        } else {
            INPUT_CAPACITY
        })
    }

    fn read(&mut self, _: u64, out: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        self.terminal.transport.read(out, nonblock)
    }

    fn write(&mut self, _: u64, bytes: &[u8], nonblock: bool) -> Result<usize, Errno> {
        self.terminal
            .transport
            .write(bytes, &self.terminal.output, nonblock)
    }

    fn sync(&mut self) -> Result<(), Errno> {
        Err(errno::EINVAL)
    }
}
