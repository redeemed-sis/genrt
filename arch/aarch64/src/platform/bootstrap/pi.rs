//! Late Pi device binding policy over the shared, already validated DTB reader.

extern crate alloc;
use fdt_raw::Node;
use kernel::dtb::{DtbError, Interrupt, MmioRange, RuntimeDtb};

/// CPU RAM to VideoCore bus translation for property-message backing.
pub(super) struct RamBus {
    pub(super) bus: u64,
    pub(super) cpu: u64,
    pub(super) size: u64,
}

/// Bootstrap mailbox and RAM aperture shared by clock and DMA discovery.
pub(super) struct Firmware {
    pub(super) mailbox: MmioRange,
    pub(super) irq: [u32; 2],
    pub(super) ram: RamBus,
}

pub(super) struct Resources {
    pub(super) host: MmioRange,
    pub(super) allow_high_speed: bool,
    pub(super) gpio: MmioRange,
    /// ARMCTRL bank and line for each polled device.
    pub(super) host_irq: [u32; 2],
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
    let fw = reference(tree, cells::<1>(&clock, "firmware").map(|c| c[0]))?;
    if !compatible(&fw, "raspberrypi,bcm2835-firmware") {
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
    let resources = Resources {
        host: window(tree, &host, mapped, 0x54)?,
        allow_high_speed: host
            .find_property("cap-sd-highspeed")
            .is_some_and(|p| p.is_empty()),
        gpio: window(tree, &gpio, mapped, 0x18)?,
        host_irq: Interrupt::Only.cells(&host, gpu_phandle)?,
    };
    Ok(Some(resources))
}

pub(super) fn firmware(
    tree: &RuntimeDtb<'_>,
    mapped: MmioRange,
    gpu: u32,
) -> Result<Firmware, DtbError> {
    let mut nodes = tree
        .enabled_nodes()
        .filter(|n| compatible(n, "raspberrypi,bcm2835-firmware"));
    let fw = nodes.next().ok_or(DtbError::MissingResource)?;
    let mailbox = reference(tree, cells::<1>(&fw, "mboxes").map(|c| c[0]))?;
    if nodes.next().is_some()
        || !compatible(&mailbox, "brcm,bcm2835-mbox")
        || cells::<1>(&mailbox, "#mbox-cells") != Some([0])
    {
        return Err(DtbError::Unsupported);
    }
    // The controlled Pi tree has a one-cell SoC bus under a two-cell CPU root.
    // Decode only its RAM DMA tuple, never a peripheral address as a RAM alias.
    let mut buses = tree.enabled_nodes().filter(|n| {
        n.level() == 1 && compatible(n, "simple-bus") && n.find_property("dma-ranges").is_some()
    });
    let soc = buses.next().ok_or(DtbError::MissingResource)?;
    if buses.next().is_some() || mailbox.level() != 2 || !on_bus(&mailbox, &soc) {
        return Err(DtbError::Unsupported);
    }
    let [bus, high, low, size] = cells::<4>(&soc, "dma-ranges").ok_or(DtbError::Unsupported)?;
    if soc.address_cells != 1 || soc.size_cells != 1 || size == 0 {
        return Err(DtbError::Unsupported);
    }

    if u64::from(bus) + u64::from(size) > 1 << 32 {
        return Err(DtbError::Unsupported);
    }
    Ok(Firmware {
        mailbox: window(tree, &mailbox, mapped, 0x3c)?,
        irq: Interrupt::Only.cells(&mailbox, gpu)?,
        ram: RamBus {
            bus: bus.into(),
            cpu: (u64::from(high) << 32) | u64::from(low),
            size: size.into(),
        },
    })
}

pub(super) const CHANNELS: usize = 15;
pub(super) struct DmaResources {
    pub(super) controller: u32,
    pub(super) registers: MmioRange,
    pub(super) mask: u32,
    pub(super) interrupts: [[u32; 2]; CHANNELS],
    pub(super) sd_fifo: Option<(u32, u32)>,
}

impl DmaResources {
    pub(super) fn permitted(&self, firmware: u32) -> u32 {
        self.mask & firmware
    }
}

pub(super) fn dma(
    tree: &RuntimeDtb<'_>,
    mapped: MmioRange,
    gpu: u32,
) -> Result<Option<DmaResources>, DtbError> {
    let mut devices = tree
        .enabled_nodes()
        .filter(|n| compatible(n, "brcm,bcm2835-dma"));
    let Some(node) = devices.next() else {
        return Ok(None);
    };
    let [controller] = cells::<1>(&node, "phandle").ok_or(DtbError::MissingResource)?;
    if devices.next().is_some()
        || node.level() != 2
        || controller == 0
        || cells::<1>(&node, "#dma-cells") != Some([1])
    {
        return Err(DtbError::Unsupported);
    }
    let soc = tree
        .enabled_nodes()
        .find(|n| {
            n.level() == 1 && compatible(n, "simple-bus") && n.find_property("dma-ranges").is_some()
        })
        .ok_or(DtbError::MissingResource)?;
    if !on_bus(&node, &soc) {
        return Err(DtbError::Unsupported);
    }
    let [mask] = cells::<1>(&node, "brcm,dma-channel-mask").ok_or(DtbError::MissingResource)?;
    let mut interrupts = [[0; 2]; CHANNELS];
    for (i, irq) in interrupts.iter_mut().enumerate() {
        if mask & (1 << i) == 0 {
            continue;
        }
        *irq = if node.find_property("interrupt-names").is_some() {
            Interrupt::Name(&alloc::format!("dma{i}")).cells(&node, gpu)?
        } else {
            Interrupt::Index(i).cells(&node, gpu)?
        };
    }
    // A peripheral's reg is already on the child bus. Check its CPU window
    // separately, never send a FIFO address through the RAM dma-ranges.
    let mut sd_fifo = None;
    if let Some(host) = tree
        .enabled_nodes()
        .find(|n| compatible(n, "brcm,bcm2835-sdhost") && n.find_property("dmas").is_some())
    {
        let [provider, dreq] = cells::<2>(&host, "dmas").ok_or(DtbError::Malformed)?;
        let [base, _] = cells::<2>(&host, "reg").ok_or(DtbError::Malformed)?;
        window(tree, &host, mapped, 0x54)?;
        if provider != controller || !(1..=31).contains(&dreq) || !on_bus(&host, &soc) {
            return Err(DtbError::Unsupported);
        }
        sd_fifo = Some((base.checked_add(0x40).ok_or(DtbError::Malformed)?, dreq));
    }
    Ok(Some(DmaResources {
        controller,
        registers: window(tree, &node, mapped, 0xf00)?,
        mask: mask & ((1 << CHANNELS) - 1),
        interrupts,
        sd_fifo,
    }))
}

fn on_bus(device: &Node<'_>, bus: &Node<'_>) -> bool {
    device.level() == 2
        && device
            .path()
            .rsplit_once('/')
            .is_some_and(|(path, _)| path == bus.path().as_str())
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
