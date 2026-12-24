//! Staged device bootstrap over one shared runtime firmware view.

#[cfg(feature = "platform-raspberrypi-3b-plus")]
mod bcm2837;
#[cfg(feature = "platform-raspberrypi-3b-plus")]
mod dma;
#[cfg(feature = "platform-raspberrypi-3b-plus")]
mod firmware;
#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
mod interrupts;
#[cfg(feature = "platform-raspberrypi-3b-plus")]
mod pi;
#[cfg(feature = "platform-raspberrypi-3b-plus")]
mod sdhost;
#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
mod storage;
mod uart;
#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
mod virtio_mmio;

use super::PlatformInfo;
use kernel::{dtb::MmioRange, irq::Trigger};

#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
fn gic_domain(
    tree: &kernel::dtb::RuntimeDtb<'_>,
    platform: &PlatformInfo,
) -> Option<interrupts::GicV2Domain> {
    let (dist, cpu) = platform.interrupts.ranges();
    let range = |r: super::DeviceRange| MmioRange {
        start: r.start,
        size: r.size,
    };
    interrupts::GicV2Domain::discover(tree, range(dist), range(cpu?)).ok()
}

#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
impl interrupts::Spi {
    fn trigger(self) -> Trigger {
        if self.edge {
            Trigger::RisingEdge
        } else {
            Trigger::LevelHigh
        }
    }
}

#[cfg(feature = "qemu-test-smp-boot")]
pub(crate) static CONSOLE_SPI: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);

/// Prepare the devices and metadata required before generic kernel boot.
/// Runs before heap/allocator initialization and performs no heap allocation.
/// # Arguments
/// * `platform` - Unpublished low boot ranges, already mapped by bootstrap MMU.
/// * `dtb_pa` - Physical address of the resident firmware blob.
/// * `bytes` - Immutable, permanently mapped bytes of the same blob.
/// * `boot_hardware_id` - Normalized executing boot CPU identity.
/// # Returns
/// Permanent generic boot information. Device probing that needs DMA/heap is
/// deferred to init_devices in the ordinary init task.
/// # Panics
/// Invalid/repeated DTB/platform publication, unsupported IRQ/UART/CPU metadata,
/// inconsistent CPU counts, or interrupt-controller initialization failure.
/// # Safety
/// Call exactly once on CPU0 with IRQs masked, before scheduler/secondary entry.
/// The firmware bytes must remain reserved and mapped across VM transitions.
pub(crate) unsafe fn init_early(
    platform: PlatformInfo,
    dtb_pa: usize,
    bytes: &'static [u8],
    boot_hardware_id: u64,
) -> &'static bootinfo::BootInfo {
    let tree = kernel::dtb::init(bytes).expect("invalid runtime DTB");
    #[cfg(feature = "platform-raspberrypi-3b-plus")]
    let platform = {
        use super::{DeviceRange, InterruptMap};
        let InterruptMap::Bcm2837 { local, .. } = platform.interrupts;
        let resources = bcm2837::discover(
            tree,
            MmioRange {
                start: local.start,
                size: local.size,
            },
            MmioRange {
                start: platform.device_mmio.start,
                size: platform.device_mmio.size,
            },
        )
        .expect("invalid Pi interrupt resources");
        PlatformInfo {
            interrupts: InterruptMap::Bcm2837 {
                local: DeviceRange {
                    start: resources.local.start,
                    size: resources.local.size,
                },
                gpu: DeviceRange {
                    start: resources.gpu.start,
                    size: resources.gpu.size,
                },
                gpu_phandle: resources.gpu_phandle,
                cascade_mask: resources.cascade_mask,
            },
            ..platform
        }
    };
    // SAFETY: CPU0 owns masked early setup; all Pi resources were checked
    // against the low mappings before this sole immutable publication.
    let platform = unsafe { super::init(platform) }.expect("invalid platform publication");
    let mapped = MmioRange {
        start: platform.device_mmio.start,
        size: platform.device_mmio.size,
    };
    #[cfg(feature = "platform-raspberrypi-3b-plus")]
    let (index, trigger) = {
        let super::InterruptMap::Bcm2837 { gpu_phandle, .. } = platform.interrupts;
        let (mmio, pl011, mini) =
            uart::parse_bcm2837(tree, mapped, gpu_phandle).expect("invalid Pi UART resources");
        super::uart::runtime::configure_from_ranges(mmio);
        let index = if super::uart::runtime::uses_mini() {
            mini
        } else {
            pl011
        };
        (index, Trigger::Fixed)
    };
    #[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
    let (index, trigger) = {
        let (range, node) = uart::parse_pl011(tree, mapped).expect("invalid PL011 resources");
        super::uart::runtime::configure_from_range(super::DeviceRange {
            start: range.start,
            size: range.size,
        });
        let spi = gic_domain(tree, platform)
            .expect("invalid GIC domain")
            .spi(&node, kernel::dtb::Interrupt::Only)
            .expect("invalid PL011 interrupt");
        #[cfg(feature = "qemu-test-smp-boot")]
        CONSOLE_SPI.store(spi.id, core::sync::atomic::Ordering::Release);
        (spi.id, spi.trigger())
    };
    super::init_cpu_topology(tree, boot_hardware_id)
        .unwrap_or_else(|err| panic!("arch: invalid AArch64 CPU topology: {err:?}"));
    super::init_boot_payloads(tree);
    // SAFETY: inherited CPU0-only boot-stage contract and resident blob identity.
    let bootinfo = unsafe { kernel::boot::init_bootinfo(dtb_pa, tree) };
    assert_eq!(
        bootinfo.cpu_count as usize,
        super::cpu_count(),
        "CPU topology mismatch"
    );
    crate::interrupts::init_global(platform);
    let irq = crate::interrupts::device(index, trigger).expect("unsupported console interrupt");
    crate::console::register(irq).expect("console interrupt registration failed");
    bootinfo
}

