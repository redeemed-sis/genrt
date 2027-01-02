//! High virtual address/direct-map часть MMU.
//!
//! Этот модуль владеет моделью `HVA = PA + KERNEL_HVA_OFFSET`, AArch64
//! descriptor layout и post-init TTBR1 page-table mutation API. В PTE всегда
//! пишется physical address; HVA используется только для разыменования backing
//! memory page tables.

use core::{
    ptr::{addr_of, addr_of_mut, read_volatile, write_volatile},
    sync::atomic::{AtomicBool, Ordering},
};

use kernel::memory::{PAGE_SIZE, PhysAddr, VirtAddr};

pub const KERNEL_HVA_OFFSET: usize = 0xffff_0000_0000_0000;

// Первый этап использует 2 MiB block descriptors на L2:
// L0 -> L1 table -> L2 table -> 2 MiB blocks.
pub(super) const BLOCK_SIZE_2M: usize = 2 * 1024 * 1024;
pub(super) const TABLE_ENTRIES: usize = 512;
const LOWER_VA_LIMIT: usize = 1usize << 48;

// Биты AArch64 stage-1 descriptors. В PTE всегда хранится PA, не HVA.
pub(super) const DESC_VALID: u64 = 1 << 0;
pub(super) const DESC_TABLE: u64 = 1 << 1;
pub(super) const DESC_AF: u64 = 1 << 10;
const DESC_NG: u64 = 1 << 11;
pub(super) const DESC_PXN: u64 = 1 << 53;
pub(super) const DESC_UXN: u64 = 1 << 54;
const DESC_AP_USER: u64 = 1 << 6;
// Software-only leaf bit; distinct from hardware cache shareability.
const DESC_SW_SHARED: u64 = 1 << 55;
const DESC_RESERVED: u64 = 1 << 56;
const DESC_AP_RO: u64 = 1 << 7;
pub(super) const DESC_SH_INNER: u64 = 0b11 << 8;
pub(super) const DESC_ADDR_MASK: u64 = 0x0000_ffff_ffff_f000;

// AttrIndx в block descriptors:
//   0 -> Device-nGnRnE;
//   1 -> Normal Write-Back Read/Write Allocate;
//   2 -> Normal Non-Cacheable.
pub(super) const ATTR_DEVICE_NG_RN_E: u64 = 0;
pub(super) const ATTR_NORMAL_WB: u64 = 1;
pub(super) const ATTR_NORMAL_NC: u64 = 2;

#[repr(C, align(4096))]
pub(super) struct PageTable {
    entries: [u64; TABLE_ENTRIES],
}

impl PageTable {
    pub(super) const fn new() -> Self {
        Self {
            entries: [0; TABLE_ENTRIES],
        }
    }

    /// Очистить page table после MMU enable. `table` уже является HVA pointer.
    pub(super) unsafe fn clear_high(table: *mut Self) {
        let entries = unsafe { addr_of_mut!((*table).entries) as *mut u64 };
        let mut index = 0usize;
        while index < TABLE_ENTRIES {
            unsafe { write_volatile(entries.add(index), 0) };
            index += 1;
        }
    }

    /// Volatile read descriptor из high-mapped page table.
    pub(super) unsafe fn read(table: *mut Self, index: usize) -> u64 {
        let entries = unsafe { addr_of!((*table).entries) as *const u64 };
        unsafe { read_volatile(entries.add(index)) }
    }

    /// Volatile write descriptor в high-mapped page table.
    pub(super) unsafe fn write(table: *mut Self, index: usize, value: u64) {
        let entries = unsafe { addr_of_mut!((*table).entries) as *mut u64 };
        unsafe { write_volatile(entries.add(index), value) };
    }

    /// True when every descriptor is invalid. Used before reclaiming dynamic
    /// page-table frames on unmap.
    pub(super) unsafe fn is_empty_high(table: *mut Self) -> bool {
        let mut index = 0usize;
        while index < TABLE_ENTRIES {
            if unsafe { Self::read(table, index) } != 0 {
                return false;
            }
            index += 1;
        }
        true
    }
}

#[derive(Copy, Clone)]
struct MappedPageTable {
    table: *mut PageTable,
}

impl MappedPageTable {
    fn from_pa(pa: PhysAddr) -> Self {
        Self {
            table: phys_to_hva(pa) as *mut PageTable,
        }
    }

    fn clear(self) {
        unsafe { PageTable::clear_high(self.table) };
    }

    fn read(self, index: usize) -> u64 {
        unsafe { PageTable::read(self.table, index) }
    }

    fn write(self, index: usize, value: u64) {
        unsafe { PageTable::write(self.table, index, value) };
    }

    fn install_table(self, index: usize, child_pa: PhysAddr) {
        self.write(index, table_desc(child_pa));
    }

    fn is_empty(self) -> bool {
        unsafe { PageTable::is_empty_high(self.table) }
    }
}

static RUNTIME_TABLES_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Save physical roots of initial boot page tables for high-side VM API.
pub(super) unsafe fn save_boot_roots(_ttbr0_l0: usize, _ttbr1_l0: usize) {
    // The live roots are read from TTBRx_EL1, not mirrored in global software
    // state. This boot publication only marks runtime mutation unavailable.
    RUNTIME_TABLES_ACTIVE.store(false, Ordering::Release);
}

fn runtime_tables_active() -> bool {
    RUNTIME_TABLES_ACTIVE.load(Ordering::Acquire)
}

fn require_runtime_tables() -> Result<(), VmError> {
    if runtime_tables_active() {
        Ok(())
    } else {
        Err(VmError::NotInitialized)
    }
}

/// Current physical root of TTBR0 L0 table.
fn ttbr0_l0_pa() -> usize {
    read_ttbr0() & DESC_ADDR_MASK as usize
}

/// Current physical root of TTBR1 L0 table.
fn ttbr1_l0_pa() -> usize {
    read_ttbr1() & DESC_ADDR_MASK as usize
}

/// Runtime PA -> high direct-map VA conversion.
#[inline(always)]
pub fn phys_to_hva(pa: usize) -> usize {
    pa.wrapping_add(KERNEL_HVA_OFFSET)
}

