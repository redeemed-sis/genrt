//! Restartable EL0 VFS calls; no borrowed syscall frame survives a wait.

use super::{
    backend::{Kind, NAME_MAX, OpenFlags, Operation, Reply},
    fd::Open,
    io::{Descriptor, IoTransaction},
    mounts::MountCall,
    read::ReadFile,
    vfs::{Location, Mutation, MutationKind, Namespace, Resolver, namespace},
};
use crate::{
    arch::{ActiveContext, SyscallRequest},
    console::OpenRaw,
    errno::{self, Errno},
    memory::user,
    process,
    sched::{self, CommitResult, WaitCause, WaitToken},
    sync::task::TaskWindow,
    syscall::*,
};
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::task::Poll;

const DIRENT_BUFFER_BYTES: usize = (19 + NAME_MAX + 1).next_multiple_of(8);

#[cfg(test)]
mod tests;

enum Work {
    Open(Box<Open>),
    RawOpen(OpenRaw),
    Io(IoTransaction),
    Resolve(Box<Resolver>),
    Exec(Box<Exec>),
    Mount(Box<MountCall>),
    Mutation(Box<Mutation>),
}

struct Exec {
    open: Option<Open>,
    reader: Option<ReadFile>,
    args: Option<process::ExecArgs>,
}

impl Exec {
    fn new(cwd: Location, path: &[u8]) -> Result<Self, Errno> {
        Ok(Self {
            open: Some(Open::new(
                cwd,
                path,
                OpenFlags {
                    read: true,
                    ..OpenFlags::default()
                },
            )?),
            reader: None,
            args: None,
        })
    }

    fn poll(
        &mut self,
        namespace: &Namespace,
        wake: Option<WaitToken>,
        argv_ptr: usize,
        envp_ptr: usize,
    ) -> Poll<Result<(Vec<u8>, process::ExecArgs), Errno>> {
        if let Some(open) = &mut self.open {
            let description = match open.poll(namespace, wake) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => result?,
            };
            if description.location().node().kind == Kind::Directory {
                return Poll::Ready(Err(errno::EACCES));
            }
            // Capture user inputs once before metadata or payload can wait.
            self.args = Some(process::copy_exec_args_from_user(
                description.location().path(),
                argv_ptr,
                envp_ptr,
            )?);
            self.reader = Some(ReadFile::new(description)?);
            self.open.take();
        }
        let image = match self.reader.as_mut().unwrap().poll(wake) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(result) => result?,
        };
        Poll::Ready(Ok((image, self.args.take().unwrap())))
    }
}

/// Process-owned syscall restart state. Buffers, stages and OFD lease are owned.
pub(crate) struct PendingFileCall {
    request: SyscallRequest,
    work: Work,
    /// Exact wait token, retained even if commit consumed it early.
    pub(crate) waited: Option<WaitToken>,
    /// First-wins cause when commit consumed the exact completion early.
    pub(crate) early: Option<WaitCause>,
}

fn flags(raw: usize) -> Result<OpenFlags, Errno> {
    const O_CREAT: usize = 0o100;
    const O_EXCL: usize = 0o200;
    const ALLOWED: usize = 3 | O_CREAT | O_EXCL | 0o1000 | 0o2000 | 0o200000;
    if raw & !ALLOWED != 0 || raw & 3 == 3 || raw & O_EXCL != 0 && raw & O_CREAT == 0 {
        return Err(errno::EINVAL);
    }
    Ok(OpenFlags {
        read: raw & 3 != 1,
        write: raw & 3 != 0,
        create: raw & O_CREAT != 0,
        exclusive: raw & O_EXCL != 0,
        truncate: raw & 0o1000 != 0,
        append: raw & 0o2000 != 0,
        directory: raw & 0o200000 != 0,
    })
}

