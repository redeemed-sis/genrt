use alloc::vec::Vec;

use cpio_reader::Mode;

use crate::memory::vm;

use super::backend::{Attributes, FileTime};
use super::ramfs::{self, MountedRamfs, RamFile};

const NEWC_MAGIC: &[u8] = b"070701";
const TRAILER_NAME: &[u8] = b"TRAILER!!!";
const MODE_TYPE_MASK: u32 = 0o170_000;
const MODE_DIRECTORY: u32 = 0o040_000;
const MODE_REGULAR_FILE: u32 = 0o100_000;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum InitramfsError {
    Parse,
    UnsupportedFormat,
    InvalidPath,
    DuplicatePath,
    UnsupportedFileType,
    MissingInit,
    OutOfMemory,
    AlreadyMounted,
}

pub fn mount_from_loader_region() -> Result<(), InitramfsError> {
    let range = vm::initramfs_load_range();
    let size = range.end - range.start;
    let image_va = vm::phys_to_virt(range.start);
    crate::debug!(
        "initramfs: pa={:#018x}, loader region {} bytes",
        range.start,
        size
    );

    // SAFETY: the platform reserves `initramfs_load_range()` for the QEMU
    // loader payload. The region is permanently excluded from the frame
    // allocator because file data slices borrow directly from this image.
    let image = unsafe { core::slice::from_raw_parts(image_va as *const u8, size) };
    mount_from_cpio_newc(image)
}

pub fn mount_from_cpio_newc(image: &'static [u8]) -> Result<(), InitramfsError> {
    ramfs::mount(parse_newc(image)?).map_err(mount_index_error)?;
    let (file_count, dir_count) = ramfs::counts();
    // The QEMU loader reservation may be larger than the archive.
    crate::info!(
        "initramfs: {file_count} files, {dir_count} directories, {} KiB of data",
        (0..file_count)
            .filter_map(ramfs::data)
            .map(<[u8]>::len)
            .sum::<usize>()
            .div_ceil(1024)
    );
    Ok(())
}

fn parse_newc(image: &'static [u8]) -> Result<MountedRamfs, InitramfsError> {
    validate_newc_image(image)?;

    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut entries = 0usize;

    for entry in cpio_reader::iter_files(image) {
        entries += 1;
        let path = canonical_archive_path(entry.name())?;
        if path_exists(&files, &dirs, &path) {
            return Err(InitramfsError::DuplicatePath);
        }

        let attrs = Attributes {
            permissions: entry.mode().bits() & 0o7777,
            uid: entry.uid(),
            gid: entry.gid(),
            links: entry.nlink(),
            accessed: FileTime::whole(0),
            modified: FileTime::whole(entry.mtime() as i64), // newc: unsigned 32-bit seconds.
        };
        match file_type(entry.mode()) {
            MODE_REGULAR_FILE => {
                if attrs.links > 1 {
                    return Err(InitramfsError::UnsupportedFileType);
                }
                files
                    .try_reserve_exact(1)
                    .map_err(|_| InitramfsError::OutOfMemory)?;
                files.push(RamFile {
                    attrs,
                    path,
                    data: entry.file(),
                });
            }
            MODE_DIRECTORY => {
                dirs.try_reserve_exact(1)
                    .map_err(|_| InitramfsError::OutOfMemory)?;
                dirs.push((path, attrs));
            }
            _ => return Err(InitramfsError::UnsupportedFileType),
        }
    }

    if entries == 0 {
        return Err(InitramfsError::Parse);
    }
    if !files.iter().any(|file| file.path.as_slice() == b"/init") {
        return Err(InitramfsError::MissingInit);
    }

    // Prebuilt archives may predate the mandatory mountpoints. Synthesize
    // only directories; the ramfs index still rejects conflicting files.
    for name in ["dev", "proc"] {
        let mount = canonical_archive_path(name)?;
        if !dirs.iter().any(|(path, _)| path == &mount) {
            dirs.try_reserve(1)
                .map_err(|_| InitramfsError::OutOfMemory)?;
            dirs.push((mount, Attributes::synthetic(0o755)));
        }
    }
    MountedRamfs::new(files, dirs).map_err(mount_index_error)
}

pub fn init_file() -> Result<&'static [u8], InitramfsError> {
    ramfs::data_by_path(b"/init").ok_or(InitramfsError::MissingInit)
}

fn validate_newc_image(image: &[u8]) -> Result<(), InitramfsError> {
    if !image.starts_with(NEWC_MAGIC) {
        return Err(InitramfsError::UnsupportedFormat);
    }
    if !contains_subslice(image, TRAILER_NAME) {
        return Err(InitramfsError::Parse);
    }
    Ok(())
}