/// Runtime high direct-map VA -> PA conversion.
#[inline(always)]
pub fn hva_to_phys(va: usize) -> usize {
    va.wrapping_sub(KERNEL_HVA_OFFSET)
}

/// Memory attribute, выбираемый через AttrIndx в descriptor.
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum VmMemoryAttr {
    /// Device-nGnRnE: строго упорядоченный MMIO без gather/reorder/early ack.
    DeviceNgRnE = 0,
    /// Normal WB RA/WA: обычная кэшируемая RAM.
    NormalWriteBack = 1,
    /// Normal Non-Cacheable: зарезервировано для специальных regions.
    NormalNonCacheable = 2,
}

/// Portable flags уровня VM API. Они транслируются в AArch64 descriptor bits:
/// - WRITE отсутствует => AP[2] read-only;
/// - USER присутствует => AP[1] EL0 allowed;
/// - GLOBAL отсутствует => nG;
/// - EXECUTE отсутствует => PXN|UXN.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct VmFlags(u64);

impl VmFlags {
    pub const WRITE: Self = Self(1 << 1);
    pub const EXECUTE: Self = Self(1 << 2);
    pub const USER: Self = Self(1 << 3);
    pub const GLOBAL: Self = Self(1 << 4);

    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    pub const fn contains(self, rhs: Self) -> bool {
        (self.0 & rhs.0) == rhs.0
    }
}

#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct UserMapFlags(u64);

