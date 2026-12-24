//! Task IRQ windows: ordinary syscalls can be preempted; pending VFS
//! registration and VM publication still require explicit exclusion.

use super::preempt::PreemptGuard;

unsafe extern "C" {
    fn arch_task_irq_enable() -> u64;
    fn arch_local_irq_restore(saved_daif: u64);
}

/// Enables IRQ delivery during a preemptible syscall on its own stack.
pub(crate) struct SyscallWindow(u64, core::marker::PhantomData<*mut ()>);

impl SyscallWindow {
    /// Enter in syscall context with no locks held.
    /// # Returns
    /// CPU-local IRQ restoration guard. No allocation or blocking.
    pub(crate) fn enter() -> Self {
        // SAFETY: the live frame belongs to this task, even across a switch.
        Self(unsafe { arch_task_irq_enable() }, core::marker::PhantomData)
    }
}

impl Drop for SyscallWindow {
    fn drop(&mut self) {
        // SAFETY: home CPU is immutable, including on resumed syscall stacks.
        unsafe { arch_local_irq_restore(self.0) }
    }
}

/// Admit IRQ progress inside an explicitly non-preemptible transaction.
/// Never retain this guard over a scheduler blocking handoff or commit. Backend
/// submissions must return `Pending`, not sleep inside this window.
pub(crate) struct TaskWindow {
    _irq: SyscallWindow,
    _preempt: PreemptGuard,
}

impl TaskWindow {
    /// Enter finite, nonblocking task work with IRQs enabled.
    ///
    /// # Returns
    /// A CPU-bound guard restoring IRQ state before releasing preemption.
    /// Entry allocates nothing. Heap work and destruction are permitted inside.
    pub(crate) fn enter() -> Self {
        let preempt = PreemptGuard::enter();
        Self {
            _irq: SyscallWindow::enter(),
            _preempt: preempt,
        }
    }
}
