//! Resolve device interrupts against the controller already selected at boot.

use fdt_raw::Node;
use kernel::dtb::{DtbError, Interrupt, MmioRange, RuntimeDtb};

/// Validated GIC SPI cells, including the architectural INTID offset.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Spi {
    pub(super) id: u32,
    pub(super) edge: bool,
}

/// Firmware identity of the platform's existing GICv2 interrupt domain.
pub(super) struct GicV2Domain {
    phandle: u32,
}

impl GicV2Domain {
    /// Resolve the selected controller once before probing late devices.
    /// # Arguments
    /// * `tree` - Shared runtime DTB reader.
    /// * `distributor` - Already mapped, selected distributor extent.
    /// * `cpu_interface` - Already mapped, selected CPU-interface extent.
    /// # Returns
    /// The controller identity; no allocation, initialization or register I/O.
    /// # Errors
    /// MissingResource if absent, Unsupported for invalid controller shape,
    /// or Malformed for invalid register/property resources.
    pub(super) fn discover(
        tree: &RuntimeDtb<'_>,
        distributor: MmioRange,
        cpu_interface: MmioRange,
    ) -> Result<Self, DtbError> {
        for node in tree.enabled_nodes().filter(|node| {
            node.compatibles()
                .any(|name| matches!(name, "arm,cortex-a15-gic" | "arm,gic-400"))
        }) {
            if tree.mmio_reg(&node, 0)? != distributor || tree.mmio_reg(&node, 1)? != cpu_interface
            {
                continue;
            }
            if node
                .find_property("#interrupt-cells")
                .and_then(|p| p.as_u32())
                != Some(3)
                || node.find_property("interrupt-controller").is_none()
            {
                return Err(DtbError::Unsupported);
            }
            let phandle = node
                .find_property("phandle")
                .and_then(|p| p.as_u32())
                .filter(|value| *value != 0)
                .ok_or(DtbError::MissingResource)?;
            return Ok(Self { phandle });
        }
        Err(DtbError::MissingResource)
    }

    /// Decode a device SPI in this already-resolved domain.
    /// # Arguments
    /// * `node` - Device node whose inherited interrupt parent must match.
    /// * `input` - Combined, indexed or named interrupt resource.
    /// # Returns
    /// Interrupt ID and trigger, without enabling or accessing the controller.
    /// # Errors
    /// Unsupported parent, MissingResource for absent input, Malformed cells.
    pub(super) fn spi(&self, node: &Node<'_>, input: Interrupt<'_>) -> Result<Spi, DtbError> {
        match input.cells(node, self.phandle)? {
            [0, number @ 0..988, flags @ (1 | 4)] => Ok(Spi {
                id: number + 32,
                edge: flags == 1,
            }),
            _ => Err(DtbError::Malformed),
        }
    }
}
