//! Finite chain planner. A segment moves an entire exclusive allocation,
//! so even disjoint ranges cannot alias through another descriptor owner.
use super::{DmaAddress, DmaBuffer, DmaDevice, DmaDirection, DmaError};
use alloc::vec::Vec;

/// Fixed peripheral binding; the request signal does not select a channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Endpoint {
    controller: u32,
    address: DmaAddress,
    request: u32,
    width: usize,
    burst: usize,
    increment: bool,
}

/// Source and destination classes for a complete operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    /// Two independent, equal-length byte streams.
    MemoryToMemory,
    /// Write to a paced peripheral.
    MemoryToDevice(Endpoint),
    /// Read from a paced peripheral.
    DeviceToMemory(Endpoint),
}

impl Endpoint {
    /// Describe a resolved endpoint once, without I/O or allocation.
    /// # Arguments
    /// * `controller` - Owning DMA controller identity.
    /// * `address` - Peripheral bus address, not a RAM translation.
    /// * `request` - Hardware request signal.
    /// * `width` - Bytes per beat.
    /// * `burst` - Beats per burst.
    /// * `increment` - Advance across descriptors instead of using a fixed FIFO.
    /// # Returns
    /// An endpoint to match against channel capabilities before acquisition.
    /// Metadata alone never grants DMA ownership of the port.
    pub fn new(
        controller: u32,
        address: DmaAddress,
        request: u32,
        width: usize,
        burst: usize,
        increment: bool,
    ) -> Self {
        Self {
            controller,
            address,
            request,
            width,
            burst,
            increment,
        }
    }

    /// # Returns
    /// Bus address used to identify the peripheral port. No I/O.
    pub fn address(self) -> DmaAddress {
        self.address
    }

    /// # Returns
    /// Request signal, bytes per beat, burst beats and address increment flag.
    pub fn pacing(self) -> (u32, usize, usize, bool) {
        (self.request, self.width, self.burst, self.increment)
    }
}

/// Supported finite operation subset of one physical channel.
#[derive(Clone, Copy)]
pub struct Capabilities {
    /// Device address aperture and synchronization policy.
    pub memory: DmaDevice,
    /// Memory to memory transfers.
    pub copy: bool,
    /// Paced writes.
    pub transmit: bool,
    /// Paced reads.
    pub receive: bool,
    /// Required byte alignment of every address and length.
    pub alignment: usize,
    /// Supported peripheral beat sizes in bytes.
    pub widths: &'static [usize],
    /// Largest peripheral burst in beats.
    pub max_burst: usize,
    /// Largest data byte count encoded in one hardware descriptor.
    pub max_bytes: usize,
    /// Hardware descriptor size/stride in bytes.
    pub descriptor_size: usize,
    /// Required base alignment in bytes.
    pub descriptor_alignment: usize,
    /// Hardware can follow links through a finite chain.
    pub chaining: bool,
}

impl Route {
    pub(super) fn unit(self, c: &Capabilities) -> usize {
        c.alignment.max(self.endpoint().map_or(1, |e| e.width))
    }

    pub(super) fn endpoint(self) -> Option<Endpoint> {
        match self {
            Self::MemoryToMemory => None,
            Self::DeviceToMemory(e) | Self::MemoryToDevice(e) => Some(e),
        }
    }

    pub(super) fn matches(self, controller: u32, c: &Capabilities) -> bool {
        let direction = match self {
            Self::MemoryToMemory => c.copy,
            Self::MemoryToDevice(_) => c.transmit,
            Self::DeviceToMemory(_) => c.receive,
        };
        direction
            && self.endpoint().is_none_or(|e| {
                e.controller == controller
                    && e.width.is_power_of_two()
                    && c.widths.contains(&e.width)
                    && (1..=c.max_burst).contains(&e.burst)
                    && e.address.0.is_multiple_of(e.width.max(c.alignment) as u64)
            })
    }
}

/// Exclusive data backing and a checked subrange. No borrowed buffers.
pub struct Segment {
    buffer: DmaBuffer,
    start: DmaAddress,
    len: usize,
}

impl Segment {
    /// Move backing into a segment without allocating or starting DMA.
    /// # Arguments
    /// * `buffer` - Exclusive CPU allocation.
    /// * `offset` - Byte displacement.
    /// * `len` - Nonzero byte count.
    /// # Returns
    /// One owned range.
    /// # Errors
    /// Invalid for empty, overflowing or out-of-bounds ranges.
    pub fn new(buffer: DmaBuffer, offset: usize, len: usize) -> Result<Self, DmaError> {
        if len == 0 || offset.checked_add(len).is_none_or(|end| end > buffer.len()) {
            return Err(DmaError::Invalid);
        }
        let start = DmaAddress(buffer.device_address().0 + offset as u64);
        Ok(Self { buffer, start, len })
    }

    fn offset(&self) -> usize {
        (self.start.0 - self.buffer.device_address().0) as usize
    }
}

/// The two ordered streams. A peripheral side has an empty vector.
pub struct Transfer {
    /// Memory to be read by hardware.
    pub source: Vec<Segment>,
    /// Memory to be written by hardware.
    pub destination: Vec<Segment>,
}

/// One logical descriptor, independent of hardware encodings.
#[derive(Clone, Copy, Debug)]
pub struct Descriptor {
    /// Source bus byte.
    pub source: DmaAddress,
    /// Destination bus byte.
    pub destination: DmaAddress,
    /// Positive chunk, bounded by the channel limit.
    pub bytes: usize,
    /// Next descriptor address or end-of-chain.
    pub next: Option<DmaAddress>,
}

