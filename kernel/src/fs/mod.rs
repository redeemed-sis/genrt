pub mod backend;
pub(crate) mod call;
mod devfs;
mod dirent;
mod fat;
pub mod fd;
pub mod initramfs;
mod inode;
pub(crate) mod io;
mod mounts;
pub mod poll;
pub mod procfs;
pub mod ramfs;
pub(crate) mod read;
#[cfg(any(test, feature = "qemu-test-vfs"))]
pub(crate) mod testfs;
#[cfg(test)]
pub(crate) mod tests;
mod tmpfs;
pub mod vfs;

/// Mount devfs and procfs on the initramfs root and register devices in the init task.
/// Discovery runs with IRQs enabled outside shared locks. No
/// disk filesystem construction or mount configuration parsing occurs here.
/// # Returns
/// Success with initramfs, devfs and procfs (plus feature-gated test fixtures).
/// # Errors
/// Returns root/device-registry errors or `EBUSY` on duplicate publication.
/// A UART is required, disks are optional.
pub(crate) fn initialize_namespace() -> Result<(), crate::errno::Errno> {
    use crate::errno;
    unsafe extern "C" {
        fn arch_storage_init() -> i32;
    }
    let mut namespace = vfs::Namespace::new(ramfs::root_backend().ok_or(errno::EINVAL)?)?;
    let registry = crate::device::initialize()?;
    crate::console::register(&registry)?;
    namespace.mount_system(
        b"/dev",
        alloc::sync::Arc::new(devfs::DevFs(registry)),
        b"devfs",
        b"devfs",
    )?;
    procfs::initialize(&mut namespace)?;
    // SAFETY: called once in ordinary initialization task context, after the
    // allocator, runtime mappings, CPU registry and local IRQ setup are live.
    match unsafe { arch_storage_init() } {
        n if n < 0 => return Err(errno::EIO),
        0 => crate::info!("storage: no disks detected"),
        _ => {}
    }
    #[cfg(feature = "qemu-test-vfs")]
    testfs::install(&mut namespace)?;
    namespace.publish()
}

/// Translate transport failures without exposing architecture details to VFS.
/// # Arguments
/// * `error` - Block operation failure.
/// # Returns
/// Stable positive errno; no allocation, I/O, locks or IRQ changes.
fn block_errno(error: crate::block::BlockError) -> crate::errno::Errno {
    use crate::{block::BlockError, errno};
    match error {
        BlockError::ReadOnly => errno::EROFS,
        BlockError::Unsupported => errno::ENOTSUP,
        BlockError::Timeout => errno::ETIMEDOUT,
        BlockError::OutOfBounds | BlockError::InvalidBuffer | BlockError::TransferTooLarge => {
            errno::EINVAL
        }
        _ => errno::EIO,
    }
}