fn initialize(request: SyscallRequest) -> Result<PendingFileCall, Errno> {
    let work = match request.number() {
        SYS_UART_RAW_OPEN => {
            process::current_next_fd()?;
            Work::RawOpen(OpenRaw::begin(
                request.arg(0),
                request.arg(1),
                request.arg(2),
            )?)
        }
        SYS_MKDIR | SYS_UNLINK | SYS_RMDIR => {
            let path = user::copy_path_cstr_from_user(request.arg(0)).map_err(path_copy_errno)?;
            let operation = match request.number() {
                SYS_MKDIR => MutationKind::Mkdir,
                SYS_UNLINK => MutationKind::Unlink,
                _ => MutationKind::Rmdir,
            };
            Work::Mutation(Box::new(Mutation::new(
                process::current_cwd_dir()?,
                &path,
                operation,
            )?))
        }
        SYS_MOUNT => {
            if request.arg(3) > 1 || request.arg(4) != 0 {
                return Err(errno::EINVAL);
            }
            let source = user::copy_path_cstr_from_user(request.arg(0)).map_err(path_copy_errno)?;
            let target = user::copy_path_cstr_from_user(request.arg(1)).map_err(path_copy_errno)?;
            let fstype = user::copy_path_cstr_from_user(request.arg(2)).map_err(path_copy_errno)?;
            Work::Mount(Box::new(MountCall::new(
                &source,
                &target,
                &fstype,
                request.arg(3),
                request.arg(4),
            )?))
        }
        SYS_OPEN | SYS_CHDIR | SYS_EXECVE => {
            let open_flags = if request.number() == SYS_OPEN {
                let flags = flags(request.arg(1))?;
                // One user thread owns this table, so this slot stays free over
                // waits. No backend side effect may precede this capacity check.
                process::current_next_fd()?;
                Some(flags)
            } else {
                None
            };
            let path = user::copy_path_cstr_from_user(request.arg(0)).map_err(path_copy_errno)?;
            let cwd = process::current_cwd_dir()?;
            if request.number() == SYS_EXECVE {
                Work::Exec(Box::new(Exec::new(cwd, &path)?))
            } else if let Some(flags) = open_flags {
                Work::Open(Box::new(Open::new(cwd, &path, flags)?))
            } else {
                Work::Resolve(Box::new(Resolver::new(cwd, &path, false)?))
            }
        }
        SYS_LSEEK => {
            let description = process::current_fd(request.arg(0))?;
            let whence = request.arg(2);
            if whence > 2 {
                return Err(errno::EINVAL);
            }
            Work::Io(IoTransaction::new(
                description,
                Operation::Seek {
                    current: 0,
                    displacement: request.arg(1) as i64,
                    whence: whence as u8,
                },
                0,
            )?)
        }
        SYS_READ | SYS_WRITE | SYS_GETDENTS64 | SYS_FSYNC => {
            let count = if request.number() == SYS_FSYNC {
                0
            } else {
                request.arg(2)
            };
            if count > isize::MAX as usize {
                return Err(errno::EINVAL);
            }
            // A directory call emits one bounded record, not the caller's
            // complete buffer. Regular read/write lease the requested size.
            let count = if request.number() == SYS_GETDENTS64 {
                count.min(DIRENT_BUFFER_BYTES)
            } else {
                count
            };
            if request.number() == SYS_GETDENTS64 && count == 0 {
                return Err(errno::EINVAL);
            }
            let description = process::current_fd(request.arg(0))?;
            let operation = match request.number() {
                SYS_WRITE => Operation::Write {
                    offset: 0,
                    append: false,
                },
                SYS_READ => Operation::Read {
                    offset: 0,
                    limit: count,
                },
                SYS_FSYNC => Operation::Sync,
                _ => Operation::Readdir { offset: 0 },
            };
            let transaction = IoTransaction::new(description, operation, count)?;
            // VFS output validates the actual completed length before offset
            // commit. Consuming endpoints validate before submission below.
            Work::Io(transaction)
        }
        _ => return Err(errno::ENOSYS),
    };
    Ok(PendingFileCall {
        request,
        work,
        waited: None,
        early: None,
    })
}