impl UserMapFlags {
    pub const SHARED: Self = Self(1 << 3);
    pub const WRITE: Self = Self(1 << 1);
    pub const EXECUTE: Self = Self(1 << 2);

    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    pub const fn contains(self, rhs: Self) -> bool {
        (self.0 & rhs.0) == rhs.0
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct UserMappingInfo {
    pub pa: PhysAddr,
    pub user: bool,
    pub readable: bool,
    pub writable: bool,
    pub executable: bool,
    pub shared: bool,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum VmError {
    NotInitialized,
    InvalidRange,
    NotAligned,
    NotKernelVa,
    AlreadyMapped,
    MissingMapping,
    OutOfFrames,
    Unsupported,
}

pub(super) fn vm_error_code(err: VmError) -> u64 {
    match err {
        VmError::NotInitialized => 1,
        VmError::InvalidRange => 2,
        VmError::NotAligned => 3,
        VmError::NotKernelVa => 4,
        VmError::AlreadyMapped => 5,
        VmError::MissingMapping => 6,
        VmError::OutOfFrames => 7,
        VmError::Unsupported => 8,
    }
}

pub(super) fn vm_attr_from_code(code: u32) -> Result<VmMemoryAttr, VmError> {
    match code {
        0 => Ok(VmMemoryAttr::DeviceNgRnE),
        1 => Ok(VmMemoryAttr::NormalWriteBack),
        2 => Ok(VmMemoryAttr::NormalNonCacheable),
        _ => Err(VmError::Unsupported),
    }
}

/// Direct-map PA -> VA helper для arch-side callers.
pub(super) fn phys_to_virt(pa: PhysAddr) -> VirtAddr {
    phys_to_hva(pa)
}

/// Быстрый direct-map VA -> PA. Не ходит в page tables и проверяет только high
/// direct-map half-space.
pub(super) fn virt_to_phys_direct(va: VirtAddr) -> Option<PhysAddr> {
    (va >= KERNEL_HVA_OFFSET).then_some(hva_to_phys(va))
}

/// Page-table translation для TTBR1 kernel VA.
///
/// Сейчас поддерживаются только L2 block descriptors, поэтому результат
/// вычисляется как `block_pa + offset_in_2MiB`.
pub(super) fn translate_kernel_va(va: VirtAddr) -> Option<PhysAddr> {
    if !is_kernel_va(va) {
        return None;
    }

    let root = ttbr1_l0_pa();
    if root == 0 {
        return None;
    }

    let l0 = MappedPageTable::from_pa(root);
    let l0e = l0.read(l0_index(va));
    if !is_table_desc(l0e) {
        return None;
    }
    let l1 = MappedPageTable::from_pa(desc_pa(l0e));
    let l1e = l1.read(l1_index(va));
    if !is_table_desc(l1e) {
        return None;
    }
    let l2 = MappedPageTable::from_pa(desc_pa(l1e));
    let l2e = l2.read(l2_index(va));
    if !is_block_desc(l2e) {
        return None;
    }

    Some(desc_pa(l2e) + (va & (BLOCK_SIZE_2M - 1)))
}

/// Map 2 MiB-aligned TTBR1 kernel region.
///
/// PTE получает physical address `pa`; page-table memory разыменовывается через
/// high direct-map alias. При необходимости новые L1/L2 tables берутся из
/// generic frame allocator как physical frames.
pub(super) unsafe fn map_kernel_region(
    va: VirtAddr,
    pa: PhysAddr,
    size: usize,
    attr: VmMemoryAttr,
    flags: VmFlags,
) -> Result<(), VmError> {
    require_runtime_tables()?;
    validate_kernel_region(va, pa, size)?;

    let mut preflight_offset = 0usize;
    while preflight_offset < size {
        ensure_kernel_block_unmapped(va + preflight_offset)?;
        preflight_offset += BLOCK_SIZE_2M;
    }

    let mut offset = 0usize;
    while offset < size {
        let current_va = va + offset;
        let current_pa = pa + offset;
        let l2 = match ensure_l2_table(current_va) {
            Ok(l2) => l2,
            Err(err) => {
                rollback_kernel_map(va, offset);
                return Err(err);
            }
        };
        let index = l2_index(current_va);
        debug_assert_eq!(l2.read(index) & DESC_VALID, 0);
        l2.write(index, block_desc(current_pa, attr_to_index(attr), flags));
        offset += BLOCK_SIZE_2M;
    }

    unsafe { flush_tlb_all() };
    Ok(())
}

/// Unmap 2 MiB-aligned TTBR1 kernel region.
pub(super) unsafe fn unmap_kernel_region(va: VirtAddr, size: usize) -> Result<(), VmError> {
    require_runtime_tables()?;
    validate_kernel_va_size(va, size)?;

    validate_existing_kernel_blocks(va, size)?;

    let mut offset = 0usize;
    while offset < size {
        let current_va = va + offset;
        let l2 = existing_l2_table(current_va)
            .unwrap_or_else(|| panic!("MMU: preflight mapping disappeared"));
        let index = l2_index(current_va);
        debug_assert!(is_block_desc(l2.read(index)));
        l2.write(index, 0);
        offset += BLOCK_SIZE_2M;
    }

    unsafe { flush_tlb_all() };
    // Leaf descriptors are invalidated before parent tables are detached.
    // Each detached parent is globally invalidated before its backing frame is
    // returned to the allocator.
    let mut reclaim_offset = 0usize;
    while reclaim_offset < size {
        reclaim_detached_tables_for_va(va + reclaim_offset);
        reclaim_offset += BLOCK_SIZE_2M;
    }
    Ok(())
}

/// Change protection flags for an existing 2 MiB block mapping.
///
/// Для break-before-make сначала сбрасываем descriptor, делаем TLBI, затем
/// записываем новый descriptor с тем же PA и AttrIndx.
pub(super) unsafe fn protect_kernel_region(
    va: VirtAddr,
    size: usize,
    flags: VmFlags,
) -> Result<(), VmError> {
    require_runtime_tables()?;
    validate_kernel_va_size(va, size)?;

    validate_existing_kernel_blocks(va, size)?;

    // Preflight guarantees that no fallible exit remains once mutation starts.
    // Apply BBM per descriptor so its original PA and AttrIndx stay available
    // without allocating temporary storage under the VM writer lock.
    let mut offset = 0usize;
    while offset < size {
        let current_va = va + offset;
        let l2 = existing_l2_table(current_va)
            .unwrap_or_else(|| panic!("MMU: preflight mapping disappeared"));
        let index = l2_index(current_va);
        let old = l2.read(index);
        debug_assert!(is_block_desc(old));
        let attr = (old >> 2) & 0b111;
        let pa = desc_pa(old);
        l2.write(index, 0);
        unsafe { flush_tlb_all() };
        l2.write(index, block_desc(pa, attr, flags));
        offset += BLOCK_SIZE_2M;
    }

    unsafe { flush_tlb_all() };
    Ok(())
}

/// Удалить temporary TTBR0 identity mapping.
///
/// Безопасно вызывать только после high jump, high SP, high VBAR, high MMIO и
/// после перевода всех physical dereference boundaries на HVA.
pub(super) unsafe fn drop_boot_identity_mapping() -> Result<(), VmError> {
    let root = ttbr0_l0_pa();
    if root == 0 {
        return Ok(());
    }

    MappedPageTable::from_pa(root).clear();
    unsafe { flush_tlb_all() };
    Ok(())
}

/// Replace boot-owned TTBR tables with allocator-owned runtime tables.
///
/// This runs after `kernel::memory::init()`, when the generic frame allocator is
/// ready. From this point on, TTBR1 intermediate tables are normal physical
/// frames and can be reclaimed by `unmap_kernel_region()`. TTBR0 is explicitly
/// cleared until userspace/per-process address spaces exist.
pub(super) unsafe fn switch_to_runtime_kernel_tables() -> Result<(), VmError> {
    if runtime_tables_active() {
        return Ok(());
    }

    let platform = RuntimePlatformMap::from_platform_info(
        crate::platform::info().ok_or(VmError::NotInitialized)?,
    )?;
    let mut l0_frame = OwnedTableFrame::alloc()?;
    let mut l1_frame = OwnedTableFrame::alloc()?;
    // RAM and peripherals may occupy the same 1 GiB L1 slot (BCM2837).
    // Reuse that L2 table instead of replacing the RAM table's descriptor.
    let ram_index = l1_index(phys_to_hva(platform.ram.start));
    let irq_index = l1_index(phys_to_hva(platform.irq.start));
    let device_mmio_index = l1_index(phys_to_hva(platform.device_mmio.start));
    let mut l2_irq_frame = if irq_index == ram_index {
        None
    } else {
        Some(OwnedTableFrame::alloc()?)
    };
    let mut l2_device_mmio_frame =
        if device_mmio_index == ram_index || device_mmio_index == irq_index {
            None
        } else {
            Some(OwnedTableFrame::alloc()?)
        };
    let mut l2_ram_frame = OwnedTableFrame::alloc()?;

    let l0 = l0_frame.table();
    let l1 = l1_frame.table();
    let l2_ram = l2_ram_frame.table();
    let l2_irq = l2_irq_frame
        .as_ref()
        .map(OwnedTableFrame::table)
        .unwrap_or(l2_ram);
    let l2_device_mmio = l2_device_mmio_frame
        .as_ref()
        .map(OwnedTableFrame::table)
        .unwrap_or(if device_mmio_index == ram_index {
            l2_ram
        } else {
            l2_irq
        });

    l0.clear();
    l1.clear();
    l2_irq.clear();
    if let Some(frame) = l2_device_mmio_frame.as_ref() {
        frame.table().clear();
    }
    l2_ram.clear();

    let high_ram = phys_to_hva(platform.ram.start);
    let high_irq = phys_to_hva(platform.irq.start);
    let high_device_mmio = phys_to_hva(platform.device_mmio.start);
    l0.install_table(l0_index(high_ram), l1_frame.pa());
    l1.install_table(l1_index(high_ram), l2_ram_frame.pa());
    if let Some(frame) = l2_irq_frame.as_ref() {
        l1.install_table(l1_index(high_irq), frame.pa());
    }
    if let Some(frame) = l2_device_mmio_frame.as_ref() {
        l1.install_table(l1_index(high_device_mmio), frame.pa());
    }
    map_l2_2m_blocks(
        l2_ram,
        high_ram,
        platform.ram.start,
        platform.ram.size,
        VmMemoryAttr::NormalWriteBack,
        VmFlags::from_bits((1 << 1) | (1 << 2) | (1 << 4)),
    );
    map_l2_2m_blocks(
        l2_irq,
        high_irq,
        platform.irq.start,
        platform.irq.size,
        VmMemoryAttr::DeviceNgRnE,
        VmFlags::from_bits((1 << 1) | (1 << 4)),
    );
    map_l2_2m_blocks(
        l2_device_mmio,
        high_device_mmio,
        platform.device_mmio.start,
        platform.device_mmio.size,
        VmMemoryAttr::DeviceNgRnE,
        VmFlags::from_bits((1 << 1) | (1 << 4)),
    );

    unsafe { install_runtime_ttbrs(l0_frame.pa()) };
    l0_frame.release();
    l1_frame.release();
    if let Some(frame) = l2_irq_frame.as_mut() {
        frame.release();
    }
    if let Some(frame) = l2_device_mmio_frame.as_mut() {
        frame.release();
    }
    l2_ram_frame.release();
    RUNTIME_TABLES_ACTIVE.store(true, Ordering::Release);
    Ok(())
}

pub(super) fn create_user_address_space() -> Result<PhysAddr, VmError> {
    require_runtime_tables()?;

    let mut root = OwnedTableFrame::alloc()?;
    root.table().clear();
    Ok(root.release())
}

pub(super) unsafe fn destroy_user_address_space(root_pa: PhysAddr) -> Result<(), VmError> {
    require_runtime_tables()?;
    if root_pa == 0 {
        return Err(VmError::InvalidRange);
    }

    if ttbr0_l0_pa() == root_pa {
        return Err(VmError::InvalidRange);
    }

    let l0 = MappedPageTable::from_pa(root_pa);
    let mut l0i = 0usize;
    while l0i < TABLE_ENTRIES {
        let l0e = l0.read(l0i);
        if is_table_desc(l0e) {
            let l1_pa = desc_pa(l0e);
            let l1 = MappedPageTable::from_pa(l1_pa);
            let mut l1i = 0usize;
            while l1i < TABLE_ENTRIES {
                let l1e = l1.read(l1i);
                if is_table_desc(l1e) {
                    let l2_pa = desc_pa(l1e);
                    let l2 = MappedPageTable::from_pa(l2_pa);
                    let mut l2i = 0usize;
                    while l2i < TABLE_ENTRIES {
                        let l2e = l2.read(l2i);
                        if is_table_desc(l2e) {
                            kernel::memory::free_frame(desc_pa(l2e));
                        }
                        l2i += 1;
                    }
                    kernel::memory::free_frame(l2_pa);
                }
                l1i += 1;
            }
            kernel::memory::free_frame(l1_pa);
        }
        l0i += 1;
    }

    kernel::memory::free_frame(root_pa);
    Ok(())
}

/// Prepare an absent page without publishing a usable translation.
/// # Safety
/// Caller owns this root and must later install or retire the reservation.
pub(super) unsafe fn reserve_user_page(root_pa: PhysAddr, va: VirtAddr) -> Result<(), VmError> {
    require_runtime_tables()?;
    validate_user_page(va, 0)?;
    let table = ensure_user_l3_table(root_pa, va)?;
    let index = l3_index(va);
    if table.read(index) != 0 {
        return Err(VmError::AlreadyMapped);
    }
    // Invalid to hardware; other reservations in the same table keep it
    // reachable until they too have been committed or retired.
    table.write(index, DESC_RESERVED);
    Ok(())
}

/// Install one absent leaf. The caller synchronizes the complete batch before
/// allowing access to a live root, or unmaps the partial batch on failure.
pub(super) unsafe fn map_user_page(
    root_pa: PhysAddr,
    va: VirtAddr,
    pa: PhysAddr,
    flags: UserMapFlags,
) -> Result<(), VmError> {
    require_runtime_tables()?;
    validate_user_page(va, pa)?;

    let l3 = ensure_user_l3_table(root_pa, va)?;
    let index = l3_index(va);
    if l3.read(index) & DESC_VALID != 0 {
        return Err(VmError::AlreadyMapped);
    }

    unsafe { crate::platform::prepare_user_page(pa, flags.contains(UserMapFlags::EXECUTE)) };
    l3.write(index, user_page_desc(pa, flags));
    Ok(())
}

/// Publish descriptor changes on the sole CPU that can walk this root.
/// Inactive roots are synchronized on activation instead.
/// # Safety
/// The caller owns the root exclusively and cannot hand off during the edit.
pub(super) unsafe fn sync_user_mappings(root_pa: PhysAddr) {
    if ttbr0_l0_pa() == root_pa {
        // SAFETY: the owner must also invalidate cached intermediate walks.
        // Returning to the same root will not trigger another activation.
        unsafe { flush_tlb_local() };
    }
}

/// Invalidate one leaf while retaining its frame address for the second pass.
/// # Safety
/// Caller owns the root and excludes handoff through sync and reclamation.
pub(super) unsafe fn retire_user_page(root_pa: PhysAddr, va: VirtAddr) {
    let (tables, indices) = user_walk(root_pa, va, false);
    let leaf = tables[3].read(l3_index(va));
    assert!(is_page_desc(leaf) || leaf == DESC_RESERVED);
    let retired = if leaf == DESC_RESERVED {
        DESC_TABLE
    } else {
        leaf & !DESC_VALID
    };
    tables[3].write(l3_index(va), retired);
    // Retire empty parents in the same TLB batch. Nonzero invalid
    // descriptors keep the walk available to the software reclaimer.
    for level in (0..3).rev() {
        let child = tables[level + 1];
        if (0..TABLE_ENTRIES).any(|i| {
            let entry = child.read(i);
            entry & DESC_VALID != 0 || entry == DESC_RESERVED
        }) {
            break;
        }
        let parent = tables[level];
        let index = indices[level];
        parent.write(index, parent.read(index) & !DESC_VALID);
    }
}

fn user_walk(root_pa: PhysAddr, va: VirtAddr, retired: bool) -> ([MappedPageTable; 4], [usize; 3]) {
    let indices = [l0_index(va), l1_index(va), l2_index(va)];
    let mut tables = [MappedPageTable::from_pa(root_pa); 4];
    for (level, index) in indices.into_iter().enumerate() {
        let desc = tables[level].read(index);
        assert!(is_table_desc(desc) || (retired && desc & DESC_TABLE != 0));
        tables[level + 1] = MappedPageTable::from_pa(desc_pa(desc));
    }
    (tables, indices)
}

/// # Safety
/// The owner has synchronized all retired leaves and their parent tables.
pub(super) unsafe fn reclaim_user_page(root_pa: PhysAddr, va: VirtAddr) -> PhysAddr {
    let (tables, indices) = user_walk(root_pa, va, true);
    let leaf = tables[3].read(l3_index(va));
    assert_eq!(leaf & (DESC_VALID | DESC_TABLE), DESC_TABLE);
    tables[3].write(l3_index(va), 0);
    for level in (0..3).rev() {
        if !tables[level + 1].is_empty() {
            break;
        }
        let parent = tables[level];
        let desc = parent.read(indices[level]);
        assert_eq!(desc & DESC_VALID, 0);
        parent.write(indices[level], 0);
        kernel::memory::free_frame(desc_pa(desc));
    }
    desc_pa(leaf)
}

pub(super) fn translate_user_va(root_pa: PhysAddr, va: VirtAddr) -> Option<PhysAddr> {
    query_user_mapping(root_pa, va).map(|info| info.pa)
}

pub(super) fn query_user_mapping(root_pa: PhysAddr, va: VirtAddr) -> Option<UserMappingInfo> {
    let desc = lookup_user_page_desc(root_pa, va)?;
    Some(user_mapping_info_from_desc(desc, va))
}

pub(super) unsafe fn activate_user_address_space(root_pa: PhysAddr) -> Result<(), VmError> {
    require_runtime_tables()?;
    if root_pa == 0 {
        return Err(VmError::InvalidRange);
    }
    if ttbr0_l0_pa() == root_pa {
        return Ok(());
    }

    unsafe {
        dsb_sy();
        set_ttbr0(root_pa);
        flush_tlb_local();
    }
    #[cfg(feature = "qemu-test-kernel-runtime")]
    USER_ROOT_WRITES.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

pub(super) unsafe fn clear_user_address_space() -> Result<(), VmError> {
    require_runtime_tables()?;
    if ttbr0_l0_pa() == 0 {
        return Ok(());
    }
    unsafe {
        dsb_sy();
        clear_ttbr0();
        flush_tlb_local();
    }
    #[cfg(feature = "qemu-test-kernel-runtime")]
    USER_ROOT_WRITES.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

#[cfg(feature = "qemu-test-kernel-runtime")]
static USER_ROOT_WRITES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Observe actual runtime TTBR0 writes for the single-CPU QEMU contract.
///
/// # Returns
///
/// Returns the number of writes paired with local invalidation. This test-only
/// atomic read does not allocate, block, or change IRQ or VM state.
#[cfg(feature = "qemu-test-kernel-runtime")]
#[unsafe(no_mangle)]
pub extern "C" fn arch_user_root_writes_for_test() -> u64 {
    USER_ROOT_WRITES.load(Ordering::Relaxed)
}

#[derive(Copy, Clone)]
struct RuntimePlatformMap {
    ram: AlignedMapRange,
    irq: AlignedMapRange,
    device_mmio: AlignedMapRange,
}

impl RuntimePlatformMap {
    fn from_platform_info(platform: &crate::platform::PlatformInfo) -> Result<Self, VmError> {
        let ram = aligned_range_from_device(platform.ram)?;
        let device_mmio = aligned_range_from_device(platform.device_mmio)?;
        let (primary, secondary) = platform.interrupts.ranges();
        let mut irq = aligned_range_from_device(primary)?;
        if let Some(secondary) = secondary {
            irq = irq.cover(aligned_range_from_device(secondary)?)?;
        }

        Ok(Self {
            ram,
            irq,
            device_mmio,
        })
    }
}

#[derive(Copy, Clone)]
struct AlignedMapRange {
    start: PhysAddr,
    size: usize,
}

impl AlignedMapRange {
    fn cover(self, rhs: Self) -> Result<Self, VmError> {
        let start = self.start.min(rhs.start);
        let end = self
            .end()
            .ok_or(VmError::InvalidRange)?
            .max(rhs.end().ok_or(VmError::InvalidRange)?);
        Ok(Self {
            start,
            size: end.checked_sub(start).ok_or(VmError::InvalidRange)?,
        })
    }

    fn end(self) -> Option<PhysAddr> {
        self.start.checked_add(self.size)
    }
}

fn aligned_range_from_device(
    range: crate::platform::DeviceRange,
) -> Result<AlignedMapRange, VmError> {
    if !range.is_present() {
        return Err(VmError::InvalidRange);
    }

    let start = align_down_2m(range.start as usize);
    let raw_end = (range.start as usize)
        .checked_add(range.size as usize)
        .ok_or(VmError::InvalidRange)?;
    let end = align_up_2m(raw_end)?;
    Ok(AlignedMapRange {
        start,
        size: end.checked_sub(start).ok_or(VmError::InvalidRange)?,
    })
}

/// High-side table descriptor builder для post-init VM API.
#[inline(always)]
const fn table_desc(pa: usize) -> u64 {
    (pa as u64 & DESC_ADDR_MASK) | DESC_VALID | DESC_TABLE
}

/// High-side L2 block descriptor builder.
///
/// Биты доступа формируются из `VmFlags`, но PA остается физическим адресом.
#[inline(always)]
const fn block_desc(pa: usize, attr_index: u64, flags: VmFlags) -> u64 {
    let mut desc = (pa as u64 & DESC_ADDR_MASK) | DESC_VALID | DESC_AF | (attr_index << 2);
    if attr_index == ATTR_NORMAL_WB || attr_index == ATTR_NORMAL_NC {
        desc |= DESC_SH_INNER;
    }
    if !flags.contains(VmFlags::WRITE) {
        desc |= DESC_AP_RO;
    }
    if flags.contains(VmFlags::USER) {
        desc |= DESC_AP_USER;
    }
    if !flags.contains(VmFlags::GLOBAL) {
        desc |= DESC_NG;
    }
    if !flags.contains(VmFlags::EXECUTE) {
        desc |= DESC_PXN | DESC_UXN;
    }
    desc
}

/// High-side L3 page descriptor for TTBR0 user mappings.
///
/// User text is EL0 executable but PXN, so EL1 cannot accidentally execute it.
/// User data/stack is UXN|PXN. All user pages are non-global.
#[inline(always)]
const fn user_page_desc(pa: usize, flags: UserMapFlags) -> u64 {
    let mut desc = (pa as u64 & DESC_ADDR_MASK)
        | DESC_VALID
        | DESC_TABLE
        | DESC_AF
        | DESC_SH_INNER
        | DESC_AP_USER
        | DESC_NG
        | (ATTR_NORMAL_WB << 2);

    if flags.contains(UserMapFlags::SHARED) {
        desc |= DESC_SW_SHARED;
    }
    if !flags.contains(UserMapFlags::WRITE) {
        desc |= DESC_AP_RO;
    }
    if flags.contains(UserMapFlags::EXECUTE) {
        desc |= DESC_PXN;
    } else {
        desc |= DESC_PXN | DESC_UXN;
    }
    desc
}

/// L0 index for 4 KiB granule, 48-bit VA: bits [47:39].
#[inline(always)]
pub(super) const fn l0_index(va: usize) -> usize {
    (va >> 39) & 0x1ff
}

/// L1 index for 4 KiB granule: bits [38:30].
#[inline(always)]
pub(super) const fn l1_index(va: usize) -> usize {
    (va >> 30) & 0x1ff
}

/// L2 index for 2 MiB block mappings: bits [29:21].
#[inline(always)]
pub(super) const fn l2_index(va: usize) -> usize {
    (va >> 21) & 0x1ff
}

/// L3 index for 4 KiB page mappings: bits [20:12].
#[inline(always)]
const fn l3_index(va: usize) -> usize {
    (va >> 12) & 0x1ff
}

fn validate_kernel_region(va: VirtAddr, pa: PhysAddr, size: usize) -> Result<(), VmError> {
    validate_kernel_va_size(va, size)?;
    if pa & (BLOCK_SIZE_2M - 1) != 0 {
        return Err(VmError::NotAligned);
    }
    Ok(())
}

// VM API первого этапа deliberately narrow: только kernel VA, только 2 MiB
// alignment/size. Это держит page-table mutation auditable до появления
// полноценного VM subsystem.
fn validate_kernel_va_size(va: VirtAddr, size: usize) -> Result<(), VmError> {
    if size == 0 {
        return Err(VmError::InvalidRange);
    }
    if !is_kernel_va(va) {
        return Err(VmError::NotKernelVa);
    }
    if va & (BLOCK_SIZE_2M - 1) != 0 || size & (BLOCK_SIZE_2M - 1) != 0 {
        return Err(VmError::NotAligned);
    }
    Ok(())
}

fn validate_user_page(va: VirtAddr, pa: PhysAddr) -> Result<(), VmError> {
    if !is_user_va(va) {
        return Err(VmError::InvalidRange);
    }
    if va & (PAGE_SIZE - 1) != 0 || pa & (PAGE_SIZE - 1) != 0 {
        return Err(VmError::NotAligned);
    }
    Ok(())
}

const fn align_down_2m(addr: usize) -> usize {
    addr & !(BLOCK_SIZE_2M - 1)
}

fn align_up_2m(addr: usize) -> Result<usize, VmError> {
    if addr & (BLOCK_SIZE_2M - 1) == 0 {
        Ok(addr)
    } else {
        align_down_2m(addr)
            .checked_add(BLOCK_SIZE_2M)
            .ok_or(VmError::InvalidRange)
    }
}

#[inline(always)]
fn is_kernel_va(va: VirtAddr) -> bool {
    va >= KERNEL_HVA_OFFSET
}

#[inline(always)]
fn is_user_va(va: VirtAddr) -> bool {
    va < LOWER_VA_LIMIT
}

/// Найти или создать L2 table для TTBR1 VA.
///
/// Новые page-table frames выделяются как PA из generic frame allocator и
/// чистятся через HVA alias. В descriptors записывается именно PA.
fn ensure_l2_table(va: VirtAddr) -> Result<MappedPageTable, VmError> {
    let root = ttbr1_l0_pa();
    if root == 0 {
        return Err(VmError::NotInitialized);
    }

    let l0 = MappedPageTable::from_pa(root);
    let l0e = l0.read(l0_index(va));
    let l1 = if is_table_desc(l0e) {
        MappedPageTable::from_pa(desc_pa(l0e))
    } else if l0e & DESC_VALID == 0 {
        let pa = alloc_table_frame()?;
        let table = MappedPageTable::from_pa(pa);
        table.clear();
        l0.install_table(l0_index(va), pa);
        table
    } else {
        return Err(VmError::Unsupported);
    };

    let l1e = l1.read(l1_index(va));
    let l2 = if is_table_desc(l1e) {
        MappedPageTable::from_pa(desc_pa(l1e))
    } else if l1e & DESC_VALID == 0 {
        let pa = match alloc_table_frame() {
            Ok(pa) => pa,
            Err(err) => {
                reclaim_detached_tables_for_va(va);
                return Err(err);
            }
        };
        let table = MappedPageTable::from_pa(pa);
        table.clear();
        l1.install_table(l1_index(va), pa);
        table
    } else {
        return Err(VmError::Unsupported);
    };
    Ok(l2)
}

fn ensure_user_l3_table(root_pa: PhysAddr, va: VirtAddr) -> Result<MappedPageTable, VmError> {
    if root_pa == 0 {
        return Err(VmError::NotInitialized);
    }
    // Three levels at most. Build missing branches bottom-up: allocation
    // failure drops every new frame without publishing a partial path.
    fn descend(table: MappedPageTable, indices: &[usize]) -> Result<MappedPageTable, VmError> {
        let Some((&index, rest)) = indices.split_first() else {
            return Ok(table);
        };
        let entry = table.read(index);
        if is_table_desc(entry) {
            return descend(MappedPageTable::from_pa(desc_pa(entry)), rest);
        }
        if entry & DESC_VALID != 0 {
            return Err(VmError::Unsupported);
        }
        let mut frame = OwnedTableFrame::alloc()?;
        frame.table().clear();
        let leaf_table = descend(frame.table(), rest)?;
        // SAFETY: initialized child contents precede a live walker's access.
        unsafe { dsb_sy() };
        table.install_table(index, frame.release());
        Ok(leaf_table)
    }
    descend(
        MappedPageTable::from_pa(root_pa),
        &[l0_index(va), l1_index(va), l2_index(va)],
    )
}

fn lookup_user_page_desc(root_pa: PhysAddr, va: VirtAddr) -> Option<u64> {
    if root_pa == 0 || !is_user_va(va) {
        return None;
    }

    let l0 = MappedPageTable::from_pa(root_pa);
    let l0e = l0.read(l0_index(va));
    if !is_table_desc(l0e) {
        return None;
    }

    let l1 = MappedPageTable::from_pa(desc_pa(l0e));
    let l1e = l1.read(l1_index(va));
    if !is_table_desc(l1e) {
        return None;
    }

    let l2 = MappedPageTable::from_pa(desc_pa(l1e));
    let l2e = l2.read(l2_index(va));
    if !is_table_desc(l2e) {
        return None;
    }

    let l3 = MappedPageTable::from_pa(desc_pa(l2e));
    let l3e = l3.read(l3_index(va));
    is_page_desc(l3e).then_some(l3e)
}

fn user_mapping_info_from_desc(desc: u64, va: VirtAddr) -> UserMappingInfo {
    let user = desc & DESC_AP_USER != 0;
    let access_flag = desc & DESC_AF != 0;
    let writable = user && access_flag && desc & DESC_AP_RO == 0;
    UserMappingInfo {
        pa: desc_pa(desc) + (va & (PAGE_SIZE - 1)),
        user,
        readable: user && access_flag,
        writable,
        executable: user && desc & DESC_UXN == 0,
        shared: desc & DESC_SW_SHARED != 0,
    }
}

/// Reclaim empty allocator-owned intermediate tables for one VA path.
///
/// This relies on the post-memory-init invariant that TTBR1 has already been
/// switched away from boot `.boot.bss.pt` tables to frames owned by the generic
/// frame allocator.
/// Detach empty intermediate tables without freeing their backing frames.
///
/// The caller must complete an inner-shareable TLB invalidation after the
/// parent descriptor writes and before returning any reported frame to the
/// allocator.
fn detach_empty_tables_for_va(va: VirtAddr) -> [Option<PhysAddr>; 2] {
    let mut detached = [None, None];
    let root = ttbr1_l0_pa();
    if root == 0 {
        return detached;
    }

    let l0 = MappedPageTable::from_pa(root);
    let l0_index = l0_index(va);
    let l0e = l0.read(l0_index);
    if !is_table_desc(l0e) {
        return detached;
    }

    let l1_pa = desc_pa(l0e);
    let l1 = MappedPageTable::from_pa(l1_pa);
    let l1_index = l1_index(va);
    let l1e = l1.read(l1_index);
    if is_table_desc(l1e) {
        let l2_pa = desc_pa(l1e);
        let l2 = MappedPageTable::from_pa(l2_pa);
        if l2.is_empty() {
            l1.write(l1_index, 0);
            detached[0] = Some(l2_pa);
        }
    }

    if l1.is_empty() {
        l0.write(l0_index, 0);
        detached[1] = Some(l1_pa);
    }
    detached
}

fn reclaim_detached_tables_for_va(va: VirtAddr) {
    let detached = detach_empty_tables_for_va(va);
    if detached.iter().all(Option::is_none) {
        return;
    }
    // SAFETY: the caller serializes TTBR1 mutation. Parent descriptors were
    // cleared above, and the broadcast completion precedes frame reuse.
    unsafe { flush_tlb_all() };
    for frame in detached.into_iter().flatten() {
        kernel::memory::free_frame(frame);
    }
}

/// Найти существующую L2 table без allocation.
fn existing_l2_table(va: VirtAddr) -> Option<MappedPageTable> {
    let root = ttbr1_l0_pa();
    if root == 0 {
        return None;
    }

    let l0 = MappedPageTable::from_pa(root);
    let l0e = l0.read(l0_index(va));
    if !is_table_desc(l0e) {
        return None;
    }

    let l1 = MappedPageTable::from_pa(desc_pa(l0e));
    let l1e = l1.read(l1_index(va));
    is_table_desc(l1e).then(|| MappedPageTable::from_pa(desc_pa(l1e)))
}

fn ensure_kernel_block_unmapped(va: VirtAddr) -> Result<(), VmError> {
    let root = ttbr1_l0_pa();
    if root == 0 {
        return Err(VmError::NotInitialized);
    }
    let l0e = MappedPageTable::from_pa(root).read(l0_index(va));
    if l0e & DESC_VALID == 0 {
        return Ok(());
    }
    if !is_table_desc(l0e) {
        return Err(VmError::Unsupported);
    }
    let l1e = MappedPageTable::from_pa(desc_pa(l0e)).read(l1_index(va));
    if l1e & DESC_VALID == 0 {
        return Ok(());
    }
    if !is_table_desc(l1e) {
        return Err(VmError::Unsupported);
    }
    let leaf = MappedPageTable::from_pa(desc_pa(l1e)).read(l2_index(va));
    if leaf & DESC_VALID == 0 {
        Ok(())
    } else {
        Err(VmError::AlreadyMapped)
    }
}

fn validate_existing_kernel_blocks(va: VirtAddr, size: usize) -> Result<(), VmError> {
    let mut offset = 0usize;
    while offset < size {
        let current_va = va + offset;
        let Some(l2) = existing_l2_table(current_va) else {
            return Err(VmError::MissingMapping);
        };
        if !is_block_desc(l2.read(l2_index(current_va))) {
            return Err(VmError::MissingMapping);
        }
        offset += BLOCK_SIZE_2M;
    }
    Ok(())
}

fn rollback_kernel_map(va: VirtAddr, mapped_size: usize) {
    let mut offset = 0usize;
    while offset < mapped_size {
        let current_va = va + offset;
        if let Some(l2) = existing_l2_table(current_va) {
            l2.write(l2_index(current_va), 0);
        }
        offset += BLOCK_SIZE_2M;
    }
    if mapped_size != 0 {
        // SAFETY: the generic VM writer lock serializes this rollback. Leaf
        // invalidation completes on all inner-shareable PEs before table
        // detachment and frame reuse.
        unsafe { flush_tlb_all() };
    }
    let mut offset = 0usize;
    while offset < mapped_size {
        reclaim_detached_tables_for_va(va + offset);
        offset += BLOCK_SIZE_2M;
    }
}

/// Получить physical frame для новой page table.
///
/// Generic allocator не знает про MMU: он возвращает PA, а разыменование
/// происходит позже через `MappedPageTable`.
fn alloc_table_frame() -> Result<PhysAddr, VmError> {
    kernel::memory::alloc_frame().ok_or(VmError::OutOfFrames)
}

struct OwnedTableFrame {
    pa: PhysAddr,
}

impl OwnedTableFrame {
    fn alloc() -> Result<Self, VmError> {
        let pa = alloc_table_frame()?;
        Ok(Self { pa })
    }

    fn pa(&self) -> PhysAddr {
        self.pa
    }

    fn table(&self) -> MappedPageTable {
        MappedPageTable::from_pa(self.pa)
    }

    fn release(&mut self) -> PhysAddr {
        let pa = self.pa;
        self.pa = 0;
        pa
    }
}

impl Drop for OwnedTableFrame {
    fn drop(&mut self) {
        if self.pa != 0 {
            kernel::memory::free_frame(self.pa);
        }
    }
}

#[inline(always)]
fn is_table_desc(desc: u64) -> bool {
    (desc & (DESC_VALID | DESC_TABLE)) == (DESC_VALID | DESC_TABLE)
}

#[inline(always)]
fn is_block_desc(desc: u64) -> bool {
    (desc & DESC_VALID) != 0 && (desc & DESC_TABLE) == 0
}

#[inline(always)]
fn is_page_desc(desc: u64) -> bool {
    (desc & (DESC_VALID | DESC_TABLE)) == (DESC_VALID | DESC_TABLE)
}

#[inline(always)]
fn desc_pa(desc: u64) -> PhysAddr {
    (desc & DESC_ADDR_MASK) as usize
}

fn attr_to_index(attr: VmMemoryAttr) -> u64 {
    match attr {
        VmMemoryAttr::DeviceNgRnE => ATTR_DEVICE_NG_RN_E,
        VmMemoryAttr::NormalWriteBack => ATTR_NORMAL_WB,
        VmMemoryAttr::NormalNonCacheable => ATTR_NORMAL_NC,
    }
}

/// Map a run of 2 MiB block descriptors into an L2 table.
///
/// This is deliberately not a `MappedPageTable` method: only L2 tables may hold
/// block descriptors in the current 4 KiB-granule setup, while the wrapper is
/// also used for L0/L1 tables.
fn map_l2_2m_blocks(
    l2: MappedPageTable,
    va_base: VirtAddr,
    pa_base: PhysAddr,
    size: usize,
    attr: VmMemoryAttr,
    flags: VmFlags,
) {
    let mut offset = 0usize;
    while offset < size {
        let va = va_base + offset;
        let pa = pa_base + offset;
        l2.write(l2_index(va), block_desc(pa, attr_to_index(attr), flags));
        offset += BLOCK_SIZE_2M;
    }
}

/// Install allocator-owned TTBR1 and clear TTBR0 for the kernel-only stage.
unsafe fn install_runtime_ttbrs(ttbr1_l0_pa: PhysAddr) {
    unsafe {
        dsb_sy();
        clear_ttbr0();
        set_ttbr1(ttbr1_l0_pa);
        flush_tlb_all();
    }
}

unsafe fn set_ttbr0(root_pa: PhysAddr) {
    unsafe {
        core::arch::asm!(
            "msr ttbr0_el1, {root}",
            "isb",
            root = in(reg) root_pa as u64,
            options(nostack, preserves_flags)
        );
    }
}

#[inline(always)]
fn read_ttbr0() -> usize {
    let root: u64;
    unsafe {
        core::arch::asm!(
            "mrs {root}, ttbr0_el1",
            root = out(reg) root,
            options(nomem, nostack, preserves_flags)
        );
    }
    root as usize
}

#[inline(always)]
fn read_ttbr1() -> usize {
    let root: u64;
    unsafe {
        core::arch::asm!(
            "mrs {root}, ttbr1_el1",
            root = out(reg) root,
            options(nomem, nostack, preserves_flags)
        );
    }
    root as usize
}

unsafe fn clear_ttbr0() {
    unsafe {
        core::arch::asm!(
            "msr ttbr0_el1, xzr",
            "isb",
            options(nostack, preserves_flags)
        );
    }
}

unsafe fn set_ttbr1(root_pa: PhysAddr) {
    unsafe {
        core::arch::asm!(
            "msr ttbr1_el1, {root}",
            "isb",
            root = in(reg) root_pa as u64,
            options(nostack, preserves_flags)
        );
    }
}

unsafe fn clear_ttbr1() {
    unsafe {
        core::arch::asm!(
            "msr ttbr1_el1, xzr",
            "isb",
            options(nostack, preserves_flags)
        );
    }
}

/// Inner-shareable TLB invalidation for a serialized kernel mapping mutation.
///
/// `VMALLE1IS` broadcasts to every PE in the Inner Shareable domain. The first
/// barrier publishes descriptor writes before invalidation; the second waits
/// for completion before later code can reuse detached page-table frames, and
/// `ISB` synchronizes the issuing PE's instruction stream. The `SY` barriers
/// are deliberately stronger than the minimum `ISH` scope.
unsafe fn flush_tlb_all() {
    unsafe {
        core::arch::asm!(
            "dsb sy",
            "tlbi vmalle1is",
            "dsb sy",
            "isb",
            options(nostack, preserves_flags)
        );
    }
}

/// Local TLB invalidation for one CPU-owned TTBR0 root.
///
/// TTBR0 roots never migrate and every published root has exactly one owner
/// CPU, so activation and clear require only this PE's invalidation. Staged
/// roots are never active and therefore need no invalidation while mappings
/// are constructed. TTBR1 mutations retain `flush_tlb_all()` because their
/// mappings are shared across every CPU in the inner-shareable domain.
unsafe fn flush_tlb_local() {
    unsafe {
        core::arch::asm!(
            "dsb sy",
            "tlbi vmalle1",
            "dsb sy",
            "isb",
            options(nostack, preserves_flags)
        );
    }
}

unsafe fn dsb_sy() {
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}
