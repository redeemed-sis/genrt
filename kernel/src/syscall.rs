use crate::{
    arch::{ActiveContext, SyscallRequest},
    errno, fs, identity,
    memory::user::{self, UserCopyError},
    power, process, sched, time,
};

pub const SYS_READ: usize = 0;
pub const SYS_WRITE: usize = 1;
pub const SYS_EXIT: usize = 2;
pub const SYS_CLOSE: usize = 4;
pub const SYS_FORK: usize = 5;
pub const SYS_EXECVE: usize = 6;
pub const SYS_WAITPID: usize = 7;
/// Read Linux-like `dirent64` records from a directory file descriptor.
pub const SYS_GETDENTS64: usize = 8;
/// Change the current user process working directory.
pub const SYS_CHDIR: usize = 9;
/// Copy the current user process canonical working directory to userspace.
pub const SYS_GETCWD: usize = 10;
/// Set the current process's one-shot child CPU affinity for `fork`.
pub const SYS_SCHED_SETFORKAFFINITY: usize = 11;
/// Return the immutable CPU affinity mask of one process.
pub const SYS_SCHED_GETAFFINITY: usize = 12;
/// Perform a Linux-shaped terminal system restart or power-off request.
pub const SYS_REBOOT: usize = 13;
/// Read the current value of a supported POSIX-like clock.
pub const SYS_CLOCK_GETTIME: usize = 14;
/// Read the effective resolution of a supported POSIX-like clock.
pub const SYS_CLOCK_GETRES: usize = 15;
/// Block until a relative or absolute POSIX-like clock deadline.
pub const SYS_CLOCK_NANOSLEEP: usize = 16;
/// Control an optional bounded wake profiling session.
pub const SYS_PROFILE_CONTROL: usize = 17;
/// Read a frozen optional wake profiling session.
pub const SYS_PROFILE_READ: usize = 18;
/// Persist a VFS description's data and filesystem metadata; 19 stays withdrawn.
pub const SYS_FSYNC: usize = 20;
/// Duplicate a descriptor into the lowest free slot, sharing state and offsets.
pub const SYS_DUP: usize = 21;
/// Atomically replace a descriptor with a shared reference to another.
pub const SYS_DUP2: usize = 22;
/// Attach a FAT32 partition at an existing absolute directory in the namespace.
pub const SYS_MOUNT: usize = 23;
/// Seek a regular file or rewind a directory to its first entry.
pub const SYS_LSEEK: usize = 27;
// 28 retired: raw UART access uses devfs.
/// Query or set the current image's absolute program break.
pub const SYS_BRK: usize = 29;
/// Read metadata from a pinned descriptor without advancing its position.
pub const SYS_FSTAT: usize = 30;
/// Query metadata relative to a directory descriptor or cwd.
pub const SYS_FSTATAT: usize = 31;
/// Check advisory access relative to a directory descriptor or cwd.
pub const SYS_FACCESSAT: usize = 32;
/// Open a pathname relative to a directory descriptor or cwd.
pub const SYS_OPENAT: usize = 33;
/// Create a directory relative to a directory descriptor or cwd.
pub const SYS_MKDIRAT: usize = 34;
/// Remove a file or empty directory relative to a directory descriptor or cwd.
pub const SYS_UNLINKAT: usize = 35;
/// Query or update slot-local close-on-exec or shared file status flags.
pub const SYS_FCNTL: usize = 36;
/// Move or replace a binding relative to two directory descriptors.
pub const SYS_RENAMEAT: usize = 37;
/// Set regular-file length by path.
pub const SYS_TRUNCATE: usize = 38;
/// Set regular-file length through a writable descriptor.
pub const SYS_FTRUNCATE: usize = 39;
/// Flush all writable volumes, returning the first error.
pub const SYS_SYNC: usize = 40;
/// Synchronize and detach an unused runtime mount by target path.
pub const SYS_UMOUNT: usize = 41;
/// Observe descriptor readiness, optionally waiting with a signed ms timeout.
pub const SYS_POLL: usize = 42;
/// Replace the process file creation mask and return its previous value.
pub const SYS_UMASK: usize = 43;
/// Read a snapshot of the five fixed-width system identity fields.
pub const SYS_UNAME: usize = 44;
/// Replace the global nodename from a length-delimited byte sequence.
pub const SYS_SETHOSTNAME: usize = 45;
/// Query runtime system configuration using a private genrt selector.
pub const SYS_SYSCONF: usize = 46;
/// Query mount-specific limits by pathname or pinned descriptor.
pub const SYS_PATHCONF: usize = 47;
/// Query terminal identity, optionally copying its canonical name.
pub const SYS_TTYNAME: usize = 48;
/// Copy the visible, absolute namespace path of an existing object.
pub const SYS_REALPATH: usize = 49;
/// Terminate only the calling process with an explicit abort cause.
pub const SYS_ABORT: usize = 50;
/// Set the shared Unix calendar clock from a normalized timespec.
pub const SYS_CLOCK_SETTIME: usize = 51;
/// Change permissions on a path or a pinned descriptor.
pub const SYS_FCHMODAT: usize = 52;
/// Request owner and group changes independently.
pub const SYS_FCHOWNAT: usize = 53;
/// Set access and modification times, including NOW and OMIT selectors.
pub const SYS_UTIMENSAT: usize = 54;
/// Create a new symbolic link without resolving its target.
pub const SYS_SYMLINKAT: usize = 55;
/// Read a symbolic link's unmodified target without appending a NUL.
pub const SYS_READLINKAT: usize = 56;
/// Create a regular or special entry without opening it.
pub const SYS_MKNODAT: usize = 57;
/// Install anonymous or shared file-backed user pages.
pub const SYS_MMAP: usize = 58;
/// Detach user mappings over a page interval.
pub const SYS_MUNMAP: usize = 59;
/// Park once while a mapped shared word still matches.
pub const SYS_FUTEX_WAIT: usize = 60;
/// Notify up to the supplied number of waiters on a shared word.
pub const SYS_FUTEX_WAKE: usize = 61;

