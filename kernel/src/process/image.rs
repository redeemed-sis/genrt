use alloc::vec::Vec;
use core::mem;

use crate::{
    errno,
    loader::elf::{self, ElfLoadError, UserElfImage},
    memory::{
        self,
        user::{self, OwnedUserStack, USER_STACK_TOP},
        vm::{StagedUserAddressSpace, UserRegions, VmError},
    },
};

use super::{
    USER_STACK_SIZE,
    error::{exec_arg_copy_errno, exec_user_copy_errno, vm_errno},
    state::ProcessState,
    table::{current_process_id, table_mut},
};

// Bound capture independently of the working stack. The argument pages
// include the aligned argc/argv/envp table and all NUL-terminated strings.
use crate::config::GENRT_ARG_MAX as EXEC_ARG_MAX;
const EXEC_STACK_WORD_BYTES: usize = mem::size_of::<u64>();

pub(super) fn load_user_image(
    bytes: &[u8],
    staged: &mut StagedUserAddressSpace,
    args: &ExecArgs,
) -> Result<(UserElfImage, OwnedUserStack, usize), ElfLoadError> {
    let image = elf::load_user_elf(bytes, staged)?;
    match build_initial_user_stack(staged, &image, args) {
        Ok((stack, sp)) => Ok((image, stack, sp)),
        Err(error) => {
            elf::free_loaded_segments(&image);
            Err(error)
        }
    }
}

// The sole thread may park while resolving a store. Neither exec nor
// reaping can run against its image. PTE edits exclude handoff locally.
pub(super) fn with_current_regions<T>(
    work: impl FnOnce(&mut UserRegions) -> Result<T, errno::Errno>,
) -> Result<T, errno::Errno> {
    let pid = current_process_id().ok_or(errno::EINVAL)?;
    let mut regions = {
        let mut table = table_mut();
        let process = &mut table.slot_mut(pid).ok_or(errno::EINVAL)?.process;
        if process.state != ProcessState::Running
            || Some(process.owner_cpu()) != crate::cpu::current_id().ok()
        {
            return Err(errno::EINVAL);
        }
        process
            .resources
            .image
            .address_space
            .as_mut()
            .and_then(|owner| owner.take_current_regions())
            .ok_or(errno::EINVAL)?
    };
    let result = work(&mut regions);
    table_mut()
        .slot_mut(pid)
        .and_then(|slot| slot.process.resources.image.address_space.as_mut())
        .expect("running image owner disappeared")
        .restore_regions(regions);
    result
}

/// Query or resize the current process's heap during syscall task work.
/// # Arguments
/// * `requested` - Zero to query, otherwise the absolute byte break.
/// # Returns
/// Committed break. No owner lock spans allocation, mapping or reclamation.
/// # Errors
/// EINVAL for invalid ownership or address, ENOMEM for frame exhaustion.
pub(crate) fn brk_current(requested: usize) -> Result<usize, errno::Errno> {
    with_current_regions(|regions| regions.set(requested).map_err(vm_errno))
}

/// Install a mapping on the running image in preemptible task context.
/// # Arguments
/// * `args` - Six raw mmap arguments in ABI order.
/// # Returns
/// Virtual base. May allocate or wait for backing storage.
/// # Errors
/// Invalid image, unsupported mapping, FD access failure or insufficient memory.
pub(crate) fn mmap_current(args: [usize; 6]) -> Result<usize, errno::Errno> {
    with_current_regions(|regions| {
        regions.map(args, |fd, write| super::current_fd(fd)?.mapping(write))
    })
}

/// Remove part or all of one or more mappings.
/// # Arguments
/// * `start` - Page-aligned start.
/// * `len` - Nonzero length in bytes.
/// # Returns
/// Zero. May allocate split metadata or wait for backing storage.
/// # Errors
/// Invalid image, alignment, length, overflow or allocation failure.
pub(crate) fn munmap_current(start: usize, len: usize) -> Result<usize, errno::Errno> {
    with_current_regions(|regions| regions.unmap(start, len))
}

/// Kernel-owned argv/envp captured before staging or committing a process image.
pub(crate) struct ExecArgs {
    argv: Vec<Vec<u8>>,
    envp: Vec<Vec<u8>>,
    string_bytes: usize,
}

#[derive(Copy, Clone)]
pub(super) enum ExecStringVector {
    Argv,
    Envp,
}

impl ExecArgs {
    pub(super) fn empty() -> Self {
        Self {
            argv: Vec::new(),
            envp: Vec::new(),
            string_bytes: 0,
        }
    }

