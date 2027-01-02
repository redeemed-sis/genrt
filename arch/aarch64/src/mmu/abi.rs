//! C ABI surface для arch-agnostic `kernel/`.
//!
//! `kernel/` не зависит от Rust API `arch/aarch64`, поэтому все PA/HVA и VM
//! операции пересекают границу через `extern "C"` функции. Этот модуль только
//! адаптирует ABI к HVA/page-table implementation.

use core::ptr::write_volatile;

/// Read a shared word in one acquire operation, including on read-only EL0 maps.
/// # Arguments
/// * `alias` - Aligned kernel direct-map address of the pinned word.
/// # Returns
/// One 32-bit sample. No allocation, blocking or change of interrupt state.
/// # Safety
/// The caller must keep all four bytes mapped as coherent Normal memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_load_shared_u32(alias: usize) -> u32 {
    let value;
    // SAFETY: the aligned access stays within the pinned frame. Do not form
    // a Rust AtomicU32 over bytes also accessible through byte-wide usercopy.
    unsafe {
        core::arch::asm!(
            "ldar {value:w}, [{alias}]",
            value = out(reg) value,
            alias = in(reg) alias,
            options(nostack, preserves_flags),
        );
    }
    value
}

use super::hva::{
    UserMapFlags, VmError, VmFlags, activate_user_address_space, clear_user_address_space,
    create_user_address_space, destroy_user_address_space, drop_boot_identity_mapping, hva_to_phys,
    map_kernel_region, map_user_page, phys_to_hva, protect_kernel_region, query_user_mapping,
    switch_to_runtime_kernel_tables, translate_kernel_va, translate_user_va, unmap_kernel_region,
    vm_attr_from_code, vm_error_code,
};

#[unsafe(no_mangle)]
pub extern "C" fn arch_phys_to_virt(pa: usize) -> usize {
    phys_to_hva(pa)
}

#[unsafe(no_mangle)]
pub extern "C" fn arch_virt_to_phys(va: usize) -> usize {
    hva_to_phys(va)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_drop_boot_identity_mapping() -> u64 {
    match unsafe { drop_boot_identity_mapping() } {
        Ok(()) => 0,
        Err(err) => vm_error_code(err),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_switch_to_runtime_kernel_tables() -> u64 {
    match unsafe { switch_to_runtime_kernel_tables() } {
        Ok(()) => 0,
        Err(err) => vm_error_code(err),
    }
}

/// C ABI wrapper: перевести kernel VA через текущие TTBR1 page tables.
///
/// Возвращает `0` при успехе и пишет PA в `out_pa`; остальные значения
/// соответствуют `vm_error_code()`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_translate_kernel_va(va: usize, out_pa: *mut usize) -> u64 {
    if out_pa.is_null() {
        return vm_error_code(VmError::InvalidRange);
    }

    match translate_kernel_va(va) {
        Some(pa) => {
            unsafe { write_volatile(out_pa, pa) };
            0
        }
        None => vm_error_code(VmError::MissingMapping),
    }
}

/// C ABI wrapper для post-init map. Только TTBR1 kernel VA, 2 MiB-aligned
/// regions; вызов не предназначен для IRQ fast path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_map_kernel_region(
    va: usize,
    pa: usize,
    size: usize,
    attr: u32,
    flags: u64,
) -> u64 {
    let attr = match vm_attr_from_code(attr) {
        Ok(attr) => attr,
        Err(err) => return vm_error_code(err),
    };

    match unsafe { map_kernel_region(va, pa, size, attr, VmFlags::from_bits(flags)) } {
        Ok(()) => 0,
        Err(err) => vm_error_code(err),
    }
}

/// C ABI wrapper для удаления TTBR1 mappings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_unmap_kernel_region(va: usize, size: usize) -> u64 {
    match unsafe { unmap_kernel_region(va, size) } {
        Ok(()) => 0,
        Err(err) => vm_error_code(err),
    }
}

