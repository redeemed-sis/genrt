use super::table::{current_process_id, table_mut};
use crate::{
    errno::{self, Errno},
    fs::{backend::Kind, fd::OpenDescription, vfs::Location},
};
use alloc::sync::Arc;

/// Clone current cwd under short table ownership, with no backend work.
/// # Returns
/// Pinned directory, without allocation or destruction.
/// # Errors
/// `EINVAL` if no current process/cwd exists.
pub(crate) fn current_cwd_dir() -> Result<Location, Errno> {
    let pid = current_process_id().ok_or(errno::EINVAL)?;
    table_mut()
        .slot(pid)
        .and_then(|s| s.process.resources.files.cwd.clone())
        .ok_or(errno::EINVAL)
}

/// Replace cwd by moving the old reference out before any destruction.
/// # Arguments
/// * `location` - Pinned directory selected by generic traversal.
/// # Returns
/// Success; final old reference drops after table ownership is released.
/// # Errors
/// `ENOTDIR` for files, `EINVAL` outside a process. Caller provides task window.
pub(crate) fn set_current_cwd(location: Location) -> Result<(), Errno> {
    if location.node().kind != Kind::Directory {
        return Err(errno::ENOTDIR);
    }
    let pid = current_process_id().ok_or(errno::EINVAL)?;
    let old = {
        let mut table = table_mut();
        table
            .slot_mut(pid)
            .ok_or(errno::EINVAL)?
            .process
            .resources
            .files
            .cwd
            .replace(location)
    };
    drop(old);
    Ok(())
}

/// Read or atomically replace the calling process's file creation mask.
/// # Arguments
/// * `set` - New mask (low nine bits only), or None to take a snapshot.
/// # Returns
/// Previous mask under short table ownership, without allocation or blocking.
/// # Errors
/// `EINVAL` outside a live process.
pub(crate) fn current_umask(set: Option<u32>) -> Result<u32, Errno> {
    let pid = current_process_id().ok_or(errno::EINVAL)?;
    let mut table = table_mut();
    let files = &mut table
        .slot_mut(pid)
        .ok_or(errno::EINVAL)?
        .process
        .resources
        .files;
    let old = files.umask;
    if let Some(mask) = set {
        files.umask = mask & 0o777;
    }
    Ok(old)
}

/// Check descriptor capacity and snapshot the mask before open may sleep.
/// # Returns
/// Creation mask under the same short lock as the allocation-free slot check.
/// The slot stays free across waits in the one-thread-per-process model.
/// # Errors
/// `EBADF` outside a process, `EMFILE` when full; allocation-free.
pub(crate) fn prepare_open() -> Result<u32, Errno> {
    let pid = current_process_id().ok_or(errno::EBADF)?;
    let table = table_mut();
    let files = &table.slot(pid).ok_or(errno::EBADF)?.process.resources.files;
    files.fds.next_free()?;
    Ok(files.umask)
}

/// Install a staged open description by bounded ownership transfer only.
/// # Arguments
/// * `description` - Taken only on success; caller drops failures outside locks.
/// * `cloexec` - Close this slot at successful image replacement.
/// # Returns
/// Lowest free descriptor, without callbacks or allocation.
/// # Errors
/// `EBADF` outside process, `EMFILE` for capacity.
pub(crate) fn install_current_fd(
    description: &mut Option<Arc<OpenDescription>>,
    cloexec: bool,
) -> Result<usize, Errno> {
    let pid = current_process_id().ok_or(errno::EBADF)?;
    table_mut()
        .slot_mut(pid)
        .ok_or(errno::EBADF)?
        .process
        .resources
        .files
        .fds
        .install_with_flags(description, cloexec)
}

/// Query or replace one process-local descriptor flag under table ownership.
/// # Arguments
/// * `fd` - Current process descriptor.
/// * `set` - New close-on-exec bit, or None for a query.
/// # Returns
/// Resulting bit; no allocation, blocking or callbacks.
/// # Errors
/// `EBADF` outside a process or for an invalid descriptor.
pub(crate) fn current_fd_cloexec(fd: usize, set: Option<bool>) -> Result<bool, Errno> {
    let pid = current_process_id().ok_or(errno::EBADF)?;
    table_mut()
        .slot_mut(pid)
        .ok_or(errno::EBADF)?
        .process
        .resources
        .files
        .fds
        .cloexec(fd, set)
}

/// Clone a shared descriptor without callbacks or allocation.
/// # Arguments
/// * `fd` - Current process descriptor, including stdio.
/// # Returns
/// Shared target reference; caller owns its destruction in task context.
/// # Errors
/// `EBADF` outside process or for invalid descriptors.
pub(crate) fn current_fd(fd: usize) -> Result<Arc<OpenDescription>, Errno> {
    let pid = current_process_id().ok_or(errno::EBADF)?;
    table_mut()
        .slot(pid)
        .ok_or(errno::EBADF)?
        .process
        .resources
        .files
        .fds
        .get(fd)
}

/// Remove an FD and release its reference after the process lock is gone.
/// # Arguments
/// * `fd` - Descriptor to close, including stdio.
/// # Returns
/// Success after finite backend release in the caller's task window.
/// # Errors
/// `EBADF` outside process or for invalid descriptors.
pub(crate) fn close_current_fd(fd: usize) -> Result<(), Errno> {
    let pid = current_process_id().ok_or(errno::EBADF)?;
    let removed = {
        table_mut()
            .slot_mut(pid)
            .ok_or(errno::EBADF)?
            .process
            .resources
            .files
            .fds
            .take(fd)?
    };
    drop(removed);
    Ok(())
}

/// Duplicate a current descriptor using only bounded reference transitions.
/// # Arguments
/// * `fd` - Existing source descriptor.
/// * `target` - Exact destination for dup2, or none for lowest-free dup.
/// # Returns
/// Destination number; replaced resources drop after releasing the process lock
/// in the caller's finite task window. No allocation or blocking.
/// # Errors
/// `EBADF` outside a process or for invalid descriptors, `EMFILE` for full dup.
pub(crate) fn dup_current_fd(fd: usize, target: Option<usize>) -> Result<usize, Errno> {
    let pid = current_process_id().ok_or(errno::EBADF)?;
    let (result, removed) = {
        let mut table = table_mut();
        let fds = &mut table
            .slot_mut(pid)
            .ok_or(errno::EBADF)?
            .process
            .resources
            .files
            .fds;
        if let Some(target) = target {
            (target, fds.dup2(fd, target)?)
        } else {
            (fds.dup(fd)?, None)
        }
    };
    drop(removed);
    Ok(result)
}
