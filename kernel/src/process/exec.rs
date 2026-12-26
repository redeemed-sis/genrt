use crate::{
    arch::ActiveContext,
    errno,
    loader::elf::UserElfImage,
    memory::{
        user::OwnedUserStack,
        vm::{self, OwnedUserAddressSpace},
    },
    sync::LocalIrqGuard,
};

use super::{
    error::{exec_elf_errno, vm_errno},
    id::ProcessId,
    image::{ExecArgs, copy_exec_args_from_user as copy_args, load_user_image},
    resources::{ProcessImageResources, cleanup_process_image_resources},
    table::{current_process_id, process_owner_cpu, table_mut},
};

struct StagedProcessImage {
    address_space: OwnedUserAddressSpace,
    user_image: UserElfImage,
    stack: OwnedUserStack,
    entry: usize,
    initial_sp: usize,
}

/// Capture argv/envp into owned task-context storage before image replacement.
/// # Arguments
/// * `path` - Fallback `argv[0]` when `argv_ptr` is null: canonical path, or
///   the original spelling if the image was unlinked after open.
/// * `argv_ptr` - User string-vector address, or zero for the fallback path.
/// * `envp_ptr` - User environment-vector address, or zero for an empty vector.
/// # Returns
/// Owned arguments, allocating and copying outside shared owner locks.
/// # Errors
/// `EFAULT` for invalid user memory, `E2BIG` for the argument block budget,
/// or `ENOMEM` if argument storage cannot be reserved.
pub(crate) fn copy_exec_args_from_user(
    path: &[u8],
    argv_ptr: usize,
    envp_ptr: usize,
) -> Result<ExecArgs, errno::Errno> {
    copy_args(path, argv_ptr, envp_ptr)
}

/// Replace the current process image while preserving process-owned state.
///
/// PID relationships, cwd, and inheritable descriptors remain unchanged.
/// Image-private descriptors are detached only on successful image commit.
///
/// # Arguments
///
/// * `context` - Exclusive live userspace syscall context to replace after
///   committing the new image.
/// * `image` - Complete captured ELF bytes; no filesystem lookup occurs here.
/// * `args` - Kernel-owned argv/envp strings for the new image.
///
/// # Returns
///
/// Returns `Ok(())` after committing the new image.
///
/// # Errors
///
/// Returns a POSIX errno for invalid process state, invalid executable,
/// allocation failure, ELF rejection, or VM setup failure.
///
/// This thread-context operation may allocate, parse ELF data, and copy process
/// memory. Those operations occur outside scheduler and IRQ fast paths.
pub(crate) fn execve_current(
    context: &mut ActiveContext<'_>,
    image: &[u8],
    args: ExecArgs,
) -> Result<(), errno::Errno> {
    let pid = current_process_id().ok_or(errno::EINVAL)?;
    let owner_cpu = process_owner_cpu(pid).ok_or(errno::EINVAL)?;
    let staged = stage_exec_image(image, &args, owner_cpu)?;
    let (old, old_stack, detached_fds) = commit_exec_image(pid, staged, context);
    detached_fds.abandon_private();
    drop(detached_fds);
    drop(old_stack);
    cleanup_process_image_resources(pid, old);
    Ok(())
}

fn stage_exec_image(
    image: &[u8],
    args: &ExecArgs,
    owner_cpu: crate::cpu::CpuId,
) -> Result<StagedProcessImage, errno::Errno> {
    let mut staged = vm::create_user_address_space().map_err(vm_errno)?;
    let (user_image, stack, initial_sp) = match load_user_image(image, &mut staged, args) {
        Ok(loaded) => loaded,
        Err(error) => {
            let _ = vm::destroy_staged_user_address_space(staged);
            return Err(exec_elf_errno(error));
        }
    };
    Ok(StagedProcessImage {
        address_space: staged.assign_owner(owner_cpu),
        entry: user_image.entry,
        user_image,
        stack,
        initial_sp,
    })
}

fn commit_exec_image(
    pid: ProcessId,
    staged: StagedProcessImage,
    context: &mut ActiveContext<'_>,
) -> (
    ProcessImageResources,
    crate::sched::UserThreadResources,
    crate::fs::fd::FdTable,
) {
    let entry = staged.entry;
    let initial_sp = staged.initial_sp;
    let _irq_guard = LocalIrqGuard::save_and_disable();
    if table_mut().slot_mut(pid).is_none() {
        panic!("process: validated exec slot disappeared before commit");
    }
    let old_stack =
        crate::sched::replace_current_user_resources(staged.address_space.id(), staged.stack)
            .unwrap_or_else(|_| panic!("process: staged exec address-space activation failed"));
    let mut table = table_mut();
    let slot = table
        .slot_mut(pid)
        .unwrap_or_else(|| panic!("process: prevalidated exec slot disappeared during swap"));
    let old = ProcessImageResources {
        address_space: slot
            .process
            .resources
            .image
            .address_space
            .replace(staged.address_space),
        user_image: slot
            .process
            .resources
            .image
            .user_image
            .replace(staged.user_image),
    };
    slot.process.state = super::state::ProcessState::Running;
    slot.process.exit_status = None;
    let detached_fds = slot.process.resources.files.fds.detach_for_exec();
    context.replace_user_context_after_exec(entry, initial_sp);
    (old, old_stack, detached_fds)
}