// Picolibc <time.h> values are passed through unchanged.
const CLOCK_REALTIME: isize = 1;
const CLOCK_MONOTONIC: isize = 4;
const TIMER_ABSTIME: usize = 4;
const NANOSECONDS_PER_SECOND: i64 = 1_000_000_000;
const USER_TIMESPEC_FIELD_SIZE: usize = core::mem::size_of::<i64>();
const USER_TIMESPEC_SIZE: usize = USER_TIMESPEC_FIELD_SIZE * 2;

// Stable userspace ABI capacity, independent of bounded kernel CPU storage.
const USER_CPU_SET_BITS: usize = 1024;
const USER_CPU_SET_BYTES: usize = USER_CPU_SET_BITS / 8;
const _: () = assert!(USER_CPU_SET_BITS % 8 == 0);

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DispatchError {
    UnknownSyscall(usize),
}

/// Dispatch one architecture-decoded userspace syscall.
///
/// # Arguments
///
/// * `context` - Exclusive live frame for results, fork and exec.
///   Blocking leaves the frame on this thread's stack.
/// * `request` - Architecture-neutral syscall number and six arguments.
///
/// # Returns
///
/// Returns `Ok(())` after a known syscall is handled. Blocking or terminating
/// syscalls may transfer control through the scheduler before this function
/// can return normally.
///
/// # Errors
///
/// Returns [`DispatchError::UnknownSyscall`] with the unrecognized syscall
/// number without modifying `context` or performing a syscall operation.
///
/// Individual handlers may allocate, copy userspace memory, or block only in
/// synchronous thread/syscall context. Dispatch itself adds no allocation, and
/// IRQ entry never calls this API. Clock sleep takes a separate path so other
/// handlers' temporary buffers do not enlarge its stack frame.
pub fn dispatch(
    context: &mut ActiveContext<'_>,
    request: SyscallRequest,
) -> Result<(), DispatchError> {
    #[cfg(feature = "qemu-test-smp-boot")]
    crate::test_support::smp_boot::count_probe_entry(request.number());
    if request.number() == SYS_CLOCK_NANOSLEEP {
        sys_clock_nanosleep(context, request);
        return Ok(());
    }
    if matches!(request.number(), SYS_EXIT | SYS_ABORT) {
        #[cfg(feature = "qemu-test-smp-boot")]
        crate::test_support::smp_boot::gate_child_exit();
        process::process_exit_current(if request.number() == SYS_ABORT {
            process::ProcessExitStatus::Aborted
        } else {
            process::ProcessExitStatus::Exited(request.arg(0))
        });
    }
    let _irq = crate::sync::task::SyscallWindow::enter();
    dispatch_other(context, request)
}

