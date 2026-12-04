//! Concrete block-controller drivers. Firmware matching belongs to bootstrap;
//! each driver owns its controller protocol, DMA storage and request lifetime.

#[cfg(feature = "platform-raspberrypi-3b-plus")]
pub(crate) mod bcm2835_sdhost;
#[cfg(not(feature = "platform-raspberrypi-3b-plus"))]
pub(crate) mod virtio_block;