fn canonical_archive_path(name: &str) -> Result<Vec<u8>, InitramfsError> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes[0] == b'/' {
        return Err(InitramfsError::InvalidPath);
    }

    let mut out = Vec::new();
    out.try_reserve_exact(bytes.len() + 1)
        .map_err(|_| InitramfsError::OutOfMemory)?;
    out.push(b'/');

    let mut component_start = 0usize;
    let mut cursor = 0usize;
    while cursor <= bytes.len() {
        if cursor == bytes.len() || bytes[cursor] == b'/' {
            let component = &bytes[component_start..cursor];
            if component.is_empty() || component == b"." || component == b".." {
                return Err(InitramfsError::InvalidPath);
            }
            out.extend_from_slice(component);
            if cursor != bytes.len() {
                out.push(b'/');
            }
            component_start = cursor + 1;
        }
        cursor += 1;
    }

    Ok(out)
}

fn path_exists(files: &[RamFile], dirs: &[(Vec<u8>, Attributes)], path: &[u8]) -> bool {
    files.iter().any(|file| file.path.as_slice() == path)
        || dirs.iter().any(|(dir, _)| dir.as_slice() == path)
}

fn file_type(mode: Mode) -> u32 {
    mode.bits() & MODE_TYPE_MASK
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn mount_index_error(err: ramfs::MountError) -> InitramfsError {
    match err {
        ramfs::MountError::AlreadyMounted => InitramfsError::AlreadyMounted,
        ramfs::MountError::DuplicatePath => InitramfsError::DuplicatePath,
        ramfs::MountError::InvalidPath => InitramfsError::InvalidPath,
        ramfs::MountError::OutOfMemory => InitramfsError::OutOfMemory,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{errno, fs::vfs::Namespace};
    use alloc::sync::Arc;

    fn newc_with_tool(tool_links: usize) -> &'static [u8] {
        let mut archive = Vec::new();
        for (ino, (name, mode, links, data)) in [
            ("init", 0o100755, 1, "elf"),
            ("bin/tool", 0o100751, tool_links, "data"),
            ("private", 0o040750, 2, ""),
            ("private/file", 0o100644, 1, "secret"),
            ("private/sub", 0o040755, 2, ""),
            ("TRAILER!!!", 0, 1, ""),
        ]
        .into_iter()
        .enumerate()
        {
            archive.extend_from_slice(b"070701");
            for value in [
                ino,
                mode,
                11,
                12,
                links,
                12345,
                data.len(),
                0,
                0,
                0,
                0,
                name.len() + 1,
                0,
            ] {
                archive.extend_from_slice(alloc::format!("{value:08x}").as_bytes());
            }
            archive.extend_from_slice(name.as_bytes());
            archive.push(0);
            archive.resize(archive.len().next_multiple_of(4), 0);
            archive.extend_from_slice(data.as_bytes());
            archive.resize(archive.len().next_multiple_of(4), 0);
        }
        archive.leak()
    }

    #[test]
    fn newc_rejects_hard_linked_regular_files() {
        assert!(matches!(
            parse_newc(newc_with_tool(2)),
            Err(InitramfsError::UnsupportedFileType)
        ));
    }

    #[test]
    fn newc_keeps_attributes_and_search_permissions_on_explicit_parents() {
        let ns = Namespace::new(Arc::new(parse_newc(newc_with_tool(1)).unwrap())).unwrap();
        let query = |path: &[u8]| ns.resolve_query(ns.root(), path)?.stat();
        let file = query(b"bin/tool").unwrap();
        assert_eq!(file.size, 4);
        assert_eq!(
            file.attrs,
            Attributes {
                permissions: 0o751,
                uid: 11,
                gid: 12,
                links: 1,
                modified: FileTime::whole(12345),
                accessed: FileTime::whole(0),
            }
        );
        assert_eq!(file.check_access(1), Ok(()));
        assert_eq!(file.check_access(5), Err(errno::EACCES));
        assert_eq!(file.check_access(2), Err(errno::EROFS));
        assert_eq!(query(b"/bin").unwrap().attrs, Attributes::synthetic(0o755));
        assert_eq!(
            query(b"/dev").unwrap().node.kind,
            crate::fs::backend::Kind::Directory
        );
        let private = query(b"private").unwrap();
        assert_eq!(private.attrs.permissions, 0o750);
        assert_eq!(private.attrs.links, 2);
        for path in ["private/file", "private/..", "private/"] {
            assert_eq!(query(path.as_bytes()), Err(errno::EACCES));
            assert_eq!(ns.realpath(ns.root(), path.as_bytes()), Err(errno::EACCES));
        }
        let sub = ns
            .resolve(ns.root(), b"private/sub", Default::default())
            .unwrap();
        assert_eq!(ns.realpath(sub, b"."), Err(errno::EACCES));
    }
}