// Keep filesystem and buffered-I/O stack storage out of the clock-sleep path.
#[inline(never)]
fn dispatch_other(
    context: &mut ActiveContext<'_>,
    request: SyscallRequest,
) -> Result<(), DispatchError> {
    let nr = request.number();
    match nr {
        SYS_READ => {
            sys_read(context, request);
            Ok(())
        }
        SYS_WRITE => {
            sys_write(context, request);
            Ok(())
        }
        SYS_CLOSE => {
            sys_close(context, request);
            Ok(())
        }
        SYS_DUP | SYS_DUP2 => {
            // Replacing a descriptor can run a backend close callback.
            let _window = crate::sync::task::TaskWindow::enter();
            let target = (nr == SYS_DUP2).then_some(request.arg(1));
            let result = process::dup_current_fd(request.arg(0), target);
            context.set_syscall_result(errno::syscall_ret(result));
            Ok(())
        }
        SYS_MMAP | SYS_MUNMAP => {
            let result = if nr == SYS_MMAP {
                process::mmap_current(*request.args())
            } else {
                process::munmap_current(request.arg(0), request.arg(1))
            };
            context.set_syscall_result(errno::syscall_ret(result));
            Ok(())
        }
        SYS_FUTEX_WAIT | SYS_FUTEX_WAKE => {
            context.set_syscall_result(errno::syscall_ret(sys_futex(request)));
            Ok(())
        }
        SYS_BRK => {
            let _window = crate::sync::task::TaskWindow::enter();
            let result = process::brk_current(request.arg(0));
            context.set_syscall_result(errno::syscall_ret(result));
            Ok(())
        }
        SYS_FORK => {
            sys_fork(context);
            Ok(())
        }
        SYS_EXECVE => {
            sys_execve(context, request);
            Ok(())
        }
        SYS_WAITPID => {
            sys_waitpid(context, request);
            Ok(())
        }
        SYS_GETDENTS64 => {
            sys_getdents64(context, request);
            Ok(())
        }
        SYS_RENAMEAT | SYS_TRUNCATE | SYS_FTRUNCATE | SYS_SYNC | SYS_FSYNC | SYS_MOUNT
        | SYS_UMOUNT | SYS_OPENAT | SYS_MKDIRAT | SYS_UNLINKAT | SYS_FCNTL | SYS_LSEEK
        | SYS_FSTAT | SYS_FSTATAT | SYS_FACCESSAT | SYS_POLL | SYS_UMASK | SYS_PATHCONF
        | SYS_TTYNAME | SYS_GETCWD | SYS_REALPATH | SYS_FCHMODAT | SYS_FCHOWNAT | SYS_UTIMENSAT
        | SYS_SYMLINKAT | SYS_READLINKAT | SYS_MKNODAT => {
            fs::call::dispatch(context, request);
            Ok(())
        }
        SYS_CHDIR => {
            sys_chdir(context, request);
            Ok(())
        }
        SYS_SCHED_SETFORKAFFINITY => {
            sys_sched_setforkaffinity(context, request);
            Ok(())
        }
        SYS_SCHED_GETAFFINITY => {
            sys_sched_getaffinity(context, request);
            Ok(())
        }
        SYS_SYSCONF => {
            const CPUS_CONFIGURED: usize = 1;
            const CPUS_ONLINE: usize = 2;
            let result = match request.arg(0) {
                CPUS_CONFIGURED => Ok(crate::cpu::expected_count()),
                CPUS_ONLINE => Ok(sched::online_cpu_count()),
                _ => Err(errno::EINVAL),
            };
            context.set_syscall_result(errno::syscall_ret(result));
            Ok(())
        }
        SYS_UNAME => {
            let snapshot = identity::uname();
            let _copy = crate::sync::preempt::PreemptGuard::enter();
            let result = user::copy_to_user(request.arg(0), snapshot.as_flattened())
                .map(|()| 0)
                .map_err(user_copy_errno);
            context.set_syscall_result(errno::syscall_ret(result));
            Ok(())
        }
        SYS_SETHOSTNAME => {
            context.set_syscall_result(errno::syscall_ret(sys_sethostname(request)));
            Ok(())
        }
        SYS_REBOOT => {
            sys_reboot(context, request);
            Ok(())
        }
        SYS_CLOCK_GETTIME => {
            sys_clock_gettime(context, request);
            Ok(())
        }
        SYS_CLOCK_GETRES => {
            sys_clock_getres(context, request);
            Ok(())
        }
        SYS_CLOCK_SETTIME => {
            context.set_syscall_result(errno::syscall_ret(sys_clock_settime(request)));
            Ok(())
        }
        SYS_PROFILE_CONTROL | SYS_PROFILE_READ => {
            #[cfg(feature = "wake-profile")]
            sys_profile(context, request);
            #[cfg(not(feature = "wake-profile"))]
            context.set_syscall_result(-errno::ENOSYS);
            Ok(())
        }
        _ => Err(DispatchError::UnknownSyscall(nr)),
    }
}

