use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

mod pages;
mod regions;
pub(crate) use pages::map_user_page_range;
pub use pages::{query_user_mapping, translate_user_va};
pub(crate) use regions::UserRegions;

use super::{PhysAddr, PhysRange, VirtAddr};
use crate::{
    config::KERNEL_CPU_CAPACITY,
    cpu::{self, CpuId},
    sync::SpinLock,
};

static KERNEL_VM_LOCK: SpinLock<()> = SpinLock::new(());
const NO_ACTIVE_USER_ROOT: PhysAddr = PhysAddr::MAX;
// Keep frequently written CPU-local publication state in fixed separate slots.
// The stride is a storage policy, not a cache-geometry correctness assumption.
#[repr(align(64))]
struct CpuUserAddressSpace {
    installed: AtomicUsize,
    user_access: AtomicBool,
}

impl CpuUserAddressSpace {
    const fn new() -> Self {
        Self {
            installed: AtomicUsize::new(NO_ACTIVE_USER_ROOT),
            user_access: AtomicBool::new(false),
        }
    }

    // The owner CPU publishes both fields with IRQs excluded. Usercopy only
    // borrows this snapshot in a stable syscall context, never across handoff.
    fn for_usercopy(&self, owner_cpu: CpuId) -> Option<AddressSpaceId> {
        if !self.user_access.load(Ordering::Acquire) {
            return None;
        }
        let root_pa = self.installed.load(Ordering::Acquire);
        (root_pa != NO_ACTIVE_USER_ROOT).then_some(AddressSpaceId { root_pa, owner_cpu })
    }
}

static CPU_USER_ADDRESS_SPACES: [CpuUserAddressSpace; KERNEL_CPU_CAPACITY] =
    [const { CpuUserAddressSpace::new() }; KERNEL_CPU_CAPACITY];

unsafe extern "C" {
    fn arch_phys_to_virt(pa: usize) -> usize;
    fn arch_virt_to_phys(va: usize) -> usize;
    fn arch_translate_kernel_va(va: usize, out_pa: *mut usize) -> u64;
    fn arch_map_kernel_region(va: usize, pa: usize, size: usize, attr: u32, flags: u64) -> u64;
    fn arch_unmap_kernel_region(va: usize, size: usize) -> u64;
    fn arch_protect_kernel_region(va: usize, size: usize, flags: u64) -> u64;
    fn arch_drop_boot_identity_mapping() -> u64;
    fn arch_switch_to_runtime_kernel_tables() -> u64;
    fn arch_create_user_address_space(out_root_pa: *mut usize) -> u64;
    fn arch_destroy_user_address_space(root_pa: usize) -> u64;
    fn arch_current_user_page_readable(va: usize) -> u64;
    fn arch_activate_user_address_space(root_pa: usize) -> u64;
    fn arch_clear_user_address_space() -> u64;
    fn arch_initramfs_load_pa() -> usize;
    fn arch_initramfs_reserved_size() -> usize;
    #[cfg(feature = "qemu-test-kernel-runtime")]
    fn arch_user_root_writes_for_test() -> u64;
}

/// Memory types encoded by the platform VM ABI.
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VmMemoryAttr {
    DeviceNgRnE = 0,
    NormalWriteBack = 1,
    NormalNonCacheable = 2,
}

#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VmFlags(u64);

impl VmFlags {
    pub const READ: Self = Self(1 << 0);
    pub const WRITE: Self = Self(1 << 1);
    pub const EXECUTE: Self = Self(1 << 2);
    pub const USER: Self = Self(1 << 3);
    pub const GLOBAL: Self = Self(1 << 4);

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn bits(self) -> u64 {
        self.0
    }

