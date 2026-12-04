//! Pure early selection of the Pi ARM-local/GPU interrupt-controller pair.

use fdt_raw::Node;
use kernel::dtb::{DtbError, MmioRange, RuntimeDtb};

/// Resolved physical ranges and the selected GPU domain; no hardware state.
pub(super) struct Resources {
    /// ARM-local extent agreeing exactly with the low parser's mapping input.
    pub(super) local: MmioRange,
    /// Complete GPU extent contained in the existing peripheral mapping.
    pub(super) gpu: MmioRange,
    /// Nonzero GPU phandle used by late device resource validation.
    pub(super) gpu_phandle: u32,
    /// Pending-register bit for the cascade in the local IRQ domain.
    pub(super) cascade_mask: u32,
}

/// Resolve the unique enabled Pi controller pair before platform publication.
/// This is allocation-free and performs no MMIO or interrupt-state changes.
/// # Arguments
/// * `tree` - Shared, resident runtime DTB reader.
/// * `local` - ARM-local extent selected by the low root-node parser.
/// * `peripheral` - Already mapped peripheral window containing GPU registers.
/// # Returns
/// Checked controller extents and GPU domain identity.
/// # Errors
/// MissingResource for absent controllers/phandles; Unsupported for ambiguous
/// controllers, invalid bindings, mapping disagreement or escaping extents;
/// Malformed for resource decoding or arithmetic overflow.
pub(super) fn discover(
    tree: &RuntimeDtb<'_>,
    local: MmioRange,
    peripheral: MmioRange,
) -> Result<Resources, DtbError> {
    let local_node = unique(tree, "brcm,bcm2836-l1-intc")?;
    let gpu_node = unique(tree, "brcm,bcm2836-armctrl-ic")?;
    let local_phandle = domain(&local_node)?;
    let gpu_phandle = domain(&gpu_node)?;
    let decoded_local = tree.mmio_reg(&local_node, 0)?;
    let gpu = tree.mmio_reg(&gpu_node, 0)?;
    let [line, trigger] = cells::<2>(&gpu_node, "interrupts").ok_or(DtbError::Unsupported)?;
    let cascade_mask = 1u32.checked_shl(line).ok_or(DtbError::Unsupported)?;
    if local_node.level() != 1
        || decoded_local != local
        || !local.start.is_multiple_of(4)
        || local.size < 0x100
        || gpu_phandle == local_phandle
        || gpu_node.interrupt_parent() != Some(local_phandle.into())
        // Fixed level-high input; no hardware trigger reconfiguration.
        || !matches!(trigger, 0 | 4)
        || !gpu.start.is_multiple_of(4)
        || gpu.size < 0x28
        || gpu.start < peripheral.start
        || gpu.start.checked_add(gpu.size).ok_or(DtbError::Malformed)?
            > peripheral
                .start
                .checked_add(peripheral.size)
                .ok_or(DtbError::Malformed)?
    {
        return Err(DtbError::Unsupported);
    }
    Ok(Resources {
        local,
        gpu,
        gpu_phandle,
        cascade_mask,
    })
}

fn unique<'a>(tree: &RuntimeDtb<'a>, compatible: &str) -> Result<Node<'a>, DtbError> {
    let mut nodes = tree
        .enabled_nodes()
        .filter(|node| node.compatibles().any(|name| name == compatible));
    let node = nodes.next().ok_or(DtbError::MissingResource)?;
    if nodes.next().is_some() {
        return Err(DtbError::Unsupported);
    }
    Ok(node)
}

fn domain(node: &Node<'_>) -> Result<u32, DtbError> {
    if cells::<1>(node, "#interrupt-cells") != Some([2])
        || node
            .find_property("interrupt-controller")
            .is_none_or(|p| !p.is_empty())
    {
        return Err(DtbError::Unsupported);
    }
    cells::<1>(node, "phandle")
        .map(|cells| cells[0])
        .filter(|id| *id != 0)
        .ok_or(DtbError::MissingResource)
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