fn sys_read(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    fs::call::dispatch(context, request);
}

fn sys_write(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    fs::call::dispatch(context, request);
}

fn sys_close(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    let fd = request.arg(0);
    let _window = crate::sync::task::TaskWindow::enter();
    let result = process::close_current_fd(fd).map(|()| 0);
    context.set_syscall_result(errno::syscall_ret(result));
}

fn sys_fork(context: &mut ActiveContext<'_>) {
    let result = process::fork_current(context);
    context.set_syscall_result(errno::syscall_ret(result));
}

fn sys_sched_setforkaffinity(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    let result = process::set_fork_affinity_current(request.arg(0) as isize);
    context.set_syscall_result(errno::syscall_ret(result.map(|()| 0)));
}

fn sys_sched_getaffinity(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    let raw_pid = request.arg(0) as isize;
    let cpusetsize = request.arg(1);
    let mask_ptr = request.arg(2);

    let result = (|| {
        if cpusetsize < USER_CPU_SET_BYTES {
            return Err(errno::EINVAL);
        }

        let owner = process::process_affinity(raw_pid)?;
        let cpu = owner.index();
        if cpu >= USER_CPU_SET_BITS {
            panic!("syscall: process owner exceeds userspace CPU set ABI");
        }

        let mut mask = [0u8; USER_CPU_SET_BYTES];
        mask[cpu / 8] = 1 << (cpu % 8);
        let _copy = crate::sync::preempt::PreemptGuard::enter();
        user::copy_to_user(mask_ptr, &mask).map_err(user_copy_errno)?;
        Ok(0)
    })();

    context.set_syscall_result(errno::syscall_ret(result));
}

fn sys_sethostname(request: SyscallRequest) -> Result<usize, errno::Errno> {
    let mut bytes = [0; identity::NAME_MAX];
    let name = bytes.get_mut(..request.arg(1)).ok_or(errno::EINVAL)?;
    {
        let _copy = crate::sync::preempt::PreemptGuard::enter();
        user::copy_from_user(name, request.arg(0)).map_err(user_copy_errno)?;
    }
    identity::set_hostname(name)
}

fn sys_reboot(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    // The Linux-compatible fourth argument is reserved for command-specific
    // data. The supported restart and power-off commands do not consume it.
    let _arg = request.arg(3);
    let result = power::parse_linux_reboot(request.arg(0), request.arg(1), request.arg(2))
        .and_then(power::request);
    match result {
        Ok(never) => match never {},
        Err(err) => context.set_syscall_result(-err),
    }
}

fn sys_clock_gettime(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    let result = (|| {
        let now = match request.arg(0) as isize {
            CLOCK_MONOTONIC => time::counter_to_monotonic_time(time::now_counter()),
            CLOCK_REALTIME => time::realtime::get(),
            _ => return Err(errno::EINVAL),
        }
        .map_err(time_errno)?;
        copy_timespec_to_user(request.arg(1), now)?;
        Ok(0)
    })();
    context.set_syscall_result(errno::syscall_ret(result));
}

