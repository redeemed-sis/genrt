use core::{ffi::c_void, marker::PhantomData, ptr::NonNull};

const KERNEL_CONTEXT_STORAGE_BYTES: usize = 640;
const KERNEL_CONTEXT_STORAGE_ALIGN: usize = 16;

unsafe extern "C" {
    fn arch_active_context_set_syscall_result(frame: *mut c_void, value: isize);
    fn arch_active_context_restart_syscall(frame: *mut c_void);
    fn arch_active_context_replace_user(frame: *mut c_void, user_entry: usize, user_sp: usize);
    fn arch_kernel_context_init_kernel(
        saved: *mut KernelContext,
        stack_top: usize,
        entry_addr: usize,
        arg: usize,
        bootstrap_pc: usize,
    );
    fn arch_kernel_context_init_user(
        saved: *mut KernelContext,
        user_entry: usize,
        user_sp: usize,
        kernel_sp: usize,
        arg0: usize,
    );
    fn arch_kernel_context_init_fork_child(
        saved: *mut KernelContext,
        active: *const c_void,
        child_kernel_sp: usize,
    );
    fn arch_prepare_switch(previous: *mut KernelContext, next: *const KernelContext);
    fn arch_switch_to(previous: *mut KernelContext, next: *const KernelContext);
}

/// Exclusive access to the live architecture exception frame.
///
/// The frame representation is opaque to generic kernel code. The exclusive
/// lifetime prevents a live exception context from being copied or retained
/// beyond the architecture entry that owns the frame. Operations are bounded,
/// do not allocate, and delegate register details to the active architecture.
pub struct ActiveContext<'a> {
    frame: NonNull<c_void>,
    _exclusive: PhantomData<&'a mut c_void>,
}

impl<'a> ActiveContext<'a> {
    /// Wrap a live architecture exception frame.
    ///
    /// # Arguments
    ///
    /// * `frame` - Non-null opaque pointer to the live writable exception
    ///   frame owned by the architecture entry path.
    ///
    /// # Returns
    ///
    /// Returns an exclusive typed context tied to the caller-selected frame
    /// lifetime. The operation does not allocate, block, or alter IRQ state.
    ///
    /// # Safety
    ///
    /// `frame` must identify the active architecture's complete writable trap
    /// frame and remain live and exclusively borrowed for `'a`. The caller must
    /// not create another context or access the frame directly until the
    /// returned value is dropped.
    pub unsafe fn from_raw(frame: NonNull<c_void>) -> Self {
        Self {
            frame,
            _exclusive: PhantomData,
        }
    }

    /// Store the architecture syscall return value in the live context.
    ///
    /// # Arguments
    ///
    /// * `value` - Signed kernel syscall result, including negative errno
    ///   values.
    ///
    /// # Returns
    ///
    /// Returns no value. This operation is bounded and does not allocate,
    /// block, or alter IRQ state.
    pub(crate) fn set_syscall_result(&mut self, value: isize) {
        // SAFETY: construction guarantees that `frame` is the exclusively
        // borrowed live frame expected by the selected architecture hook.
        unsafe { arch_active_context_set_syscall_result(self.frame.as_ptr(), value) }
    }

    /// Rewind the live context so the current userspace syscall executes again.
    ///
    /// # Returns
    ///
    /// Returns no value. The architecture owns instruction-width and resume-PC
    /// semantics. This operation is bounded and does not allocate or block.
    ///
    /// # Panics
    ///
    /// The architecture hook may panic if the saved resume address cannot be
    /// rewound without underflow.
    pub(crate) fn restart_current_syscall(&mut self) {
        // SAFETY: construction guarantees exclusive access to a live frame.
        unsafe { arch_active_context_restart_syscall(self.frame.as_ptr()) }
    }

    /// Replace the EL0-visible state after committing a new process image.
    ///
    /// The architecture preserves the current thread's kernel exception stack
    /// while replacing userspace registers, PC, and SP. This operation is
    /// bounded and does not allocate, block, or alter IRQ state.
    ///
    /// # Arguments
    ///
    /// * `user_entry` - Entry virtual address in the newly active user address
    ///   space.
    /// * `user_sp` - Initial userspace stack pointer built for the new image.
    ///
    /// # Returns
    ///
    /// Returns no value.
    pub(crate) fn replace_user_context_after_exec(&mut self, user_entry: usize, user_sp: usize) {
        // SAFETY: construction guarantees exclusive access to a live frame;
        // process commit establishes the new address space before this call.
        unsafe {
            arch_active_context_replace_user(self.frame.as_ptr(), user_entry, user_sp);
        }
    }
}

