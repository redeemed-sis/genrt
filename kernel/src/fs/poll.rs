//! Level readiness is independent of the exclusive I/O lease. A description
//! pins the observation handle and its queues even while a transfer sleeps.

use super::{fd::MAX_FDS, io::Descriptor};
use crate::{
    errno::{self, Errno},
    memory::user,
    process,
    sync::{WaitSet, preempt::PreemptGuard},
    time,
};
use alloc::{collections::TryReserveError, sync::Arc};

/// Input can be read without waiting.
pub const IN: i16 = 0x01;
/// Space is available for output.
pub const OUT: i16 = 0x04;
/// Object error, reported irrespective of interest.
pub const ERR: i16 = 0x08;
/// Peer disconnected, possibly with input left to drain.
pub const HUP: i16 = 0x10;
const NVAL: i16 = 0x20;
const IO: i16 = IN | OUT;

/// Stable observation side of a pollable session. Publish state before
/// waking its queues, including for errors and hangups.
pub trait Readiness: Send + Sync {
    /// Observe synchronized levels without consuming or reserving anything.
    /// # Returns
    /// Current IN/OUT/ERR/HUP bits. Bounded and allocation-free; must not
    /// sleep or enter the scheduler, including when called with IRQs masked.
    fn events(&self) -> i16;

    /// Describe stable sources before waiting. No live registration yet.
    /// # Arguments
    /// * `interest` - Requested directions plus unconditional ERR and HUP.
    /// * `set` - Task-owned storage; may allocate. Do not hold owner locks.
    /// # Returns
    /// Success once all sources that can change these levels are included.
    /// # Errors
    /// Reservation failure aborts preparation without subscribing.
    fn sources<'a>(&'a self, interest: i16, set: &mut WaitSet<'a>) -> Result<(), TryReserveError>;
}

const RECORD_SIZE: usize = 8;
type Record = [u8; RECORD_SIZE];

fn interest(entry: &Record) -> i16 {
    (i16::from_ne_bytes([entry[4], entry[5]]) & IO) | ERR | HUP
}

#[derive(Default)]
struct Watch {
    pin: Option<Arc<Descriptor>>,
    // First entry observing this same handle. Fixed responses name themselves.
    origin: usize,
    fixed: i16,
}

impl Watch {
    fn source(&self) -> Option<&Arc<dyn Readiness>> {
        match self.pin.as_deref()? {
            Descriptor::Vfs(file) => file.readiness.as_ref(),
            Descriptor::Endpoint(_) => None,
        }
    }

    fn new(pin: Option<Arc<Descriptor>>, ignored: bool, previous: &[Self]) -> Self {
        let mut origin = previous.len();
        let fixed = match pin.as_deref() {
            None if ignored => 0,
            None => NVAL,
            Some(Descriptor::Vfs(file)) => match &file.readiness {
                None => IO,
                Some(handle) => {
                    if let Some(first) = previous
                        .iter()
                        .position(|w| w.source().is_some_and(|s| Arc::ptr_eq(s, handle)))
                    {
                        origin = first;
                    }
                    0
                }
            },
            // Legacy endpoints have no readiness contract.
            Some(Descriptor::Endpoint(_)) => ERR,
        };
        Self { pin, origin, fixed }
    }
}

fn scan(entries: &mut [Record], watches: &[Watch]) -> usize {
    let mut levels = [0; MAX_FDS];
    let mut count = 0;
    for (i, entry) in entries.iter_mut().enumerate() {
        let origin = watches[i].origin;
        if origin == i {
            levels[i] = watches[i].source().map_or(watches[i].fixed, |s| s.events());
        }
        let result = levels[origin] & (interest(entry) | NVAL);
        entry[6..].copy_from_slice(&result.to_ne_bytes());
        count += usize::from(result != 0);
    }
    count
}

// Keep the fixed ABI scratch and pinned references off unrelated syscall frames.
#[inline(never)]
pub(super) fn poll(ptr: usize, nfds: usize, timeout: usize) -> Result<usize, Errno> {
    if nfds > MAX_FDS {
        return Err(errno::EINVAL);
    }
    let ms = i32::try_from(timeout as isize).map_err(|_| errno::EINVAL)?;
    let deadline = if ms > 0 {
        let ticks =
            time::monotonic_duration_to_counts(ms as u64 / 1000, (ms as u32 % 1000) * 1_000_000)
                .map_err(|_| errno::EOVERFLOW)?;
        Some(
            time::now_counter()
                .checked_add(ticks)
                .ok_or(errno::EOVERFLOW)?,
        )
    } else {
        None
    };

    let mut storage = [[0; RECORD_SIZE]; MAX_FDS];
    let entries = &mut storage[..nfds];
    if nfds != 0 {
        let _copy = PreemptGuard::enter();
        let bytes = entries.as_flattened_mut();
        user::validate_user_write_range(ptr, bytes.len()).map_err(|_| errno::EFAULT)?;
        user::copy_from_user(bytes, ptr).map_err(|_| errno::EFAULT)?;
    }
    let mut pins: [Watch; MAX_FDS] = core::array::from_fn(|_| Watch::default());
    let watches = &mut pins[..nfds];
    for (i, entry) in entries.iter().enumerate() {
        let fd = i32::from_ne_bytes(entry[..4].try_into().unwrap());
        let pin = usize::try_from(fd)
            .ok()
            .and_then(|fd| process::current_fd(fd).ok());
        watches[i] = Watch::new(pin, fd < 0, &watches[..i]);
    }

    let mut count = scan(entries, watches);
    if count == 0 && ms != 0 {
        let mut set = WaitSet::default();
        for (entry, watch) in entries.iter().zip(watches.iter()) {
            if let Some(source) = watch.source() {
                source
                    .sources(interest(entry), &mut set)
                    .map_err(|_| errno::ENOMEM)?;
            }
        }
        if !set.wait_until(deadline, || {
            count = scan(entries, watches);
            count != 0
        }) {
            // Publication can precede the deadline even when notification loses.
            count = scan(entries, watches);
        }
    }
    if nfds != 0 {
        let _copy = PreemptGuard::enter();
        user::copy_to_user(ptr, entries.as_flattened()).map_err(|_| errno::EFAULT)?;
    }
    Ok(count)
}