fn sys_clock_getres(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    let result = (|| {
        if !matches!(request.arg(0) as isize, CLOCK_MONOTONIC | CLOCK_REALTIME) {
            return Err(errno::EINVAL);
        }
        let result_ptr = request.arg(1);
        if result_ptr != 0 {
            let resolution = time::monotonic_resolution().map_err(time_errno)?;
            copy_timespec_to_user(result_ptr, resolution)?;
        }
        Ok(0)
    })();
    context.set_syscall_result(errno::syscall_ret(result));
}

fn sys_clock_settime(request: SyscallRequest) -> Result<usize, errno::Errno> {
    if request.arg(0) as isize != CLOCK_REALTIME {
        return Err(errno::EINVAL);
    }
    let unix = {
        let _copy = crate::sync::preempt::PreemptGuard::enter();
        copy_timespec_from_user(request.arg(1))?
    };
    #[cfg(feature = "qemu-test-smp-boot")]
    crate::test_support::smp_boot::gate_parent_sleep();
    time::realtime::set(unix);
    Ok(0)
}

fn sys_futex(request: SyscallRequest) -> Result<usize, errno::Errno> {
    let value = u32::try_from(request.arg(1)).map_err(|_| errno::EINVAL)?;
    if request.number() == SYS_FUTEX_WAKE {
        #[cfg(feature = "qemu-test-smp-boot")]
        crate::test_support::smp_boot::gate_parent_sleep();
        return process::futex::wake(request.arg(0), value);
    }
    let deadline = if request.arg(2) == 0 {
        None
    } else {
        let ts = {
            let _guard = crate::sync::preempt::PreemptGuard::enter();
            copy_timespec_from_user(request.arg(2))?
        };
        Some(time::monotonic_time_to_counter(ts.seconds, ts.nanoseconds).map_err(time_errno)?)
    };
    process::futex::wait(request.arg(0), value, deadline)
}

fn sys_clock_nanosleep(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    // `rem` stays in the ABI for future signal interruption. Without signals,
    // successful sleeps cannot report a remainder, so the pointer is neither
    // read nor validated yet.
    let _remaining_ptr = request.arg(3);
    let result = (|| {
        if request.arg(0) as isize != CLOCK_MONOTONIC {
            return Err(errno::EINVAL);
        }
        let flags = request.arg(1);
        if flags & !TIMER_ABSTIME != 0 {
            return Err(errno::EINVAL);
        }

        let time::ClockTime {
            seconds,
            nanoseconds,
        } = copy_timespec_from_user(request.arg(2))?;

        let deadline = if flags == TIMER_ABSTIME {
            time::monotonic_time_to_counter(seconds, nanoseconds).map_err(time_errno)?
        } else {
            let duration =
                time::monotonic_duration_to_counts(seconds, nanoseconds).map_err(time_errno)?;
            if duration == 0 {
                return Ok(None);
            }
            time::now_counter()
                .checked_add(duration)
                .ok_or(errno::EOVERFLOW)?
        };

        let early = deadline <= time::now_counter();
        #[cfg(feature = "wake-profile")]
        if flags == TIMER_ABSTIME {
            crate::profile::begin(deadline, early);
        }
        if early {
            return Ok(None);
        }
        Ok(Some(deadline))
    })();

    match result {
        Ok(Some(deadline)) => {
            // The original syscall frame stays on this stack. Store
            // success before scheduler handoff; automatic wait consumption
            // clears the exact token when the deadline completes.
            context.set_syscall_result(0);
            sched::sleep_masked(deadline);
        }
        Ok(None) => context.set_syscall_result(0),
        Err(err) => context.set_syscall_result(-err),
    }
}