    pub(super) fn push(
        &mut self,
        vector: ExecStringVector,
        value: Vec<u8>,
    ) -> Result<(), errno::Errno> {
        let bytes_with_nul = value.len().checked_add(1).ok_or(errno::E2BIG)?;
        if bytes_with_nul > self.remaining_for_next()? {
            return Err(errno::E2BIG);
        }
        match vector {
            ExecStringVector::Argv => {
                self.argv.try_reserve(1).map_err(|_| errno::ENOMEM)?;
                self.argv.push(value);
            }
            ExecStringVector::Envp => {
                self.envp.try_reserve(1).map_err(|_| errno::ENOMEM)?;
                self.envp.push(value);
            }
        }
        self.string_bytes += bytes_with_nul;
        Ok(())
    }

    fn remaining_for_next(&self) -> Result<usize, errno::Errno> {
        let count = self.argv.len() + self.envp.len() + 1;
        EXEC_ARG_MAX
            .checked_sub(exec_table_bytes(count))
            .and_then(|bytes| bytes.checked_sub(self.string_bytes))
            .ok_or(errno::E2BIG)
    }
}

pub(super) fn copy_exec_args_from_user(
    path: &[u8],
    argv_ptr: usize,
    envp_ptr: usize,
) -> Result<ExecArgs, errno::Errno> {
    let mut args = ExecArgs::empty();
    if argv_ptr == 0 {
        args.push(ExecStringVector::Argv, path.to_vec())?;
    } else {
        copy_exec_string_vector_from_user(argv_ptr, ExecStringVector::Argv, &mut args)?;
    }
    if envp_ptr != 0 {
        copy_exec_string_vector_from_user(envp_ptr, ExecStringVector::Envp, &mut args)?;
    }
    Ok(args)
}

// The capture budget bounds the count. Include argc and both NULL pointers.
fn exec_table_bytes(count: usize) -> usize {
    ((count + 3) * EXEC_STACK_WORD_BYTES).next_multiple_of(16)
}

fn build_initial_user_stack(
    staged: &mut StagedUserAddressSpace,
    image: &UserElfImage,
    args: &ExecArgs,
) -> Result<(OwnedUserStack, usize), ElfLoadError> {
    let table_bytes = exec_table_bytes(args.argv.len() + args.envp.len());
    let arg_bytes = (table_bytes + args.string_bytes).next_multiple_of(memory::PAGE_SIZE);
    let mapping_size = USER_STACK_SIZE + arg_bytes;
    staged
        .init_regions(
            image
                .segments()
                .iter()
                .map(|segment| (segment.va, segment.size)),
            USER_STACK_TOP - mapping_size,
        )
        .map_err(|_| ElfLoadError::InvalidUserRange)?;
    let stack = OwnedUserStack::allocate(staged, mapping_size).map_err(|error| match error {
        VmError::OutOfFrames => ElfLoadError::FrameAllocationFailed,
        _ => ElfLoadError::MappingFailed,
    })?;

    // SP separates the downward-growing working stack from the entry data.
    // The mapping is zeroed, including all string and vector terminators.
    let sp = stack.base() + USER_STACK_SIZE;
    let frames = stack.frames();
    let write = |offset: usize, bytes: &[u8]| {
        let destination = frames.start + USER_STACK_SIZE + offset;
        if destination + bytes.len() > frames.end {
            return Err(ElfLoadError::InvalidUserRange);
        }
        memory::copy_bytes_to_phys(destination, bytes);
        Ok(())
    };
    write(0, &(args.argv.len() as u64).to_le_bytes())?;
    let mut slot = EXEC_STACK_WORD_BYTES;
    let mut string = table_bytes;
    for vector in [&args.argv, &args.envp] {
        for value in vector {
            write(slot, &((sp + string) as u64).to_le_bytes())?;
            write(string, value)?;
            slot += EXEC_STACK_WORD_BYTES;
            string += value.len() + 1;
        }
        slot += EXEC_STACK_WORD_BYTES;
    }
    Ok((stack, sp))
}

fn read_user_usize(ptr: usize) -> Result<usize, errno::Errno> {
    let mut bytes = [0u8; mem::size_of::<usize>()];
    user::copy_from_user(&mut bytes, ptr).map_err(exec_user_copy_errno)?;
    Ok(usize::from_le_bytes(bytes))
}

fn copy_exec_string_vector_from_user(
    vector_ptr: usize,
    vector: ExecStringVector,
    args: &mut ExecArgs,
) -> Result<(), errno::Errno> {
    let mut index = 0usize;
    loop {
        let ptr = read_user_usize(
            vector_ptr
                .checked_add(
                    index
                        .checked_mul(mem::size_of::<usize>())
                        .ok_or(errno::EFAULT)?,
                )
                .ok_or(errno::EFAULT)?,
        )?;
        if ptr == 0 {
            return Ok(());
        }
        let remaining = args.remaining_for_next()?;
        let max_string_len = remaining.checked_sub(1).ok_or(errno::E2BIG)?;
        let value = user::copy_cstr_from_user(ptr, max_string_len).map_err(exec_arg_copy_errno)?;
        args.push(vector, value)?;
        index = index.checked_add(1).ok_or(errno::E2BIG)?;
    }
}
