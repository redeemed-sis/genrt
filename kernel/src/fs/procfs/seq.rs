//! An indexed formatter with one retained record and two small cursor values.
//! The OFD offset, not successful formatting, acknowledges a staged read.
use super::{Caller, File};
use crate::errno::{self, Errno};
use alloc::{boxed::Box, vec::Vec};
use core::fmt;

/// Build a rewindable sequential report from a stable, indexed source.
/// Reserves one record in task context. Reading does not allocate.
/// # Arguments
/// * `max_bytes` - Maximum encoded bytes in one record, not the whole report.
/// * `render` - Emit one nonempty record and return true, or false at EOF.
///   Capture a snapshot; retry after a copy fault may re-render a record.
/// # Returns
/// Private open state. Reads can split a record or span several records.
/// # Errors
/// Zero bound (`EINVAL`) or allocation failure (`ENOMEM`). During reads a
/// record exceeding its bound returns `EOVERFLOW`, never a truncated record.
pub fn sequential(
    max_bytes: usize,
    render: impl Fn(usize, &mut dyn fmt::Write) -> Result<bool, Errno> + Send + 'static,
) -> Result<Box<dyn File>, Errno> {
    if max_bytes == 0 {
        return Err(errno::EINVAL);
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(max_bytes)
        .map_err(|_| errno::ENOMEM)?;
    Ok(Box::new(Report {
        render,
        record: Record {
            bytes,
            max_bytes,
            overflow: false,
        },
        cached: None,
        committed: Cursor::default(),
        staged: None,
    }))
}

struct Record {
    bytes: Vec<u8>,
    max_bytes: usize,
    overflow: bool,
}

impl fmt::Write for Record {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if text.len() > self.max_bytes - self.bytes.len() {
            self.overflow = true;
            return Err(fmt::Error);
        }
        self.bytes.extend_from_slice(text.as_bytes());
        Ok(())
    }
}

#[derive(Default, Copy, Clone)]
struct Cursor {
    offset: u64,
    index: usize,
    within: usize,
}

struct Report<F> {
    render: F,
    record: Record,
    cached: Option<usize>,
    committed: Cursor,
    staged: Option<Cursor>,
}

impl<F> Report<F>
where
    F: Fn(usize, &mut dyn fmt::Write) -> Result<bool, Errno>,
{
    fn load(&mut self, index: usize) -> Result<(), Errno> {
        if self.cached == Some(index) {
            return Ok(());
        }
        self.cached = None;
        self.record.bytes.clear();
        self.record.overflow = false;
        let result = (self.render)(index, &mut self.record);
        if self.record.overflow {
            return Err(errno::EOVERFLOW);
        }
        let at_eof = !result?;
        if at_eof != self.record.bytes.is_empty() {
            return Err(errno::EIO);
        }
        self.cached = Some(index);
        Ok(())
    }
}

impl<F> File for Report<F>
where
    F: Fn(usize, &mut dyn fmt::Write) -> Result<bool, Errno> + Send + 'static,
{
    fn read(&mut self, _: Caller, offset: u64, out: &mut [u8]) -> Result<usize, Errno> {
        if let Some(next) = self.staged.take()
            && offset == next.offset
        {
            self.committed = next;
        }
        if offset != self.committed.offset {
            return Err(errno::ESPIPE);
        }
        let mut cursor = self.committed;
        let mut count = 0;
        while count < out.len() {
            self.load(cursor.index)?;
            if self.record.bytes.is_empty() {
                break;
            }
            let rest = self.record.bytes.get(cursor.within..).ok_or(errno::EIO)?;
            if rest.is_empty() {
                return Err(errno::EIO);
            }
            let n = rest.len().min(out.len() - count);
            out[count..count + n].copy_from_slice(&rest[..n]);
            count += n;
            if n == rest.len() {
                cursor.index += 1;
                cursor.within = 0;
            } else {
                cursor.within += n;
            }
        }
        cursor.offset = offset.checked_add(count as u64).ok_or(errno::EOVERFLOW)?;
        self.staged = Some(cursor);
        Ok(count)
    }

    fn rewind(&mut self, _: Caller) -> Result<(), Errno> {
        self.committed = Cursor::default();
        self.staged = None;
        Ok(())
    }
}
