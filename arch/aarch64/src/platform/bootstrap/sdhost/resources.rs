//! Pi SDHOST binding policy over the shared, already validated DTB reader.

use fdt_raw::Node;
use kernel::dtb::{DtbError, MmioRange, RuntimeDtb};

/// CPU RAM to VideoCore bus translation for property-message backing.
pub(super) struct RamBus {
    pub(super) bus: u64,
    pub(super) cpu: u64,
    pub(super) size: u64,
}

/// Prepared register resources; driver code never interprets firmware nodes.
pub(super) struct Resources {
    pub(super) host: MmioRange,
    pub(super) allow_high_speed: bool,
    pub(super) gpio: MmioRange,
    pub(super) mailbox: MmioRange,
    /// ARMCTRL bank and line for each polled device.
    pub(super) host_irq: [u32; 2],
    pub(super) mailbox_irq: [u32; 2],
    pub(super) ram: RamBus,
}

/// Resolve the one supported microSD path, without allocation or register I/O.
/// # Arguments
/// * `tree` - Resident runtime reader, including disabled Wi-Fi nodes.
/// * `mapped` - Already permanent Device-mapped peripheral window.
/// * `gpu_phandle` - Nonzero GPU domain selected by early platform discovery.
/// # Returns
/// Unique, contained resources, or None if SDHOST is absent/disabled.
/// # Errors
/// Missing/unsupported/malformed firmware resources fail before hardware work.
pub(super) fn discover(
    tree: &RuntimeDtb<'_>,
    mapped: MmioRange,
    gpu_phandle: u32,
) -> Result<Option<Resources>, DtbError> {
    let mut hosts = tree
        .enabled_nodes()
        .filter(|n| compatible(n, "brcm,bcm2835-sdhost"));
    let Some(host) = hosts.next() else {
        return Ok(None);
    };
    if hosts.next().is_some() || cells::<1>(&host, "bus-width") != Some([4]) {
        return Err(DtbError::Unsupported);
    }
    let clock = reference(
        tree,
        cells::<2>(&host, "clocks")
            .filter(|c| c[1] == 20)
            .map(|c| c[0]),
    )?;
    if !compatible(&clock, "brcm,bcm2835-cprman") || cells::<1>(&clock, "#clock-cells") != Some([1])
    {
        return Err(DtbError::Unsupported);
    }
    let firmware = reference(tree, cells::<1>(&clock, "firmware").map(|c| c[0]))?;
    if !compatible(&firmware, "raspberrypi,bcm2835-firmware") {
        return Err(DtbError::Unsupported);
    }
    let mailbox = reference(tree, cells::<1>(&firmware, "mboxes").map(|c| c[0]))?;
    if !compatible(&mailbox, "brcm,bcm2835-mbox")
        || cells::<1>(&mailbox, "#mbox-cells") != Some([0])
    {
        return Err(DtbError::Unsupported);
    }
    if gpu_phandle == 0
        || host.interrupt_parent() != Some(gpu_phandle.into())
        || mailbox.interrupt_parent() != host.interrupt_parent()
    {
        return Err(DtbError::Unsupported);
    }
    let pins = reference(tree, cells::<1>(&host, "pinctrl-0").map(|c| c[0]))?;
    if cells::<6>(&pins, "brcm,pins") != Some([48, 49, 50, 51, 52, 53])
        || cells::<1>(&pins, "brcm,function") != Some([4])
    {
        return Err(DtbError::Unsupported);
    }
    let gpio = tree
        .enabled_nodes()
        .find(|n| compatible(n, "brcm,bcm2835-gpio"))
        .ok_or(DtbError::MissingResource)?;
    // The controlled Pi tree has a one-cell SoC bus under a two-cell CPU root.
    // Decode only its RAM DMA tuple, never a peripheral address as a RAM alias.
    let soc = tree
        .enabled_nodes()
        .find(|n| {
            n.level() == 1 && compatible(n, "simple-bus") && n.find_property("dma-ranges").is_some()
        })
        .ok_or(DtbError::MissingResource)?;
    let [bus, high, low, size] = cells::<4>(&soc, "dma-ranges").ok_or(DtbError::Unsupported)?;
    if soc.address_cells != 1 || soc.size_cells != 1 || size == 0 {
        return Err(DtbError::Unsupported);
    }
    let resources = Resources {
        host: window(tree, &host, mapped, 0x54)?,
        allow_high_speed: host
            .find_property("cap-sd-highspeed")
            .is_some_and(|p| p.is_empty()),
        gpio: window(tree, &gpio, mapped, 0x18)?,
        mailbox: window(tree, &mailbox, mapped, 0x3c)?,
        host_irq: cells::<2>(&host, "interrupts").ok_or(DtbError::Unsupported)?,
        mailbox_irq: cells::<2>(&mailbox, "interrupts").ok_or(DtbError::Unsupported)?,
        ram: RamBus {
            bus: bus.into(),
            cpu: (u64::from(high) << 32) | u64::from(low),
            size: size.into(),
        },
    };
    Ok(Some(resources))
}

fn compatible(node: &Node<'_>, name: &str) -> bool {
    node.compatibles().any(|value| value == name)
}

fn cells<const N: usize>(node: &Node<'_>, name: &str) -> Option<[u32; N]> {
    let property = node.find_property(name)?;
    if property.len() != N * 4 {
        return None;
    }
    let mut result = [0; N];
    for (out, value) in result.iter_mut().zip(property.as_u32_iter()) {
        *out = value;
    }
    Some(result)
}

fn reference<'a>(tree: &RuntimeDtb<'a>, phandle: Option<u32>) -> Result<Node<'a>, DtbError> {
    let id = phandle
        .filter(|p| *p != 0)
        .ok_or(DtbError::MissingResource)?;
    tree.enabled_nodes()
        .find(|n| cells::<1>(n, "phandle") == Some([id]))
        .ok_or(DtbError::MissingResource)
}

fn window(
    tree: &RuntimeDtb<'_>,
    node: &Node<'_>,
    mapped: MmioRange,
    minimum: u64,
) -> Result<MmioRange, DtbError> {
    let range = tree.mmio_reg(node, 0)?;
    if !range.start.is_multiple_of(4)
        || range.size < minimum
        || range.start < mapped.start
        || range
            .start
            .checked_add(range.size)
            .ok_or(DtbError::Malformed)?
            > mapped
                .start
                .checked_add(mapped.size)
                .ok_or(DtbError::Malformed)?
    {
        return Err(DtbError::Unsupported);
    }
    Ok(range)
}