/// Probe and register optional late devices after runtime VM/heap activation.
/// Call once from CPU0's ordinary init task before namespace publication.
/// May allocate/map and perform bounded device work, with IRQs enabled and
/// without holding shared locks. Pi uses SDHOST PIO; QEMU uses virtio DMA.
/// # Returns
/// Number of registered disks (zero for diskless boot), or -1
/// for absent bootstrap, invalid resources, repeated initialization or driver
/// failure. No filesystem is initialized here.
pub(crate) fn init_devices() -> i32 {
    #[cfg(feature = "platform-raspberrypi-3b-plus")]
    {
        let Some(tree) = kernel::dtb::runtime() else {
            return -1;
        };
        init_pi(tree).unwrap_or_else(|error| {
            kernel::warn!("pi: initialization failed: {error:?}");
            -1
        })
    }
    #[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
    {
        let Some(tree) = kernel::dtb::runtime() else {
            return -1;
        };
        storage::init(tree).unwrap_or(-1)
    }
}

#[cfg(feature = "platform-raspberrypi-3b-plus")]
fn init_pi(tree: &kernel::dtb::RuntimeDtb<'_>) -> Result<i32, kernel::block::BlockError> {
    use core::sync::atomic::{AtomicBool, Ordering};
    use kernel::{block::BlockError, dma::DmaDevice};
    static INITIALIZED: AtomicBool = AtomicBool::new(false);
    if INITIALIZED.swap(true, Ordering::AcqRel) {
        return Err(BlockError::Unsupported);
    }
    let platform = super::info().ok_or(BlockError::Unsupported)?;
    let super::InterruptMap::Bcm2837 { gpu_phandle, .. } = platform.interrupts;
    let mapped = MmioRange {
        start: platform.device_mmio.start,
        size: platform.device_mmio.size,
    };
    let fw = pi::firmware(tree, mapped, gpu_phandle).map_err(|_| BlockError::Unsupported)?;
    if !super::bcm2837_interrupts::gpu_irq_is_masked(fw.irq[0], fw.irq[1]) {
        return Err(BlockError::Unsupported);
    }
    // SAFETY: one validated 32-bit bus aperture; Pi normal RAM uses explicit
    // PoC synchronization and isolated pages, not an assumed coherent alias.
    let ram = fw.ram;
    let device = unsafe {
        DmaDevice::new(
            ram.cpu,
            ram.bus,
            ram.size,
            Some(super::raspberrypi_cache::dma_sync),
        )
    }
    .map_err(|_| BlockError::Unsupported)?;
    let mut mailbox =
        firmware::Mailbox::new(crate::mmu::phys_to_hva(fw.mailbox.start as usize), &device)?;
    let host = pi::discover(tree, mapped, gpu_phandle).map_err(|_| BlockError::Unsupported)?;
    let clocks = host.as_ref().map(|_| mailbox.clocks()).transpose()?;
    // An optional DMA failure must not invalidate previously checked clocks.
    match pi::dma(tree, mapped, gpu_phandle) {
        Ok(Some(resources)) => match mailbox.channels() {
            Ok(mask) => {
                if let Err(error) = dma::init(resources, device, mask) {
                    kernel::warn!("dma: initialization failed: {error:?}");
                }
            }
            Err(error) => kernel::warn!("dma: unavailable firmware mask: {error:?}"),
        },
        Err(error) => kernel::warn!("dma: invalid firmware resources: {error:?}"),
        Ok(None) => {}
    }
    match (host, clocks) {
        (Some(host), Some(clocks)) => sdhost::init(host, clocks),
        _ => Ok(0),
    }
}
