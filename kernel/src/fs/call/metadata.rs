//! Metadata ABI (ADR-0099). Encode directly into the verified public buffer
//! layout so an invalid destination fails usercopy, not a later EL0 store.
use super::{
    Descriptor, Kind, PreemptGuard, SyscallRequest, copy_errno, copy_path, errno, namespace,
    process, user,
};
use crate::{
    errno::Errno,
    fs::{backend::Stat, vfs::Location},
    syscall::{SYS_FACCESSAT, SYS_FSTAT},
};

const AT_FDCWD: isize = -100;
const AT_SYMLINK_NOFOLLOW: usize = 0x100;
const AT_EACCESS: usize = 0x200;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;
const S_IFCHR: u32 = 0o020000;

#[repr(C)]
#[derive(Default)]
struct WireStat {
    device: u64,
    inode: u64,
    mode: u32,
    reserved: u32,
    links: u64,
    uid: u32,
    gid: u32,
    rdev: u64,
    size: i64,
    block_size: i32,
    reserved2: u32,
    blocks: i64,
    accessed: [i64; 2],
    modified: [i64; 2],
    changed: [i64; 2],
}

const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    assert!(size_of::<WireStat>() == 120 && align_of::<WireStat>() == 8);
    assert!(offset_of!(WireStat, mode) == 16);
    assert!(offset_of!(WireStat, links) == 24);
    assert!(offset_of!(WireStat, rdev) == 40);
    assert!(offset_of!(WireStat, size) == 48);
    assert!(offset_of!(WireStat, blocks) == 64);
    assert!(offset_of!(WireStat, accessed) == 72);
    assert!(offset_of!(WireStat, changed) == 104);
};

impl WireStat {
    fn file(device: u64, stat: Stat) -> Result<Self, Errno> {
        let kind = match stat.node.kind {
            Kind::Directory => S_IFDIR,
            Kind::File => S_IFREG,
        };
        Ok(Self {
            device,
            inode: stat.node.id,
            mode: kind | (stat.attrs.permissions & 0o7777),
            links: stat.attrs.links.into(),
            uid: stat.attrs.uid,
            gid: stat.attrs.gid,
            size: stat.size.try_into().map_err(|_| errno::EOVERFLOW)?,
            block_size: stat.block_size.try_into().map_err(|_| errno::EOVERFLOW)?,
            blocks: stat.blocks.try_into().map_err(|_| errno::EOVERFLOW)?,
            accessed: [stat.attrs.accessed, 0],
            modified: [stat.attrs.modified, 0],
            ..Self::default()
        })
    }

    fn descriptor(descriptor: &Descriptor) -> Result<Self, Errno> {
        match descriptor {
            Descriptor::Vfs(file) => Self::file(file.location().device(), file.location().stat()?),
            // Both text and raw endpoints refer to the same physical UART.
            Descriptor::Endpoint(_) => Ok(Self {
                inode: 1,
                mode: S_IFCHR | 0o666,
                links: 1,
                rdev: 1,
                block_size: 1,
                ..Self::default()
            }),
        }
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: repr(C), all fields are initialized integers, both alignment
        // gaps are explicit reserved words and the fields total exactly 120 bytes.
        unsafe { core::slice::from_raw_parts(core::ptr::from_ref(self).cast(), size_of::<Self>()) }
    }
}

/// Snapshot the actual base, not its pathname. Absolute lookups never consult
/// the descriptor table, even when the caller supplied an invalid descriptor.
pub(super) fn path_base(dirfd: isize, path: &[u8]) -> Result<Location, Errno> {
    if path.starts_with(b"/") {
        return Ok(namespace()?.root());
    }
    if dirfd == AT_FDCWD {
        return process::current_cwd_dir();
    }
    let entry = process::current_fd(dirfd as usize)?;
    match &*entry {
        Descriptor::Vfs(file) if file.location().node().kind == Kind::Directory => {
            Ok(file.location().clone())
        }
        _ => Err(errno::ENOTDIR),
    }
}

pub(super) fn query(request: SyscallRequest) -> Result<usize, Errno> {
    let descriptor = request.number() == SYS_FSTAT;
    let access = request.number() == SYS_FACCESSAT;
    if !descriptor {
        let allowed = if access {
            AT_EACCESS
        } else {
            AT_SYMLINK_NOFOLLOW
        };
        if request.arg(3) & !allowed != 0 || (access && request.arg(2) & !7 != 0) {
            return Err(errno::EINVAL);
        }
    }
    let out = request.arg(if descriptor { 1 } else { 2 });
    if !access {
        let _copy = PreemptGuard::enter();
        user::validate_user_write_range(out, size_of::<WireStat>()).map_err(copy_errno)?;
    }
    let wire = if descriptor {
        WireStat::descriptor(&*process::current_fd(request.arg(0))?)?
    } else {
        let path = copy_path(request.arg(1))?;
        let base = path_base(request.arg(0) as isize, &path)?;
        let location = namespace()?.resolve_query(base, &path)?;
        let stat = location.stat()?;
        if access {
            stat.check_access(request.arg(2) as u32)?;
            return Ok(0);
        }
        WireStat::file(location.device(), stat)?
    };
    let _copy = PreemptGuard::enter();
    user::copy_to_user(out, wire.bytes()).map_err(copy_errno)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::backend::Node;

    #[test]
    fn wire_rejects_unrepresentable_sizes_and_initializes_reserved_fields() {
        let mut stat = Stat::generated(
            Node {
                id: 7,
                kind: Kind::File,
            },
            17,
        );
        let wire = WireStat::file(2, stat).unwrap();
        assert_eq!(&wire.bytes()[20..24], &[0; 4]);
        assert_eq!(&wire.bytes()[60..64], &[0; 4]);
        assert_eq!(&wire.bytes()[72..], &[0; 48]);
        stat.size = i64::MAX as u64 + 1;
        assert!(matches!(WireStat::file(2, stat), Err(errno::EOVERFLOW)));
    }
}