fn poll(
    call: &mut PendingFileCall,
    context: &mut ActiveContext<'_>,
    token: WaitToken,
) -> Poll<Result<usize, Errno>> {
    let request = call.request;
    match &mut call.work {
        Work::RawOpen(open) => match open.poll(token) {
            Poll::Ready(result) => Poll::Ready(process::install_current_fd(&mut Some(result?))),
            Poll::Pending => Poll::Pending,
        },
        Work::Mutation(m) => m.poll(namespace()?, Some(token)).map_ok(|()| 0),
        Work::Mount(mount) => mount.poll(namespace()?, Some(token)).map_ok(|()| 0),
        Work::Open(open) => {
            let description = match open.poll(namespace()?, Some(token)) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => result?,
            };
            let mut description = Some(Arc::new(Descriptor::Vfs(description)));
            Poll::Ready(process::install_current_fd(&mut description))
        }
        Work::Resolve(resolver) => {
            let location = match resolver.poll(namespace()?, Some(token)) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => result?,
            };
            Poll::Ready(process::set_current_cwd(location).map(|()| 0))
        }
        Work::Exec(exec) => {
            let (image, args) =
                match exec.poll(namespace()?, Some(token), request.arg(1), request.arg(2)) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(result) => result?,
                };
            Poll::Ready(process::execve_current(context, &image, args).map(|()| 0))
        }
        Work::Io(transaction) => {
            if request.arg(2) == 0 && matches!(request.number(), SYS_READ | SYS_WRITE) {
                return Poll::Ready(Ok(0));
            }
            match transaction.prepare(Some(token), |buffer| {
                user::copy_from_user(buffer, request.arg(1)).map_err(copy_errno)
            }) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => result?,
            }
            if let Some(length) = transaction.consuming_read_len() {
                // Stream bytes cannot be rolled back like a VFS offset. Validate
                // before the endpoint consumes input, including after restart.
                user::validate_user_write_range(request.arg(1), length).map_err(copy_errno)?;
            }
            let reply = match transaction.poll(Some(token)) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => result?,
            };
            let count = match reply {
                Reply::Done if request.number() == SYS_FSYNC => 0,
                Reply::Position(position) if request.number() == SYS_LSEEK => {
                    // Negative syscall results encode errno, not offsets.
                    isize::try_from(position).map_err(|_| errno::EOVERFLOW)? as usize
                }
                _ if request.number() == SYS_LSEEK => return Poll::Ready(Err(errno::EIO)),
                Reply::Io { count, .. } => {
                    if request.number() == SYS_READ {
                        user::copy_to_user(request.arg(1), &transaction.buffer()[..count])
                            .map_err(copy_errno)?;
                    }
                    count
                }
                Reply::Entry(None) => return Poll::Ready(Ok(0)),
                Reply::Entry(Some(entry)) => {
                    if entry.name.is_empty()
                        || entry.name.len() > NAME_MAX
                        || entry.name.contains(&0)
                        || entry.name.contains(&b'/')
                    {
                        return Poll::Ready(Err(errno::EIO));
                    }
                    // A single record is a valid bounded partial directory read.
                    // It also keeps an unencodable record out of committed offsets.
                    let kind = if entry.node.kind == Kind::Directory {
                        4
                    } else {
                        8
                    };
                    let offset = i64::try_from(transaction.next_offset().ok_or(errno::EOVERFLOW)?)
                        .map_err(|_| errno::EOVERFLOW)?;
                    let length = encode_dirent64(
                        transaction.output_buffer(),
                        entry.node.id,
                        offset,
                        kind,
                        &entry.name,
                    )
                    .ok_or(errno::EINVAL)?;
                    user::copy_to_user(request.arg(1), &transaction.buffer()[..length])
                        .map_err(copy_errno)?;
                    length
                }
                _ => return Poll::Ready(Err(errno::EIO)),
            };
            transaction.commit();
            Poll::Ready(Ok(count))
        }
    }
}

/// Run/resume a VFS syscall, publishing retained ownership before scheduler commit.
/// # Arguments
/// * `context` - Exclusive live frame; never retained in a continuation.
/// * `request` - Decoded syscall, verified unchanged on restart.
/// # Returns
/// Nothing; result stored, new exec frame installed, or exact wait committed.
/// Finite callbacks/allocation/usercopy run in TaskWindow; commit runs outside it.
pub(crate) fn dispatch(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    let pending = process::take_file_call();
    let mut completed = None;
    let mut call = if let Some(mut call) = pending {
        assert_eq!(call.request, request, "vfs: restarted request changed");
        if let Some(token) = call.waited.take() {
            let cause = call.early.take().unwrap_or_else(|| {
                sched::finish_wait(token).expect("vfs: resumed without exact completion")
            });
            completed = Some((token, cause));
        }
        call
    } else {
        let _window = TaskWindow::enter();
        match initialize(request) {
            Ok(call) => call,
            Err(err) => {
                context.set_syscall_result(-err);
                return;
            }
        }
    };
    // A prepared wait must remain Running through commit or cancellation.
    // TaskWindow admits IRQs during poll but defers preemption until then.
    let _irq = crate::sync::LocalIrqGuard::save_and_disable();
    let prepared = sched::prepare_wait();
    let (result, pending) = {
        let _window = TaskWindow::enter();
        if let (Work::Io(transaction), Some((token, cause))) = (&mut call.work, completed) {
            transaction.resume(token, cause);
        }
        let result = poll(&mut call, context, prepared.token());
        if result.is_ready() {
            drop(call);
            (result, None)
        } else {
            (result, Some(call))
        }
    };
    match result {
        Poll::Ready(result) => {
            let _ = sched::cancel_wait(prepared);
            if request.number() != SYS_EXECVE || result.is_err() {
                context.set_syscall_result(errno::syscall_ret(result));
            }
        }
        Poll::Pending => {
            let mut call = pending.unwrap();
            call.waited = Some(prepared.token());
            process::store_file_call(call);
            context.restart_current_syscall();
            match sched::commit_wait(prepared) {
                CommitResult::Blocked(_) => {}
                CommitResult::Early(cause) => process::early_file_call(cause),
                CommitResult::Stale => panic!("vfs: pending wait became stale"),
            }
        }
    }
}

fn copy_errno(error: user::UserCopyError) -> Errno {
    match error {
        user::UserCopyError::OutOfMemory => errno::ENOMEM,
        _ => errno::EFAULT,
    }
}

fn path_copy_errno(error: user::UserCopyError) -> Errno {
    match error {
        user::UserCopyError::Empty => errno::ENOENT,
        user::UserCopyError::NameTooLong => errno::ENAMETOOLONG,
        _ => copy_errno(error),
    }
}
