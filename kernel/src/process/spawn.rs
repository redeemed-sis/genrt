use crate::{
    fs::{initramfs, vfs},
    loader::elf::{self, UserElfImage},
    memory::{
        user::OwnedUserStack,
        vm::{self, StagedUserAddressSpace},
    },
    sched::{self, ThreadAttrs},
    sync::LocalIrqGuard,
};

use super::{
    USER_STACK_SIZE,
    error::ProcessError,
    id::ProcessId,
    image::{ExecArgs, build_initial_user_stack},
    table::{
        allocate_process_slot, attach_process_resources, bind_published_user_thread,
        free_process_slot, table_mut, take_process_image_resources,
    },
};

pub(crate) fn spawn_first_user_process() -> Result<ProcessId, ProcessError> {
    let cwd_dir = vfs::namespace()
        .map_err(|_| ProcessError::InvalidProcess)?
        .root();
    let owner_cpu = crate::cpu::current_id().map_err(|_| ProcessError::InvalidProcess)?;
    let fds = crate::console::stdio().map_err(|_| ProcessError::OutOfFrames)?;
    let pid = allocate_process_slot(None, fds, cwd_dir, owner_cpu)?;
    let mut staged_address_space = Some(vm::create_user_address_space().map_err(|err| {
        free_process_slot(pid);
        ProcessError::Vm(err)
    })?);
    let mut stack = None;
    let mut user_image = None;
    let result = (|| {
        let aspace = staged_address_space
            .as_mut()
            .ok_or(ProcessError::InvalidProcess)?;
        let loaded = load_init_image(aspace)?;
        let entry = loaded.entry;
        user_image = Some(loaded);
        stack = Some(OwnedUserStack::allocate(aspace, USER_STACK_SIZE).map_err(ProcessError::Vm)?);
        let mut exec_args = ExecArgs::empty();
        exec_args
            .push(super::image::ExecStringVector::Argv, b"/init".to_vec())
            .map_err(|_| ProcessError::OutOfFrames)?;
        let initial_sp = build_initial_user_stack(
            stack.as_ref().ok_or(ProcessError::InvalidProcess)?,
            &exec_args,
        )
        .ok_or(ProcessError::OutOfFrames)?;
        attach_process_resources(
            pid,
            staged_address_space
                .take()
                .ok_or(ProcessError::InvalidProcess)?
                .assign_owner(owner_cpu),
            user_image.take().ok_or(ProcessError::InvalidProcess)?,
        );
        {
            let _irq_guard = LocalIrqGuard::save_and_disable();
            let mut table = table_mut();
            let address_space = table
                .slot(pid)
                .ok_or(ProcessError::InvalidProcess)?
                .process
                .resources
                .image
                .address_space
                .as_ref()
                .ok_or(ProcessError::InvalidProcess)?
                .id();
            let main_thread = sched::thread_spawn_user(
                address_space,
                stack.take().ok_or(ProcessError::InvalidProcess)?,
                entry,
                initial_sp,
                0,
                ThreadAttrs::joinable().with_affinity(owner_cpu),
                |thread, home_cpu, address_space| {
                    bind_published_user_thread(&mut table, pid, thread, home_cpu, address_space);
                },
            )
            .map_err(|(error, returned_stack)| {
                stack = Some(returned_stack);
                ProcessError::Spawn(error)
            })?;
            let _ = main_thread;
        }
        Ok(pid)
    })();
    if result.is_err() {
        let attached = take_process_image_resources(pid);
        if let Some(image) = user_image {
            elf::free_loaded_segments(&image);
        } else if let Some(image) = attached.user_image {
            elf::free_loaded_segments(&image);
        }
        drop(stack);
        if let Some(address_space) = attached.address_space {
            // SAFETY: a failed spawn path never leaves a runnable user thread that can reference this root.
            let _ = unsafe { vm::destroy_user_address_space(address_space) };
        } else if let Some(address_space) = staged_address_space {
            let _ = vm::destroy_staged_user_address_space(address_space);
        }
        free_process_slot(pid);
    }
    result
}

fn load_init_image(
    address_space: &mut StagedUserAddressSpace,
) -> Result<UserElfImage, ProcessError> {
    let image = initramfs::init_file().map_err(ProcessError::Initramfs)?;
    crate::info!("init: loading /init from initramfs");
    crate::info!("init: /init size={}", image.len());
    super::image::load_user_image(image, address_space).map_err(ProcessError::Elf)
}
