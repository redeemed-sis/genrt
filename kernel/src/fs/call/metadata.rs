//! Metadata ABI (ADR-0099, ADR-0119). Encode into the verified public buffer
//! layout so an invalid destination fails usercopy, not a later EL0 store.
use super::{
    Kind, PreemptGuard, SyscallRequest, copy_errno, copy_path, errno, namespace, path_base,
    process, user,
};
use crate::{
    device::{DeviceId, DeviceKind},
    errno::Errno,
    fs::{
        backend::{FileTime, OpenFlags, SetAttr, Special, Stat, TimeUpdate},
        vfs::{Location, creation_mode},
    },
    syscall::{SYS_FACCESSAT, SYS_FCHMODAT, SYS_FCHOWNAT, SYS_FSTAT, SYS_UTIMENSAT},
};

const AT_SYMLINK_NOFOLLOW: usize = 0x100;
const AT_EACCESS: usize = 0x200;
const AT_FD: usize = 0x1000;
const UTIME_NOW: i64 = (1 << 30) - 1;
const UTIME_OMIT: i64 = (1 << 30) - 2;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;
const S_IFCHR: u32 = 0o020000;
const S_IFBLK: u32 = 0o060000;
const S_IFLNK: u32 = 0o120000;
const S_IFMT: u32 = 0o170000;
const S_IFIFO: u32 = 0o010000;
const S_IFSOCK: u32 = 0o140000;

pub(super) fn mknod(request: SyscallRequest) -> Result<usize, Errno> {
    let [fd, path, raw, device, ..] = *request.args();
    let raw = u32::try_from(raw).map_err(|_| errno::EINVAL)?;
    let kind = raw & S_IFMT;
    if raw & !(S_IFMT | 0o7777) != 0 || (device != 0 && !matches!(kind, S_IFCHR | S_IFBLK)) {
        return Err(errno::EINVAL);
    }
    let mode = creation_mode(raw as usize, process::current_umask(None)?);
    let path = copy_path(path)?;
    let base = path_base(fd as isize, &path)?;
    let entry = match kind {
        0 | S_IFREG => {
            // Exclusive regular creation needs neither a free FD nor an open.
            namespace()?.resolve(
                base,
                &path,
                OpenFlags {
                    create_mode: Some(mode),
                    exclusive: true,
                    ..OpenFlags::default()
                },
            )?;
            return Ok(0);
        }
        S_IFCHR | S_IFBLK => {
            let id = DeviceId {
                major: (device >> 32) as u32,
                minor: device as u32,
            };
            if id.major == 0 {
                return Err(errno::EINVAL);
            }
            let class = if kind == S_IFCHR {
                DeviceKind::Character
            } else {
                DeviceKind::Block
            };
            Special::Device(class, id, mode)
        }
        S_IFIFO | S_IFSOCK => Special::Unsupported,
        _ => return Err(errno::EINVAL),
    };
    namespace()?.create_special(base, &path, entry)?;
    Ok(0)
}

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
            Kind::Symlink => S_IFLNK,
            Kind::Device(DeviceKind::Character) => S_IFCHR,
            Kind::Device(DeviceKind::Block) => S_IFBLK,
        };
        let rdev = match (stat.node.kind, stat.rdev) {
            (Kind::Device(_), Some(id)) => u64::from(id.major) << 32 | u64::from(id.minor),
            (Kind::Directory | Kind::File | Kind::Symlink, None) => 0,
            _ => return Err(errno::EIO),
        };
        Ok(Self {
            device,
            rdev,
            inode: stat.node.id,
            mode: kind | (stat.attrs.permissions & 0o7777),
            links: stat.attrs.links.into(),
            uid: stat.attrs.uid,
            gid: stat.attrs.gid,
            size: stat.size.try_into().map_err(|_| errno::EOVERFLOW)?,
            block_size: stat.block_size.try_into().map_err(|_| errno::EOVERFLOW)?,
            blocks: stat.blocks.try_into().map_err(|_| errno::EOVERFLOW)?,
            accessed: [
                stat.attrs.accessed.seconds,
                stat.attrs.accessed.nanos.into(),
            ],
            modified: [
                stat.attrs.modified.seconds,
                stat.attrs.modified.nanos.into(),
            ],
            ..Self::default()
        })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: repr(C), all fields are initialized integers, both alignment
        // gaps are explicit reserved words and the fields total exactly 120 bytes.
        unsafe { core::slice::from_raw_parts(core::ptr::from_ref(self).cast(), size_of::<Self>()) }
    }
}