/// Owned architecture context retained by one occupied scheduler slot.
///
/// The storage is inline, fully initialized, and deliberately opaque outside
/// the architecture facade. It is not `Copy` or `Clone`; moving the value
/// transfers ownership of the saved execution state. Construction and handoff
/// operations are bounded and allocation-free.
#[repr(C, align(16))]
pub struct KernelContext {
    storage: [u8; KERNEL_CONTEXT_STORAGE_BYTES],
}

impl KernelContext {
    /// Total inline storage footprint, including the user register extension.
    ///
    /// # Returns
    ///
    /// This associated constant is the exact size of `KernelContext` in a thread
    /// slot.
    pub const STORAGE_BYTES: usize = KERNEL_CONTEXT_STORAGE_BYTES;

    /// Required alignment of scheduler-owned saved context storage.
    ///
    /// # Returns
    ///
    /// This associated constant is the exact alignment architecture adapters
    /// may rely on.
    pub const STORAGE_ALIGN: usize = KERNEL_CONTEXT_STORAGE_ALIGN;

    /// Build the initial context for a kernel thread.
    ///
    /// # Arguments
    ///
    /// * `stack_top` - Unpublished, aligned kernel stack for initial entry.
    /// * `entry_addr` - Address of the kernel thread entry function.
    /// * `arg` - Raw [`crate::sched::ThreadArg`] payload for the entry function.
    /// * `bootstrap_pc` - Architecture return PC for the common thread bootstrap.
    ///
    /// # Returns
    ///
    /// Returns an owned kernel-entry context. The operation is bounded and does
    /// not allocate, block, or alter IRQ state.
    pub(crate) fn kernel_entry(
        stack_top: &mut [u8],
        entry_addr: usize,
        arg: usize,
        bootstrap_pc: usize,
    ) -> Self {
        let mut saved = Self::zeroed();
        // SAFETY: `saved` is aligned opaque storage owned exclusively by this
        // constructor. The architecture compile-time contract verifies that
        // the register layout fits and the initial frame fits below stack_top.
        unsafe {
            arch_kernel_context_init_kernel(
                &mut saved,
                Self::top(stack_top),
                entry_addr,
                arg,
                bootstrap_pc,
            );
        }
        saved
    }

    /// Build the initial context for a userspace thread.
    ///
    /// # Arguments
    ///
    /// * `user_entry` - EL0 virtual address at which execution begins.
    /// * `user_sp` - Initial EL0 stack pointer.
    /// * `kernel_sp` - Unpublished, aligned exception stack owned by the thread.
    /// * `arg0` - Initial userspace argument register value.
    ///
    /// # Returns
    ///
    /// Returns an owned userspace-entry context. The operation is bounded and
    /// does not allocate, block, or alter IRQ state.
    pub(crate) fn user_entry(
        user_entry: usize,
        user_sp: usize,
        kernel_sp: &mut [u8],
        arg0: usize,
    ) -> Self {
        let mut saved = Self::zeroed();
        // SAFETY: the destination is exclusive, aligned, fully initialized
        // storage whose size is checked by the architecture adapter.
        unsafe {
            arch_kernel_context_init_user(
                &mut saved,
                user_entry,
                user_sp,
                Self::top(kernel_sp),
                arg0,
            );
        }
        saved
    }

    /// Derive a fork child's saved userspace context from the live parent,
    /// including CPU-local user registers, before publishing the child.
    ///
    /// # Arguments
    ///
    /// * `parent` - Exclusively borrowed live parent syscall context.
    /// * `child_kernel_sp` - Unpublished, aligned exception stack owned by the child.
    ///
    /// # Returns
    ///
    /// Returns an owned child context with architecture-defined fork return
    /// state. The operation is bounded and allocation-free.
    pub(crate) fn fork_child(parent: &mut ActiveContext<'_>, child_kernel_sp: &mut [u8]) -> Self {
        let mut saved = Self::zeroed();
        // SAFETY: `parent` uniquely owns its live frame and `saved` uniquely
        // owns correctly sized/aligned destination storage.
        unsafe {
            arch_kernel_context_init_fork_child(
                &mut saved,
                parent.frame.as_ptr(),
                Self::top(child_kernel_sp),
            );
        }
        saved
    }