#[cfg(feature = "wake-profile")]
fn sys_profile(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    let result = (|| {
        // Process reverse lookup validates the current exact main thread.
        process::process_affinity(0)?;
        let owner = sched::current_thread_id().ok_or(errno::EPERM)?;
        if request.number() == SYS_PROFILE_CONTROL {
            let command = request.arg(0);
            let config = if command == 1 {
                let mut bytes = [0u8; 16];
                let _copy = crate::sync::preempt::PreemptGuard::enter();
                user::copy_from_user(&mut bytes, request.arg(1)).map_err(user_copy_errno)?;
                let fields: [u32; 4] = core::array::from_fn(|i| {
                    u32::from_le_bytes(core::array::from_fn(|j| bytes[i * 4 + j]))
                });
                Some(crate::profile::Config {
                    mode: fields[0],
                    max_records: fields[1],
                    start_phase: fields[2],
                    end_phase: fields[3],
                })
            } else {
                None
            };
            crate::profile::control(owner, command, config)
        } else {
            let size = request.arg(1).min(crate::profile::READ_CHUNK_BYTES);
            let mut chunk = [0u8; crate::profile::READ_CHUNK_BYTES];
            let len = crate::profile::read(owner, request.arg(2), &mut chunk[..size])?;
            // Frozen bytes staged under the leaf; all usercopy is outside it.
            if len != 0 {
                let _copy = crate::sync::preempt::PreemptGuard::enter();
                user::copy_to_user(request.arg(0), &chunk[..len]).map_err(user_copy_errno)?;
            }
            Ok(len)
        }
    })();
    context.set_syscall_result(errno::syscall_ret(result));
}

fn copy_timespec_from_user(ptr: usize) -> Result<time::ClockTime, errno::Errno> {
    let mut bytes = [0u8; USER_TIMESPEC_SIZE];
    user::copy_from_user(&mut bytes, ptr).map_err(user_copy_errno)?;
    let seconds = i64::from_ne_bytes(core::array::from_fn(|index| bytes[index]));
    let nanoseconds = i64::from_ne_bytes(core::array::from_fn(|index| {
        bytes[USER_TIMESPEC_FIELD_SIZE + index]
    }));
    if seconds < 0 || !(0..NANOSECONDS_PER_SECOND).contains(&nanoseconds) {
        return Err(errno::EINVAL);
    }
    Ok(time::ClockTime {
        seconds: seconds as u64,
        nanoseconds: nanoseconds as u32,
    })
}

fn copy_timespec_to_user(ptr: usize, value: time::ClockTime) -> Result<(), errno::Errno> {
    let seconds = i64::try_from(value.seconds).map_err(|_| errno::EOVERFLOW)?;
    let mut bytes = [0u8; USER_TIMESPEC_SIZE];
    bytes[..USER_TIMESPEC_FIELD_SIZE].copy_from_slice(&seconds.to_ne_bytes());
    bytes[USER_TIMESPEC_FIELD_SIZE..].copy_from_slice(&(value.nanoseconds as i64).to_ne_bytes());
    let _copy = crate::sync::preempt::PreemptGuard::enter();
    user::copy_to_user(ptr, &bytes).map_err(user_copy_errno)
}

fn time_errno(err: time::TimeConversionError) -> errno::Errno {
    match err {
        time::TimeConversionError::InvalidFrequency => errno::EINVAL,
        time::TimeConversionError::Overflow => errno::EOVERFLOW,
    }
}

fn sys_execve(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    fs::call::dispatch(context, request);
}

fn sys_waitpid(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    let pid = request.arg(0) as isize;
    let status_ptr = request.arg(1);
    let options = request.arg(2);

    if options != 0 {
        context.set_syscall_result(-errno::ENOTSUP);
        return;
    }

    #[cfg(feature = "qemu-test-smp-boot")]
    crate::test_support::smp_boot::probe_waitpid_entry(pid == -1 && status_ptr == 0);
    let result = process::waitpid_current(pid, status_ptr);
    context.set_syscall_result(errno::syscall_ret(result));
}

fn sys_getdents64(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    fs::call::dispatch(context, request);
}

fn sys_chdir(context: &mut ActiveContext<'_>, request: SyscallRequest) {
    fs::call::dispatch(context, request);
}

fn user_copy_errno(err: UserCopyError) -> errno::Errno {
    match err {
        UserCopyError::TooLarge => errno::EINVAL,
        UserCopyError::NameTooLong => errno::ENAMETOOLONG,
        UserCopyError::Empty => errno::EINVAL,
        UserCopyError::OutOfMemory => errno::ENOMEM,
        UserCopyError::AddressOverflow
        | UserCopyError::NotUserRange
        | UserCopyError::NotMapped
        | UserCopyError::NotReadable
        | UserCopyError::NotWritable
        | UserCopyError::NoCurrentAddressSpace => errno::EFAULT,
    }
}