fn resolve(dirfd: usize, ptr: usize, flags: usize) -> Result<Location, Errno> {
    let path = copy_path(ptr)?;
    let base = path_base(dirfd as isize, &path)?;
    if flags & AT_SYMLINK_NOFOLLOW != 0 {
        namespace()?.resolve_nofollow(base, &path)
    } else {
        namespace()?.resolve_query(base, &path)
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
        let file = process::current_fd(request.arg(0))?;
        WireStat::file(file.location().device(), file.location().stat()?)?
    } else {
        let location = resolve(request.arg(0), request.arg(1), request.arg(3))?;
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

fn times(ptr: usize) -> Result<SetAttr, Errno> {
    let pair = if ptr == 0 {
        [[0, UTIME_NOW]; 2]
    } else {
        // Snapshot both timespecs before resolving a name or changing a field.
        let mut bytes = [0; 32];
        {
            let _copy = PreemptGuard::enter();
            user::copy_from_user(&mut bytes, ptr).map_err(copy_errno)?;
        }
        core::array::from_fn(|i| {
            core::array::from_fn(|j| {
                let start = (2 * i + j) * 8;
                i64::from_ne_bytes(bytes[start..start + 8].try_into().unwrap())
            })
        })
    };
    decode_times(pair)
}

fn decode_times(pair: [[i64; 2]; 2]) -> Result<SetAttr, Errno> {
    let decode = |[seconds, nanos]: [i64; 2]| match nanos {
        UTIME_NOW => Ok(TimeUpdate::Now),
        UTIME_OMIT => Ok(TimeUpdate::Omit),
        0..=999_999_999 => Ok(TimeUpdate::At(FileTime {
            seconds,
            nanos: nanos as u32,
        })),
        _ => Err(errno::EINVAL),
    };
    Ok(SetAttr::Times {
        accessed: decode(pair[0])?,
        modified: decode(pair[1])?,
    })
}

pub(super) fn update(request: SyscallRequest) -> Result<usize, Errno> {
    let [fd, path, arg, fourth, fifth, _] = *request.args();
    let flags = if request.number() == SYS_FCHOWNAT {
        fifth
    } else {
        fourth
    };
    if !matches!(flags, 0 | AT_SYMLINK_NOFOLLOW | AT_FD) || (flags == AT_FD && path != 0) {
        return Err(errno::EINVAL);
    }
    let id = |value| {
        let value = u32::try_from(value).map_err(|_| errno::EINVAL)?;
        Ok::<_, Errno>((value != u32::MAX).then_some(value))
    };
    let change = match request.number() {
        SYS_FCHMODAT => SetAttr::Mode(arg as u32 & 0o7777),
        SYS_FCHOWNAT => SetAttr::Owner {
            uid: id(arg)?,
            gid: id(fourth)?,
        },
        SYS_UTIMENSAT => times(arg)?,
        _ => return Err(errno::EINVAL),
    };
    let location = if flags == AT_FD {
        process::current_fd(fd)?.location().clone()
    } else {
        resolve(fd, path, flags)?
    };
    location.setattr(change)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::backend::Node;

    #[test]
    fn time_selectors_ignore_seconds_and_defer_the_clock_read() {
        assert_eq!(
            decode_times([[i64::MAX, UTIME_NOW], [-1, UTIME_OMIT]]),
            Ok(SetAttr::Times {
                accessed: TimeUpdate::Now,
                modified: TimeUpdate::Omit,
            }),
        );
        assert_eq!(
            decode_times([[0, UTIME_NOW], [0, 1_000_000_000]]),
            Err(errno::EINVAL)
        );
    }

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
