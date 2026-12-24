//! Pure bootstrap discovery of UART registers within an existing MMIO mapping.

#[cfg(feature = "platform-raspberrypi-3b-plus")]
use crate::platform::uart::bcm2837::UartMmio;
use kernel::dtb::{MmioRange, RuntimeDtb};

/// Resolve the unique enabled PL011 register extent without allocation or MMIO.
/// # Arguments
/// * `tree` - Shared validated runtime DTB reader.
/// * `mapped` - Already mapped early Device window, not the UART register base.
/// # Returns
/// Exact translated PL011 registers and node, or None for absent/ambiguous devices,
/// invalid resources, fewer than 0x48 bytes or an extent outside `mapped`.
#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
pub(super) fn parse_pl011<'a>(
    tree: &'a RuntimeDtb<'_>,
    mapped: MmioRange,
) -> Option<(MmioRange, fdt_raw::Node<'a>)> {
    let mut nodes = tree
        .enabled_nodes()
        .filter(|node| node.compatibles().any(|name| name == "arm,pl011"));
    let node = nodes.next()?;
    if nodes.next().is_some() {
        return None;
    }
    let range = tree.mmio_reg(&node, 0).ok()?;
    (range.size >= 0x48 && contained(range, mapped)).then_some((range, node))
}

#[cfg(feature = "platform-raspberrypi-3b-plus")]
fn peripheral(node: &fdt_raw::Node<'_>, parent: u32) -> Option<u32> {
    let [bank, bit] = kernel::dtb::Interrupt::Only.cells(node, parent).ok()?;
    crate::platform::interrupt_controller::source(bank, bit)
}

/// Resolve GPIO and both UART register sets through shared bus translation.
/// Disabled UART nodes are intentionally included: firmware selected the live
/// transmitter and the driver adopts it without changing clocks or pinmux.
/// # Arguments
/// * `tree` - Shared validated runtime DTB reader.
/// * `mapped` - Already mapped early peripheral window.
/// * `parent` - Published ARMCTRL phandle.
/// # Returns
/// Mapped registers and PL011/mini sources in that order, or None
/// for missing/invalid resources. Allocation-free and CPU0 boot-only.
#[cfg(feature = "platform-raspberrypi-3b-plus")]
pub(super) fn parse_bcm2837(
    tree: &RuntimeDtb<'_>,
    mapped: MmioRange,
    parent: u32,
) -> Option<(UartMmio, u32, u32)> {
    let (mut gpio, mut pl011, mut aux, mut mini) = (None, None, None, None);
    let (mut pl011_irq, mut mini_irq) = (None, None);
    for node in tree.fdt().all_nodes() {
        let kind = if node.compatibles().any(|name| name == "brcm,bcm2835-gpio") {
            0
        } else if node.compatibles().any(|name| name == "arm,pl011") {
            pl011_irq = Some(peripheral(&node, parent)?);
            1
        } else if node.compatibles().any(|name| name == "brcm,bcm2835-aux") {
            2
        } else if node
            .compatibles()
            .any(|name| name == "brcm,bcm2835-aux-uart")
        {
            mini_irq = Some(peripheral(&node, parent)?);
            3
        } else {
            continue;
        };
        let range = tree.mmio_reg(&node, 0).ok()?;
        if range.size < [8, 0x48, 8, 0x28][kind] || !contained(range, mapped) {
            return None;
        }
        let base = usize::try_from(range.start).ok()?;
        let target = match kind {
            0 => &mut gpio,
            1 => &mut pl011,
            2 => &mut aux,
            _ => &mut mini,
        };
        if target.replace(base).is_some() {
            return None;
        }
    }
    Some((
        UartMmio {
            gpio: gpio?,
            pl011: pl011?,
            aux: aux?,
            mini: mini?,
        },
        pl011_irq?,
        mini_irq?,
    ))
}

fn contained(range: MmioRange, mapped: MmioRange) -> bool {
    match (
        range.start.checked_add(range.size),
        mapped.start.checked_add(mapped.size),
    ) {
        (Some(end), Some(mapped_end)) => range.start >= mapped.start && end <= mapped_end,
        _ => false,
    }
}
