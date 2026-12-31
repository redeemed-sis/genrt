//! Late binding of the firmware-permitted BCM2835 DMA channels.
#[cfg(feature = "dma-test")]
mod diagnostics;
use super::pi::DmaResources;
use crate::{
    interrupts, mmu,
    platform::{bcm2835_dma::Bank, bcm2837_interrupts},
};
use alloc::{boxed::Box, vec::Vec};
use kernel::{
    dma::{Channel, ChannelId, DmaAddress, DmaDevice, DmaError, Endpoint, Engine},
    irq::{self, Sharing, Trigger},
};

pub(super) fn init(r: DmaResources, device: DmaDevice, allowed: u32) -> Result<(), DmaError> {
    let mask = r.permitted(allowed);
    let base = mmu::phys_to_hva(r.registers.start as usize);
    let mut channels = Vec::new();
    let mut lines = Vec::new();
    for (index, &[bank, bit]) in r.interrupts.iter().enumerate() {
        if mask & (1 << index) == 0 {
            continue;
        }
        let source = bcm2837_interrupts::source(bank, bit).ok_or(DmaError::Invalid)?;
        let line = interrupts::device(source, Trigger::Fixed).map_err(|_| DmaError::Invalid)?;
        // SAFETY: DTB covers all 15 banks. Both the board and VideoCore
        // permit this index. The driver additionally checks bank inactivity.
        let Some(hw) = (unsafe { Bank::probe(base, index, device) }) else {
            continue;
        };
        channels.push(Channel::new(
            ChannelId {
                controller: r.controller,
                index: index as u32,
            },
            Box::new(hw),
        ));
        let shared = r.interrupts.iter().filter(|&&i| i == [bank, bit]).count() > 1;
        lines.push((
            line,
            if shared {
                Sharing::Shared
            } else {
                Sharing::Exclusive
            },
        ));
    }
    if channels.is_empty() {
        return Err(DmaError::Unsupported);
    }
    let mut engine = Engine::default();
    engine.register(channels)?;
    if let Some((fifo, request)) = r.sd_fifo {
        // Discovery is not authorization: SDHOST is still assigned to PIO.
        engine.add_endpoint(Endpoint::new(
            r.controller,
            DmaAddress(fifo.into()),
            request,
            4,
            1,
            false,
        ));
    }
    let mut registrations = Vec::new();
    for (channel, (line, sharing)) in engine.channels().iter().zip(lines) {
        match irq::register_owned(line, channel.clone(), sharing) {
            Ok(reg) => registrations.push(reg),
            Err(_) => {
                for reg in &mut registrations {
                    let _ = reg.unregister();
                }
                return Err(DmaError::Busy);
            }
        }
    }
    for reg in &registrations {
        if reg.enable().is_err() {
            for reg in &mut registrations {
                let _ = reg.unregister();
            }
            return Err(DmaError::Unsupported);
        }
    }
    // Boot actions remain installed for the controller lifetime, including
    // while no client has leased a particular channel.
    let engine = engine.install()?;
    kernel::debug!("dma: firmware={allowed:#x}, permitted={mask:#x}");
    kernel::info!("dma: {} channels registered", engine.channels().len());
    #[cfg(feature = "dma-test")]
    diagnostics::run(engine)?;
    Ok(())
}