/// C ABI wrapper для изменения access flags существующего 2 MiB block mapping.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_protect_kernel_region(va: usize, size: usize, flags: u64) -> u64 {
    match unsafe { protect_kernel_region(va, size, VmFlags::from_bits(flags)) } {
        Ok(()) => 0,
        Err(err) => vm_error_code(err),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_create_user_address_space(out_root_pa: *mut usize) -> u64 {
    if out_root_pa.is_null() {
        return vm_error_code(VmError::InvalidRange);
    }

    match create_user_address_space() {
        Ok(root_pa) => {
            unsafe { write_volatile(out_root_pa, root_pa) };
            0
        }
        Err(err) => vm_error_code(err),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_destroy_user_address_space(root_pa: usize) -> u64 {
    match unsafe { destroy_user_address_space(root_pa) } {
        Ok(()) => 0,
        Err(err) => vm_error_code(err),
    }
}

/// Install an absent user page without synchronizing a live root yet.
/// # Arguments
/// * `root_pa` - Physical root of the staged or current address space.
/// * `va` - Page-aligned user address.
/// * `pa` - Initialized, page-aligned backing frame.
/// * `flags` - User mapping permissions.
/// # Returns
/// Zero on success, otherwise a VM error code. May allocate table frames;
/// task context only, without blocking or changing the caller's IRQ state.
/// # Safety
/// The caller owns the root exclusively and keeps the frame alive. Before
/// access or handoff, finish a live batch with [`arch_sync_user_mappings`]
/// or synchronously unmap all leaves installed by the failed batch.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_map_user_page(
    root_pa: usize,
    va: usize,
    pa: usize,
    flags: u64,
) -> u64 {
    // SAFETY: the VM owner guarantees the mapping and publication contract.
    match unsafe { map_user_page(root_pa, va, pa, UserMapFlags::from_bits(flags)) } {
        Ok(()) => 0,
        Err(err) => vm_error_code(err),
    }
}

/// Finish a batch of changed mappings before returning to the same address space.
/// # Arguments
/// * `root_pa` - Physical root that received the mappings.
/// # Returns
/// Completes local invalidation for the installed root only. No allocation,
/// blocking or IRQ state change.
/// # Safety
/// The caller holds exclusive access on the owner CPU or an unpublished root.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_sync_user_mappings(root_pa: usize) {
    // SAFETY: the VM owner excludes concurrent walks and handoff.
    unsafe { super::hva::sync_user_mappings(root_pa) };
}

/// Reserve a user leaf without granting access to a frame.
/// # Arguments
/// * `root_pa` - Exclusively held physical root.
/// * `va` - Page-aligned absent address.
/// # Returns
/// VM status; may allocate table frames, never blocks.
/// # Safety
/// Exclusive root owner must install or retire each successful reservation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_reserve_user_page(root_pa: usize, va: usize) -> u64 {
    // SAFETY: the owner holds this root until the mapping transaction ends.
    match unsafe { super::hva::reserve_user_page(root_pa, va) } {
        Ok(()) => 0,
        Err(error) => vm_error_code(error),
    }
}

/// Retire a leaf and any now unused ancestors, without freeing frames.
/// # Arguments
/// * `root_pa` - Exclusively held physical root.
/// * `va` - Aligned mapped address.
/// # Returns
/// Nothing. No allocation, blocking or IRQ changes.
/// # Panics
/// If the mapping is absent.
/// # Safety
/// Exclude access, new mappings and handoff through sync and reclamation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_retire_user_page(root_pa: usize, va: usize) {
    // SAFETY: the owner holds the root for both passes.
    unsafe { super::hva::retire_user_page(root_pa, va) }
}

/// Reclaim retired page tables after batch synchronization.
/// # Arguments
/// * `root_pa` - Exclusively held physical root.
/// * `va` - Retired address.
/// # Returns
/// Detached data frame, without allocating or blocking.
/// # Panics
/// If no retirement record exists.
/// # Safety
/// Each retired address must be reclaimed once, after arch_sync_user_mappings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_reclaim_user_page(root_pa: usize, va: usize) -> usize {
    // SAFETY: the VM owner completed the batch invalidation.
    unsafe { super::hva::reclaim_user_page(root_pa, va) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_translate_user_va(
    root_pa: usize,
    va: usize,
    out_pa: *mut usize,
) -> u64 {
    if out_pa.is_null() {
        return vm_error_code(VmError::InvalidRange);
    }

    match translate_user_va(root_pa, va) {
        Some(pa) => {
            unsafe { write_volatile(out_pa, pa) };
            0
        }
        None => vm_error_code(VmError::MissingMapping),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_query_user_mapping(
    root_pa: usize,
    va: usize,
    out_info: *mut kernel::memory::vm::UserMappingInfo,
) -> u64 {
    if out_info.is_null() {
        return vm_error_code(VmError::InvalidRange);
    }

    match query_user_mapping(root_pa, va) {
        Some(info) => {
            unsafe {
                write_volatile(
                    out_info,
                    kernel::memory::vm::UserMappingInfo {
                        pa: info.pa,
                        user: info.user,
                        readable: info.readable,
                        writable: info.writable,
                        executable: info.executable,
                        shared: info.shared,
                    },
                )
            };
            0
        }
        None => vm_error_code(VmError::MissingMapping),
    }
}

/// Check EL0 read permission in the currently installed stage-1 translation.
/// # Arguments
/// * `va` - One address in the already range-checked user page.
/// # Returns
/// Returns one for a successful EL0 read translation, zero on any fault.
/// Performs no memory copy, allocation, or software walk. Local IRQ exclusion
/// protects PAR_EL1 between AT and MRS; the prior PAR and IRQ state are restored.
/// # Safety
/// The caller must hold a stable current-user VM lifetime through validation
/// and copying. This does not validate another root or a multi-page range.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_current_user_page_readable(va: usize) -> u64 {
    let translated: u64;
    // SAFETY: runtime EL1 with a stable current TTBR0; no IRQ can clobber PAR.
    unsafe {
        core::arch::asm!(
            "mrs {saved}, DAIF",
            "msr DAIFSet, #2",
            "mrs {previous}, PAR_EL1",
            "at s1e0r, {va}",
            "isb",
            "mrs {translated}, PAR_EL1",
            "msr PAR_EL1, {previous}",
            "msr DAIF, {saved}",
            saved = out(reg) _,
            previous = out(reg) _,
            translated = out(reg) translated,
            va = in(reg) va,
            options(nostack),
        );
    }
    u64::from(translated & 1 == 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_activate_user_address_space(root_pa: usize) -> u64 {
    match unsafe { activate_user_address_space(root_pa) } {
        Ok(()) => 0,
        Err(err) => vm_error_code(err),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arch_clear_user_address_space() -> u64 {
    match unsafe { clear_user_address_space() } {
        Ok(()) => 0,
        Err(err) => vm_error_code(err),
    }
}
