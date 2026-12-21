use bootinfo::{BootInfo, MemoryRegion, MemoryRegionKind};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::dtb::{MAX_BOOT_MEMORY_REGIONS, RuntimeDtb, parse_memory_regions};

unsafe extern "C" {
    fn arch_bootstrap_stack_usage() -> BootstrapStackUsage;
}

static mut BOOT_INFO: BootInfo = BootInfo::new();
static mut BOOT_MEMORY_MAP: [MemoryRegion; MAX_BOOT_MEMORY_REGIONS] = [MemoryRegion {
    start: 0,
    size: 0,
    kind: MemoryRegionKind::Reserved,
}; MAX_BOOT_MEMORY_REGIONS];
static BOOTINFO_CLAIMED: AtomicBool = AtomicBool::new(false);

/// Architecture-reported usage of the boot CPU's initial stack.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BootstrapStackUsage {
    pub total_bytes: usize,
    pub used_bytes: usize,
    pub unused_bytes: usize,
    pub lowest_used_addr: usize,
}

/// Parse and publish the immutable generic boot information.
///
/// # Arguments
///
/// * `dtb_pa` - Physical address of the firmware-provided DTB.
/// * `dtb` - Shared validated view of the resident firmware DTB.
///
/// # Returns
///
/// Returns the permanently published boot information. Parsing uses fixed
/// boot-owned storage and performs no heap allocation or scheduler blocking.
///
/// # Panics
///
/// Panics if publication was already claimed or DTB memory-map parsing fails.
/// The atomic claim makes the boot-only mutable storage unreachable through a
/// second initialization attempt.
///
/// # Safety
///
/// This must run on the boot CPU before interrupts, scheduler entry, and
/// secondary CPU startup. The DTB bytes must remain resident at `dtb_pa` for
/// the boot lifetime; its view must describe that same blob.
pub unsafe fn init_bootinfo(dtb_pa: usize, dtb: &RuntimeDtb<'_>) -> &'static BootInfo {
    if BOOTINFO_CLAIMED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        panic!("bootinfo: initialized twice");
    }
    unsafe {
        crate::debug!("bootinfo: parsing dtb");
        let parsed = parse_memory_regions(dtb, &mut *core::ptr::addr_of_mut!(BOOT_MEMORY_MAP))
            .unwrap_or_else(|err| panic!("bootinfo: failed to parse DTB memory map: {err:?}"));
        BOOT_INFO.dtb_pa = dtb_pa as u64;
        BOOT_INFO.dtb_size = parsed.dtb_size;
        BOOT_INFO.cpu_count = u32::try_from(parsed.cpu_count)
            .unwrap_or_else(|_| panic!("bootinfo: DTB CPU count does not fit u32"));
        BOOT_INFO.memory_map = if parsed.region_count == 0 {
            &[]
        } else {
            &(&*core::ptr::addr_of!(BOOT_MEMORY_MAP))[..parsed.region_count]
        };
        &*core::ptr::addr_of!(BOOT_INFO)
    }
}

/// Measure CPU0's linker-owned bootstrap stack high-water mark.
///
/// # Returns
///
/// Returns total, used, and unused byte counts plus the lowest used physical
/// address for bootstrap stack slot zero. The bounded scan allocates nothing,
/// does not block, and does not inspect secondary stack slots.
pub fn bootstrap_stack_usage() -> BootstrapStackUsage {
    // SAFETY: the bootstrap stack remains reserved throughout initialization.
    unsafe { arch_bootstrap_stack_usage() }
}