    /// Transfer the user register banks during committed selection.
    /// # Arguments
    /// * `previous` - Outgoing storage or null for first entry and exit.
    /// * `next` - Storage of the selected thread.
    /// # Returns
    /// After bounded register transfers. No allocation or blocking.
    /// # Safety
    /// Scheduler exclusion and IRQ mask must pin both contexts on this CPU
    /// until selection is irrevocable. No user register use until switch.
    pub(crate) unsafe fn prepare_switch(previous: *mut Self, next: *const Self) {
        // SAFETY: caller provides the exclusive committed selection above.
        unsafe { arch_prepare_switch(previous, next) }
    }

    /// Switch kernel continuations without moving live exception frames.
    /// # Arguments
    /// * `previous` - Outgoing storage, null for initial or terminal entry.
    /// * `next` - Selected suspended or initial continuation.
    /// # Returns
    /// Only when the original thread resumes. No allocation or IRQ change.
    /// # Safety
    /// Both stacks must be pinned on this CPU and exclusively transferred.
    /// IRQs must remain masked and all owner locks must have been released.
    pub(crate) unsafe fn switch_to(previous: *mut Self, next: *const Self) {
        // SAFETY: the caller enforces the stack ownership contract above.
        unsafe { arch_switch_to(previous, next) }
    }

    fn top(stack: &mut [u8]) -> usize {
        assert!(stack.len() >= 512);
        let top = stack.as_mut_ptr() as usize + stack.len();
        assert_eq!(top % Self::STORAGE_ALIGN, 0);
        top
    }

    const fn zeroed() -> Self {
        Self {
            storage: [0; KERNEL_CONTEXT_STORAGE_BYTES],
        }
    }
}

const _: () = {
    assert!(core::mem::size_of::<KernelContext>() == KERNEL_CONTEXT_STORAGE_BYTES);
    assert!(core::mem::align_of::<KernelContext>() == KERNEL_CONTEXT_STORAGE_ALIGN);
    assert!(core::mem::offset_of!(KernelContext, storage) == 0);
};

/// Architecture-neutral decoded userspace syscall request.
///
/// The architecture entry layer maps its syscall number and argument registers
/// into this fixed-width value before entering generic kernel dispatch.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SyscallRequest {
    number: usize,
    args: [usize; 6],
}

impl SyscallRequest {
    /// Construct a decoded syscall request.
    ///
    /// # Arguments
    ///
    /// * `number` - Architecture-decoded syscall number.
    /// * `args` - Six architecture-decoded syscall argument values in ABI
    ///   order.
    ///
    /// # Returns
    ///
    /// Returns an immutable fixed-width request. Construction does not
    /// allocate, block, or alter IRQ state.
    pub const fn new(number: usize, args: [usize; 6]) -> Self {
        Self { number, args }
    }

    /// Return the decoded syscall number.
    ///
    /// # Returns
    ///
    /// Returns the architecture-neutral syscall number. This accessor does not
    /// allocate, block, or alter IRQ state.
    pub const fn number(&self) -> usize {
        self.number
    }

    /// Return one decoded syscall argument.
    ///
    /// # Arguments
    ///
    /// * `index` - Zero-based ABI argument index in `0..6`.
    ///
    /// # Returns
    ///
    /// Returns the decoded argument at `index`. This accessor does not
    /// allocate, block, or alter IRQ state.
    ///
    /// # Panics
    ///
    /// Panics when `index` is outside `0..6`.
    pub const fn arg(&self, index: usize) -> usize {
        self.args[index]
    }

    /// Borrow all decoded syscall arguments in ABI order.
    ///
    /// # Returns
    ///
    /// Returns the fixed six-argument array. This accessor does not allocate,
    /// block, or alter IRQ state.
    pub const fn args(&self) -> &[usize; 6] {
        &self.args
    }
}
