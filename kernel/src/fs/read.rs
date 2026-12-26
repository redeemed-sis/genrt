//! Private executable capture through the same offset and staging contract as read.
use super::{
    backend::{IO_CAPACITY, Kind, Progress},
    fd::OpenDescription,
    io::{IoTransaction, Transfer},
};
use crate::errno::{self, Errno};
use alloc::vec::Vec;

/// Capture exactly the initially reported size. EOF before that point or a
/// mismatched node/position fails before the process image can be replaced.
pub(super) fn read_file(description: &OpenDescription) -> Result<Vec<u8>, Errno> {
    if description.location().node().kind != Kind::File {
        return Err(errno::EISDIR);
    }
    let stat = description.location().stat()?;
    let length = usize::try_from(stat.size)
        .ok()
        .filter(|n| *n <= isize::MAX as usize)
        .ok_or(errno::EOVERFLOW)?;
    let mut image = Vec::new();
    image.try_reserve_exact(length).map_err(|_| errno::ENOMEM)?;
    while image.len() < length {
        let chunk = (length - image.len()).min(IO_CAPACITY);
        let mut tx = IoTransaction::file(description, Transfer::Read, chunk)?;
        let Progress { count, next } = tx.execute()?;
        if count == 0 || count > chunk || next != (image.len() + count) as u64 {
            return Err(errno::EIO);
        }
        image.extend_from_slice(&tx.buffer()[..count]);
        tx.commit();
    }
    Ok(image)
}
