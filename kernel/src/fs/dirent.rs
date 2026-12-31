//! Native genrt_dirent64 encoding into the leased open description's buffer.
use super::backend::{Kind, NAME_MAX, Node, Progress};
use crate::device::DeviceKind;
use crate::errno::{self, Errno};

const NAME_OFFSET: usize = 19;
const ALIGN: usize = 8;
const DT_CHR: u8 = 2;
const DT_DIR: u8 = 4;
const DT_BLK: u8 = 6;
const DT_REG: u8 = 8;
const DT_LNK: u8 = 10;
const _: () = assert!((NAME_OFFSET + NAME_MAX + 1).next_multiple_of(ALIGN) <= u16::MAX as usize);

// Resolve identity lazily: even a non-fitting FAT entry must not need a
// backend identity. Only the complete prefix contributes to the staged cursor.
pub(super) fn batch<'a, T>(
    buffer: &mut [u8],
    offset: u64,
    entries: impl Iterator<Item = (&'a [u8], T)>,
    mut identify: impl FnMut(T) -> Result<Node, Errno>,
) -> Result<Progress, Errno> {
    if buffer.is_empty() {
        return Err(errno::EINVAL);
    }
    let mut next = i64::try_from(offset).map_err(|_| errno::EOVERFLOW)?;
    let mut count = 0;
    for (name, entry) in entries.skip(usize::try_from(offset).map_err(|_| errno::EOVERFLOW)?) {
        let result = (|| {
            // Valid FAT names can exceed the VFS byte limit when decoded to UTF-8.
            // Representation errors must not poison an otherwise healthy volume.
            if name.len() > NAME_MAX {
                return Err(errno::ENAMETOOLONG);
            }
            if name.is_empty() || name.contains(&0) || name.contains(&b'/') {
                return Err(errno::EINVAL);
            }
            // NAME_MAX and the compile-time bound above cover the entire record.
            let len = (NAME_OFFSET + name.len() + 1).next_multiple_of(ALIGN);
            let record = buffer[count..].get_mut(..len).ok_or(errno::EINVAL)?;
            let cookie = next.checked_add(1).ok_or(errno::EOVERFLOW)?;
            let node = identify(entry)?;
            record[..8].copy_from_slice(&node.id.to_ne_bytes());
            record[8..16].copy_from_slice(&cookie.to_ne_bytes());
            record[16..18].copy_from_slice(&(len as u16).to_ne_bytes());
            record[18] = match node.kind {
                Kind::Directory => DT_DIR,
                Kind::File => DT_REG,
                Kind::Symlink => DT_LNK,
                Kind::Device(DeviceKind::Character) => DT_CHR,
                Kind::Device(DeviceKind::Block) => DT_BLK,
            };
            let end = NAME_OFFSET + name.len();
            record[NAME_OFFSET..end].copy_from_slice(name);
            record[end..].fill(0);
            count += len;
            next = cookie;
            Ok(())
        })();
        if let Err(error) = result {
            if count == 0 {
                return Err(error);
            }
            break;
        }
    }
    Ok(Progress {
        count,
        next: next as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failing_identity_preserves_completed_prefix_and_reappears_on_retry() {
        let read = |buffer: &mut [u8], offset| {
            batch(
                buffer,
                offset,
                [(&b"a"[..], 1), (&b"b"[..], 2)].into_iter(),
                |id| {
                    if id == 2 {
                        Err(errno::ENOMEM)
                    } else {
                        Ok(Node {
                            id,
                            kind: Kind::File,
                        })
                    }
                },
            )
        };
        let mut buffer = [0xff; 64];
        assert!(matches!(
            read(&mut buffer, 0),
            Ok(Progress { count: 24, next: 1 })
        ));
        assert_eq!(&buffer[19..24], b"a\0\0\0\0");
        assert!(matches!(read(&mut buffer, 1), Err(errno::ENOMEM)));
    }
}
