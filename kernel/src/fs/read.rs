//! Owned fixed-length file capture through ordinary OFD transactions.

use super::{
    backend::{IO_CAPACITY, Kind, Operation, Reply},
    fd::{OpenDescription, Transaction},
};
use crate::{
    errno::{self, Errno},
    sched::WaitToken,
};
use alloc::{sync::Arc, vec::Vec};
use core::task::Poll;

/// Capture one observed file length, retaining its lease and progress over waits.
/// The result owns its bytes but is not an atomic snapshot of concurrent writes.
pub(crate) struct ReadFile {
    transaction: Option<Transaction>,
    description: Arc<OpenDescription>,
    length: Option<usize>,
    image: Vec<u8>,
}

impl ReadFile {
    /// Prepare metadata capture without allocating or installing an FD slot.
    /// # Arguments
    /// * `description` - Fresh read-only regular-file OFD at offset zero, not
    ///   shared with other I/O for the duration of this capture.
    /// # Returns
    /// Owned reader; no callbacks, locks or scheduler handoff occur here.
    /// # Errors
    /// `EISDIR` for a directory; propagates transaction validation errors.
    pub(crate) fn new(description: Arc<OpenDescription>) -> Result<Self, Errno> {
        if description.location().node().kind != Kind::File {
            return Err(errno::EISDIR);
        }
        let transaction = Transaction::new(description.clone(), Operation::Stat, 0)?;
        Ok(Self {
            transaction: Some(transaction),
            description,
            length: None,
            image: Vec::new(),
        })
    }

    /// Capture metadata once, then read exactly that length in reusable chunks.
    /// Call and destroy this reader in ordinary task context outside owner locks.
    /// Allocation and backend work may occur; no live frame is retained. Drop
    /// cancels any active transaction before releasing the final OFD reference.
    /// # Arguments
    /// * `wake` - Exact wait token for pending metadata or read operations.
    /// # Returns
    /// `Pending` with the same transaction retained, or `Ready` with owned bytes
    /// (empty for a zero-sized file). Do not poll again after `Ready`.
    /// # Errors
    /// Backend/lease errors, `ENOMEM` on fallible image reservation, `EOVERFLOW`
    /// for lengths beyond `usize`/`isize::MAX`, or `EIO` for malformed metadata,
    /// read replies, positions, counts, or EOF before the observed length.
    pub(crate) fn poll(&mut self, wake: Option<WaitToken>) -> Poll<Result<Vec<u8>, Errno>> {
        let result = self.poll_inner(wake);
        if result.is_ready() {
            self.transaction.take();
        }
        result
    }

    fn poll_inner(&mut self, wake: Option<WaitToken>) -> Poll<Result<Vec<u8>, Errno>> {
        if self.length.is_none() {
            let reply = match self.transaction.as_mut().unwrap().poll(wake) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => result?,
            };
            let Reply::Stat(stat) = reply else {
                return Poll::Ready(Err(errno::EIO));
            };
            if stat.node != self.description.location().node() {
                return Poll::Ready(Err(errno::EIO));
            }
            let length = usize::try_from(stat.size)
                .ok()
                .filter(|length| *length <= isize::MAX as usize)
                .ok_or(errno::EOVERFLOW)?;
            self.transaction.take();
            self.image
                .try_reserve_exact(length)
                .map_err(|_| errno::ENOMEM)?;
            self.length = Some(length);
        }
        let length = self.length.unwrap();
        while self.image.len() < length {
            let chunk = (length - self.image.len()).min(IO_CAPACITY);
            if self.transaction.is_none() {
                self.transaction = Some(Transaction::new(
                    self.description.clone(),
                    Operation::Read {
                        offset: 0,
                        limit: chunk,
                    },
                    chunk,
                )?);
            }
            let transaction = self.transaction.as_mut().unwrap();
            let reply = match transaction.poll(wake) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => result?,
            };
            let Reply::Io { count, next } = reply else {
                return Poll::Ready(Err(errno::EIO));
            };
            if count == 0 || count > chunk || next != (self.image.len() + count) as u64 {
                return Poll::Ready(Err(errno::EIO));
            }
            self.image.extend_from_slice(&transaction.buffer()[..count]);
            transaction.commit();
            self.transaction.take();
        }
        Poll::Ready(Ok(core::mem::take(&mut self.image)))
    }
}
