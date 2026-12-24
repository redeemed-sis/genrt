//! Private executable capture through the same offset and staging contract as read.
use super::{
    backend::{IO_CAPACITY, Kind, Operation, Reply},
    fd::OpenDescription,
    io::IoTransaction,
};
use crate::errno::{self, Errno};
use alloc::vec::Vec;

/// Capture exactly the initially reported size. EOF before that point or a
/// mismatched node/position fails before the process image can be replaced.
pub(super) fn read_file(description: &OpenDescription) -> Result<Vec<u8>, Errno> {
    if description.location().node().kind != Kind::File {
        return Err(errno::EISDIR);
    }
    let stat = IoTransaction::file(description, Operation::Stat, 0)?.execute()?;
    let Reply::Stat(stat) = stat else {
        return Err(errno::EIO);
    };
    if stat.node != description.location().node() {
        return Err(errno::EIO);
    }
    let length = usize::try_from(stat.size)
        .ok()
        .filter(|n| *n <= isize::MAX as usize)
        .ok_or(errno::EOVERFLOW)?;
    let mut image = Vec::new();
    image.try_reserve_exact(length).map_err(|_| errno::ENOMEM)?;
    while image.len() < length {
        let chunk = (length - image.len()).min(IO_CAPACITY);
        let mut tx = IoTransaction::file(
            description,
            Operation::Read {
                offset: 0,
                limit: chunk,
            },
            chunk,
        )?;
        let Reply::Io { count, next } = tx.execute()? else {
            return Err(errno::EIO);
        };
        if count == 0 || count > chunk || next != (image.len() + count) as u64 {
            return Err(errno::EIO);
        }
        image.extend_from_slice(&tx.buffer()[..count]);
        tx.commit();
    }
    Ok(image)
}