// Each cursor consumes exactly one side, including when a peer segment
// boundary falls inside this segment or an oversized range needs splitting.
struct Cursor<'a> {
    ranges: &'a [Segment],
    offset: usize,
    peripheral: Option<Endpoint>,
}

impl<'a> Cursor<'a> {
    fn new(ranges: &'a [Segment], peripheral: Option<Endpoint>) -> Self {
        Self {
            ranges,
            offset: 0,
            peripheral,
        }
    }
    fn remaining(&self) -> usize {
        self.ranges
            .first()
            .map_or(usize::MAX, |s| s.len - self.offset)
    }
    fn advance(&mut self, n: usize) -> Result<DmaAddress, DmaError> {
        if let Some(e) = self.peripheral {
            let offset = if e.increment { self.offset } else { 0 };
            self.offset += n;
            let bus = e
                .address
                .0
                .checked_add(offset as u64)
                .ok_or(DmaError::Invalid)?;
            bus.checked_add((if e.increment { n } else { e.width }) as u64 - 1)
                .ok_or(DmaError::Invalid)?;
            return Ok(DmaAddress(bus));
        }
        let s = &self.ranges[0];
        let address = DmaAddress(s.start.0 + self.offset as u64);
        self.offset += n;
        if self.offset == s.len {
            self.ranges = &self.ranges[1..];
            self.offset = 0;
        }
        Ok(address)
    }
}

impl Transfer {
    pub(super) fn validate(&self, route: Route, c: &Capabilities) -> Result<usize, DmaError> {
        let unit = route.unit(c);
        let total = |segments: &[Segment]| {
            segments.iter().try_fold(0usize, |sum, s| {
                if !s.buffer.available(&c.memory)
                    || !s.start.0.is_multiple_of(unit as u64)
                    || !s.len.is_multiple_of(unit)
                {
                    return Err(DmaError::Invalid);
                }
                sum.checked_add(s.len).ok_or(DmaError::Invalid)
            })
        };
        let src = total(&self.source)?;
        let dst = total(&self.destination)?;
        match route {
            Route::MemoryToMemory if src == dst && src != 0 => Ok(src),
            Route::DeviceToMemory(_) if src == 0 && dst != 0 => Ok(dst),
            Route::MemoryToDevice(_) if src != 0 && dst == 0 => Ok(src),
            _ => Err(DmaError::Invalid),
        }
    }

    pub(super) fn build(
        &mut self,
        route: Route,
        len: usize,
        chain: &mut DmaBuffer,
        hw: &dyn super::Hardware,
    ) -> Result<usize, DmaError> {
        let c = hw.capabilities();
        let unit = route.unit(&c);
        let limit = c.max_bytes / unit * unit;
        if limit == 0 {
            return Err(DmaError::Unsupported);
        }
        debug_assert!(len != 0 && len.is_multiple_of(unit));
        // The entire stream was validated at preparation. Only a prefix of
        // that stream can be submitted, even when the FIFO direction flips.
        let mut left = len;
        let reverse = match route {
            Route::MemoryToMemory => false,
            Route::DeviceToMemory(_) => !self.source.is_empty(),
            Route::MemoryToDevice(_) => !self.destination.is_empty(),
        };
        let (source, destination) = if reverse {
            (&self.destination, &self.source)
        } else {
            (&self.source, &self.destination)
        };
        let mut src = Cursor::new(source, route.endpoint().filter(|_| source.is_empty()));
        let mut dst = Cursor::new(
            destination,
            route.endpoint().filter(|_| destination.is_empty()),
        );
        let base = chain.device_address().0;
        let mut count = 0;
        let size = c.descriptor_size;
        let mut slots = chain.bytes()?.chunks_exact_mut(size);
        while left != 0 {
            let slot = slots.next().ok_or(DmaError::Capacity)?;
            let bytes = left.min(limit).min(src.remaining()).min(dst.remaining());
            left -= bytes;
            count += 1;
            let next = if left == 0 {
                None
            } else if !c.chaining || slots.len() == 0 {
                return Err(DmaError::Capacity);
            } else {
                Some(DmaAddress(base + (count * size) as u64))
            };
            slot.fill(0);
            hw.encode(
                route,
                Descriptor {
                    source: src.advance(bytes)?,
                    destination: dst.advance(bytes)?,
                    bytes,
                    next,
                },
                slot,
            )?;
        }
        if reverse {
            // Commit the new direction only after the final link was encoded.
            core::mem::swap(&mut self.source, &mut self.destination);
        }
        Ok(count)
    }

    pub(super) fn publish(&mut self, len: usize) {
        for (segments, direction) in [
            (&mut self.source, DmaDirection::ToDevice),
            (&mut self.destination, DmaDirection::FromDevice),
        ] {
            let mut left = len;
            for s in segments {
                let take = left.min(s.len);
                s.buffer
                    .publish_range(s.offset(), take, direction)
                    .expect("validated segment");
                left -= take;
                if left == 0 {
                    break;
                }
            }
        }
    }

    pub(super) unsafe fn reclaim(&mut self) {
        for s in self.source.iter_mut().chain(&mut self.destination) {
            // SAFETY: caller proved quiescence of the entire chain.
            unsafe {
                s.buffer.reclaim();
            }
        }
    }

    pub(super) fn bytes(&mut self, destination: bool, index: usize) -> Result<&mut [u8], DmaError> {
        let segments = if destination {
            &mut self.destination
        } else {
            &mut self.source
        };
        let s = segments.get_mut(index).ok_or(DmaError::Invalid)?;
        let offset = s.offset();
        Ok(&mut s.buffer.bytes()?[offset..offset + s.len])
    }
}