    pub const fn union(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct UserMapFlags(u64);

impl UserMapFlags {
    pub const SHARED: Self = Self(1 << 3);
    pub const WRITE: Self = Self(1 << 1);
    pub const EXECUTE: Self = Self(1 << 2);

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn bits(self) -> u64 {
        self.0
    }

    pub const fn union(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// Copyable identity for an owned user address space.
///
/// This value may be stored in scheduler state and used for activation or
/// mapping queries. It cannot destroy page tables; only
/// [`OwnedUserAddressSpace`] owns that capability. Copying this identity does
/// not allocate, block, alter IRQ state, or extend the lifetime of the root.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AddressSpaceId {
    root_pa: PhysAddr,
    owner_cpu: CpuId,
}

impl AddressSpaceId {
    const fn root_pa(self) -> PhysAddr {
        self.root_pa
    }

    /// Return the immutable CPU that exclusively owns this user root.
    ///
    /// # Returns
    ///
    /// Returns the logical CPU selected before process publication. This
    /// copy-only query does not allocate, block, or alter IRQ state.
    pub(crate) const fn owner_cpu(self) -> CpuId {
        self.owner_cpu
    }

    #[cfg(test)]
    /// Build a synthetic identity for host-only ownership tests.
    ///
    /// # Arguments
    ///
    /// * `owner_cpu` - Immutable owner encoded in the synthetic identity.
    ///
    /// # Returns
    ///
    /// Returns a non-live test value without allocation, blocking, or IRQ
    /// state changes. Production code cannot call this helper.
    pub(crate) const fn for_test(owner_cpu: CpuId) -> Self {
        Self {
            root_pa: 1,
            owner_cpu,
        }
    }
}

/// Unpublished, mutable owner of allocator-backed user page tables.
///
/// ELF loading, stack construction, and mapping APIs borrow this value. It has
/// no copyable identity, so no scheduler or active context can reference it.
/// Assigning an immutable future owner consumes it and produces an
/// [`OwnedUserAddressSpace`]. This type has no implicit `Drop` cleanup.
pub(crate) struct StagedUserAddressSpace {
    root_pa: PhysAddr,
    regions: Option<UserRegions>,
}

impl StagedUserAddressSpace {
    /// Assign the immutable future owner and end general mapping authority.
    ///
    /// # Arguments
    ///
    /// * `owner_cpu` - Registered future CPU that will own every thread and
    ///   activation of the completed address space.
    ///
    /// # Returns
    ///
    /// Returns the unique published owner and its copyable identity. This
    /// consumes the staged mapping capability without allocation, blocking, or
    /// IRQ-state changes. Only the current process may resize its heap.
    pub(crate) fn assign_owner(self, owner_cpu: CpuId) -> OwnedUserAddressSpace {
        OwnedUserAddressSpace {
            id: AddressSpaceId {
                root_pa: self.root_pa,
                owner_cpu,
            },
            regions: self.regions,
        }
    }
}

/// Exclusive owner of a CPU-pinned, published user address space.
///
/// Scheduler state may retain its copyable [`AddressSpaceId`] only after the
/// root is assigned to one immutable logical CPU. The root physical address
/// remains encapsulated. Ownership must be consumed by the VM destruction API
/// after every failed or completed lifecycle; this type has no implicit `Drop`
/// cleanup.
pub struct OwnedUserAddressSpace {
    id: AddressSpaceId,
    regions: Option<UserRegions>,
}

impl OwnedUserAddressSpace {
    /// Return the non-owning ID used by scheduler and query paths.
    ///
    /// # Returns
    ///
    /// Returns a copyable identifier without transferring ownership. This is
    /// bounded and does not allocate, block, or alter IRQ state.
    pub const fn id(&self) -> AddressSpaceId {
        self.id
    }

    #[cfg(test)]
    /// Wrap a synthetic test identity in a unique owner.
    ///
    /// # Arguments
    ///
    /// * `id` - Host-only synthetic address-space identity.
    ///
    /// # Returns
    ///
    /// Returns a host-test owner without allocating, touching page tables, or
    /// altering IRQ state. Production code cannot call this helper.
    pub(crate) const fn for_test(id: AddressSpaceId) -> Self {
        Self { id, regions: None }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct UserMappingInfo {
    pub pa: PhysAddr,
    pub user: bool,
    pub readable: bool,
    pub writable: bool,
    pub executable: bool,
    /// A peer or backing object can access these bytes independently.
    pub shared: bool,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VmError {
    NotInitialized,
    InvalidRange,
    NotAligned,
    NotKernelVa,
    AlreadyMapped,
    MissingMapping,
    OutOfFrames,
    /// A root was active during destruction or already active on another CPU.
    ActiveAddressSpace,
    /// The executing CPU does not own the requested user root.
    WrongCpu,
    Unsupported,
}

/// Convert a physical address to its direct-map alias without walking tables.
/// # Arguments
/// * `pa` - Physical address in the supported direct-map range.
/// # Returns
/// Alias only, not a proof of mapping. No allocation, blocking or IRQ changes.
#[inline(always)]
pub fn phys_to_virt(pa: PhysAddr) -> VirtAddr {
    // SAFETY: pure address conversion; the result is not dereferenced here.
    unsafe { arch_phys_to_virt(pa) }
}

/// Reverse the direct-map offset without walking page tables.
/// # Arguments
/// * `va` - Candidate direct-map address.
/// # Returns
/// Physical address or none on underflow. No allocation, blocking or IRQ changes.
#[inline(always)]
pub fn virt_to_phys_direct(va: VirtAddr) -> Option<PhysAddr> {
    // SAFETY: pure address conversion, with wraparound checked below.
    let pa = unsafe { arch_virt_to_phys(va) };
    (pa <= va).then_some(pa)
}

/// Read the loader's initramfs reservation, not the parsed archive length.
/// # Returns
/// Physical range, without allocation, blocking or IRQ changes.
pub fn initramfs_load_range() -> PhysRange {
    // SAFETY: bootstrap has published both immutable loader values.
    let (start, size) = unsafe { (arch_initramfs_load_pa(), arch_initramfs_reserved_size()) };
    PhysRange {
        start,
        end: start.saturating_add(size),
    }
}

/// Remove the bootstrap identity map without allocating or blocking.
/// # Returns
/// Success after invalidation or if already absent.
/// # Errors
/// Returns the architecture's bootstrap mapping error if removal fails.
/// # Safety
/// No CPU may still rely on an identity-mapped entry or user root.
pub unsafe fn drop_boot_identity_mapping() -> Result<(), VmError> {
    // SAFETY: the caller has retired all users of the bootstrap mapping.
    vm_result(unsafe { arch_drop_boot_identity_mapping() })
}

/// Serialize a kernel translation with mapping changes. No allocation.
/// # Arguments
/// * `va` - Kernel byte address.
/// # Returns
/// Physical address or none if unmapped. Takes the kernel VM spinlock.
pub fn translate_kernel_va(va: VirtAddr) -> Option<PhysAddr> {
    let _guard = KERNEL_VM_LOCK.lock();
    let mut pa = 0;
    // SAFETY: the lock stabilizes the tables and the output is live.
    let status = unsafe { arch_translate_kernel_va(va, &mut pa) };
    (status == 0).then_some(pa)
}

/// Publish a kernel region under the VM lock. May allocate table frames.
/// # Arguments
/// * `va` - Aligned virtual base.
/// * `pa` - Aligned physical base.
/// * `size` - Aligned length in bytes.
/// * `attr` - Memory type consistent with other aliases.
/// * `flags` - Mapping permissions.
/// # Returns
/// Success once the mapping is visible.
/// # Errors
/// Invalid or occupied range, inactive runtime tables, or frame exhaustion.
/// # Safety
/// Own the range and backing lifetime. Do not call from IRQ context.
pub unsafe fn map_kernel_region(
    va: VirtAddr,
    pa: PhysAddr,
    size: usize,
    attr: VmMemoryAttr,
    flags: VmFlags,
) -> Result<(), VmError> {
    let _guard = KERNEL_VM_LOCK.lock();
    // SAFETY: the caller owns the backing range; the lock serializes writers.
    vm_result(unsafe { arch_map_kernel_region(va, pa, size, attr as u32, flags.bits()) })
}

/// Remove a kernel region under the VM lock. May reclaim table frames.
/// # Arguments
/// * `va` - Aligned virtual base.
/// * `size` - Aligned length in bytes.
/// # Returns
/// Success after invalidation.
/// # Errors
/// Invalid or missing mapping, or inactive runtime tables.
/// # Safety
/// Retire all users before removal. Do not call from IRQ context.
pub unsafe fn unmap_kernel_region(va: VirtAddr, size: usize) -> Result<(), VmError> {
    let _guard = KERNEL_VM_LOCK.lock();
    // SAFETY: the caller has retired users; the lock serializes writers.
    vm_result(unsafe { arch_unmap_kernel_region(va, size) })
}

/// Change kernel permissions under the VM lock without allocating.
/// # Arguments
/// * `va` - Aligned virtual base.
/// * `size` - Aligned length in bytes.
/// * `flags` - Replacement permissions.
/// # Returns
/// Success after invalidation.
/// # Errors
/// Invalid or missing mapping, or inactive runtime tables.
/// # Safety
/// Exclude conflicting access on all CPUs. Do not call from IRQ context.
pub unsafe fn protect_kernel_region(
    va: VirtAddr,
    size: usize,
    flags: VmFlags,
) -> Result<(), VmError> {
    let _guard = KERNEL_VM_LOCK.lock();
    // SAFETY: the caller excludes conflicting access; writers are serialized.
    vm_result(unsafe { arch_protect_kernel_region(va, size, flags.bits()) })
}

/// Replace boot tables under the VM lock. Allocates physical frames.
/// # Returns
/// Success once runtime mappings are active.
/// # Errors
/// Invalid or unavailable platform layout, or frame exhaustion.
/// # Safety
/// Run on the boot CPU after memory setup and before secondary startup.
pub unsafe fn switch_to_runtime_kernel_tables() -> Result<(), VmError> {
    let _guard = KERNEL_VM_LOCK.lock();
    // SAFETY: boot CPU only, after memory setup, before secondary startup.
    vm_result(unsafe { arch_switch_to_runtime_kernel_tables() })
}

/// Create an unpublished, empty user address space.
///
/// This delegates page-table-root allocation to the architecture VM backend.
/// It may allocate frames and must not run in an IRQ or scheduler fast path.
///
/// # Returns
///
/// Returns the unique mutable root owner. The caller must finish ELF/stack
/// construction, assign its future [`CpuId`] with
/// [`StagedUserAddressSpace::assign_owner`], or consume the stage with
/// [`destroy_staged_user_address_space`].
///
/// # Errors
///
/// Returns backend initialization, frame-allocation, or unsupported-operation
/// errors as [`VmError`].
pub(crate) fn create_user_address_space() -> Result<StagedUserAddressSpace, VmError> {
    let mut root_pa = 0;
    // SAFETY: the output is writable and only used on success.
    vm_result(unsafe { arch_create_user_address_space(&mut root_pa) })?;
    Ok(StagedUserAddressSpace {
        root_pa,
        regions: None,
    })
}

/// Destroy an unpublished staged user root and its page-table frames.
///
/// The operation consumes `aspace`, may return frames to the allocator, and
/// must not run in an IRQ or scheduler fast path.
///
/// # Arguments
///
/// * `aspace` - Unique unpublished root owner being permanently destroyed.
///
/// # Returns
///
/// Returns `Ok(())` after the architecture backend released the root.
///
/// # Errors
///
/// Returns backend teardown failures as [`VmError`]. On error, ownership has
/// still been consumed and callers must not reuse the staged root.
pub(crate) fn destroy_staged_user_address_space(
    aspace: StagedUserAddressSpace,
) -> Result<(), VmError> {
    if let Some(regions) = aspace.regions {
        regions.release();
    }
    // SAFETY: the unpublished owner was consumed and its data pages detached.
    vm_result(unsafe { arch_destroy_user_address_space(aspace.root_pa) })
}

/// Destroy an owned user root and its page-table frames.
///
/// The operation consumes `aspace`, may return frames to the allocator, and
/// must not run in an IRQ or scheduler fast path.
///
/// # Arguments
///
/// * `aspace` - Unique root owner being permanently destroyed.
///
/// # Returns
///
/// Returns `Ok(())` after the architecture backend released the root.
///
/// # Errors
///
/// Returns backend teardown failures as [`VmError`]. On error, ownership has
/// still been consumed and callers must not reuse the ID as a live root.
///
/// # Safety
///
/// The caller must ensure no scheduler thread, mapping operation, or retained
/// architecture context can still reference this address space. The generic VM
/// layer rejects destruction while any CPU records the root as active.
pub(crate) unsafe fn destroy_user_address_space(
    aspace: OwnedUserAddressSpace,
) -> Result<(), VmError> {
    if CPU_USER_ADDRESS_SPACES
        .iter()
        .any(|state| state.installed.load(Ordering::Acquire) == aspace.id.root_pa())
    {
        return Err(VmError::ActiveAddressSpace);
    }
    if let Some(regions) = aspace.regions {
        regions.release();
    }
    // SAFETY: the caller retired all references and no CPU records this root.
    vm_result(unsafe { arch_destroy_user_address_space(aspace.id.root_pa()) })
}

/// Snapshot the current userspace execution root without scheduler ownership.
///
/// This O(1), allocation-free query does not lock, block, or alter IRQ state.
/// It is intended for syscall/trap usercopy where the active context cannot
/// change during validation and copying. The installed root remains protected
/// from destruction by the VM active record. Do not retain the ID across a
/// context handoff; it is not a lifetime-extending address-space reference.
///
/// # Returns
///
/// Returns the installed identity and immutable current CPU owner for a user
/// context, or `None` before CPU binding, after detach, or during kernel/idle
/// execution. Idle may retain a physical root without usercopy eligibility.
#[inline(always)]
pub(crate) fn current_user_address_space() -> Option<AddressSpaceId> {
    let cpu = cpu::current_id().ok()?;
    CPU_USER_ADDRESS_SPACES[cpu.index()].for_usercopy(cpu)
}

/// Check one current-user page through architecture translation permissions.
/// # Arguments
/// * `va` - Range-checked user address; no range may cross this page.
/// # Returns
/// Returns false without usercopy eligibility or user read permission.
/// This bounded syscall-context query allocates nothing and temporarily masks
/// local IRQs in the architecture hook. The caller cannot retain this result
/// across handoff; synchronous usercopy excludes heap mutation and handoff.
pub(crate) fn current_user_page_readable(va: VirtAddr) -> bool {
    current_user_address_space().is_some()
        // SAFETY: the active VM publication owns the installed root;
        // syscall usercopy cannot hand off between this check and the copy.
        && unsafe { arch_current_user_page_readable(va) != 0 }
}

/// Revoke usercopy eligibility while permanent idle retains the installed root.
///
/// Scheduler handoff calls this with IRQs excluded before returning into trusted
/// idle code. The operation is O(1), allocation-free, does not block or change
/// IRQ state, and neither changes the installed root nor releases the active-root lifetime.
///
/// # Returns
///
/// Returns `Ok(())` after revocation, including when no user root is installed.
///
/// # Errors
///
/// Returns [`VmError::WrongCpu`] before logical CPU binding.
pub(crate) fn retain_user_address_space_for_idle() -> Result<(), VmError> {
    let cpu = cpu::current_id().map_err(|_| VmError::WrongCpu)?;
    CPU_USER_ADDRESS_SPACES[cpu.index()]
        .user_access
        .store(false, Ordering::Release);
    Ok(())
}

/// Activate a user root for the current execution context.
///
/// This is bounded and allocation-free. Scheduler handoff calls it with local
/// IRQ exclusion; it must not block.
///
/// # Arguments
///
/// * `aspace` - Live root identity selected for the current user thread.
///
/// # Returns
///
/// Returns `Ok(())` after the architecture installed the root.
/// An already-active root is retained without a register write or
/// invalidation. The active record includes lazy retention during local idle.
///
/// # Errors
///
/// Returns [`VmError::WrongCpu`] when the executing CPU is not the immutable
/// owner, [`VmError::ActiveAddressSpace`] if another CPU already records this
/// root, or backend activation failures as [`VmError`].
///
/// # Safety
///
/// The caller must ensure `aspace` names a live owner and that replacing the
/// current root is valid for the active saved/live context.
pub(crate) unsafe fn activate_user_address_space(aspace: AddressSpaceId) -> Result<(), VmError> {
    let current_cpu = cpu::current_id().map_err(|_| VmError::WrongCpu)?;
    if current_cpu != aspace.owner_cpu() {
        return Err(VmError::WrongCpu);
    }
    let state = &CPU_USER_ADDRESS_SPACES[current_cpu.index()];
    if state.installed.load(Ordering::Acquire) == aspace.root_pa() {
        state.user_access.store(true, Ordering::Release);
        return Ok(());
    }
    if CPU_USER_ADDRESS_SPACES
        .iter()
        .enumerate()
        .any(|(index, state)| {
            index != current_cpu.index()
                && state.installed.load(Ordering::Acquire) == aspace.root_pa()
        })
    {
        return Err(VmError::ActiveAddressSpace);
    }
    state.user_access.store(false, Ordering::Release);
    // SAFETY: ownership checked above, with local handoff serialized.
    vm_result(unsafe { arch_activate_user_address_space(aspace.root_pa()) })?;
    state.installed.store(aspace.root_pa(), Ordering::Release);
    state.user_access.store(true, Ordering::Release);
    Ok(())
}

/// Clear the current user root for kernel-thread execution.
///
/// This is bounded and allocation-free. Scheduler handoff calls it with local
/// IRQ exclusion; it must not block.
///
/// # Returns
///
/// Returns `Ok(())` after the architecture cleared the root.
/// An already-clear CPU is a no-op; publication follows completed invalidation.
///
/// # Errors
///
/// Returns [`VmError::WrongCpu`] before CPU registration or backend clearing
/// failures as [`VmError`].
///
/// # Safety
///
/// The caller must ensure the active context will not resume userspace until a
/// valid user address space is activated again.
pub(crate) unsafe fn clear_user_address_space() -> Result<(), VmError> {
    let current_cpu = cpu::current_id().map_err(|_| VmError::WrongCpu)?;
    let state = &CPU_USER_ADDRESS_SPACES[current_cpu.index()];
    state.user_access.store(false, Ordering::Release);
    if state.installed.load(Ordering::Acquire) == NO_ACTIVE_USER_ROOT {
        return Ok(());
    }
    // SAFETY: current user access is revoked and handoff is serialized.
    vm_result(unsafe { arch_clear_user_address_space() })?;
    state
        .installed
        .store(NO_ACTIVE_USER_ROOT, Ordering::Release);
    Ok(())
}

/// Read the kernel contract's architecture root-write counter.
/// # Returns
/// Diagnostic count without allocation, blocking or IRQ changes.
#[cfg(feature = "qemu-test-kernel-runtime")]
pub(crate) fn user_root_writes_for_test() -> u64 {
    // SAFETY: test-only atomic observation.
    unsafe { arch_user_root_writes_for_test() }
}

fn vm_result(code: u64) -> Result<(), VmError> {
    Err(match code {
        0 => return Ok(()),
        1 => VmError::NotInitialized,
        2 => VmError::InvalidRange,
        3 => VmError::NotAligned,
        4 => VmError::NotKernelVa,
        5 => VmError::AlreadyMapped,
        6 => VmError::MissingMapping,
        7 => VmError::OutOfFrames,
        _ => VmError::Unsupported,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usercopy_snapshot_requires_user_execution_not_only_an_installed_root() {
        let cpu = CpuId::from_index(0).unwrap();
        let state = CpuUserAddressSpace::new();
        assert_eq!(state.for_usercopy(cpu), None);
        state.installed.store(0x1000, Ordering::Release);
        assert_eq!(state.for_usercopy(cpu), None);
        state.user_access.store(true, Ordering::Release);
        let id = state.for_usercopy(cpu).unwrap();
        assert_eq!(id.root_pa(), 0x1000);
        assert_eq!(id.owner_cpu(), cpu);

        // Retaining an idle root revokes user access, not installed lifetime.
        state.user_access.store(false, Ordering::Release);
        assert_eq!(state.for_usercopy(cpu), None);
        assert_eq!(state.installed.load(Ordering::Acquire), 0x1000);
        state.user_access.store(true, Ordering::Release);
        assert_eq!(state.for_usercopy(cpu), Some(id));

        state.user_access.store(false, Ordering::Release);
        state
            .installed
            .store(NO_ACTIVE_USER_ROOT, Ordering::Release);
        assert_eq!(state.for_usercopy(cpu), None);
    }

    #[test]
    fn root_replacement_is_not_exposed_before_user_publication() {
        let cpu = CpuId::from_index(2).unwrap();
        let state = CpuUserAddressSpace::new();
        state.installed.store(0x1000, Ordering::Release);
        state.user_access.store(true, Ordering::Release);
        state.user_access.store(false, Ordering::Release);
        // A failed backend activation must not re-enable user access.
        assert_eq!(state.for_usercopy(cpu), None);
        state.installed.store(0x2000, Ordering::Release);
        assert_eq!(state.for_usercopy(cpu), None);
        state.user_access.store(true, Ordering::Release);
        let id = state.for_usercopy(cpu).unwrap();
        assert_eq!(id.root_pa(), 0x2000);
        assert_eq!(id.owner_cpu(), cpu);
        assert_eq!(CpuUserAddressSpace::new().for_usercopy(cpu), None);
    }
}
