//! Opt-in board exercise only. No storage operations or peripheral DMA.
use alloc::vec::Vec;
use kernel::{
    dma::{ChannelId, DmaBuffer, DmaError, Engine, Prepared, Route, Segment, Transfer},
    sched, time,
};

const SIZE: usize = 64 * 1024;
const WAIT_MS: u64 = 500;
const LOAD_MS: u64 = 10_000;

fn prepare(
    engine: &'static Engine,
    id: ChannelId,
    src: &[usize],
    dst: &[usize],
) -> Result<Prepared<'static>, DmaError> {
    let lease = engine.request(Route::MemoryToMemory, |candidate, _| candidate == id)?;
    let memory = lease.channel().capabilities().memory;
    let segments = |lengths: &[usize]| {
        lengths
            .iter()
            .map(|&len| {
                // Offset payloads and private padding make successive segments
                // noncontiguous even when the frame allocator hands out adjacent runs.
                Segment::new(DmaBuffer::allocate(&memory, len + 8, 4)?, 4, len)
            })
            .collect::<Result<Vec<_>, DmaError>>()
    };
    lease.prepare(
        Transfer {
            source: segments(src)?,
            destination: segments(dst)?,
        },
        8,
    )
}

fn pattern(index: usize, seed: u8) -> u8 {
    (index as u8).wrapping_add((index >> 8) as u8) ^ seed
}

fn fill(op: &mut Prepared<'_>, seed: u8) -> Result<(), DmaError> {
    let mut pos = 0;
    for i in 0..op.segment_counts().0 {
        let bytes = op.source(i)?;
        for byte in bytes {
            *byte = pattern(pos, seed);
            pos += 1;
        }
    }
    for i in 0..op.segment_counts().1 {
        let bytes = op.destination(i)?;
        bytes.fill(!seed);
    }
    Ok(())
}

fn verify(op: &mut Prepared<'_>, seed: u8, length: usize) -> Result<(), DmaError> {
    let mut pos = 0;
    for i in 0..op.segment_counts().1 {
        let bytes = op.destination(i)?;
        for &byte in bytes.iter() {
            // A short transfer must also preserve the dirty bytes sharing
            // the final cache line and every unused destination segment.
            let expected = if pos < length {
                pattern(pos, seed)
            } else {
                !seed
            };
            if byte != expected {
                return Err(DmaError::Failed);
            }
            pos += 1;
        }
    }
    Ok(())
}

pub(super) fn run(engine: &'static Engine) -> Result<(), DmaError> {
    kernel::info!("GENRT_DMA_EXERCISE_V1");
    let mut shared = Vec::new();
    for channel in engine.channels() {
        let id = channel.id();
        let limit = channel.capabilities().max_bytes;
        for (src, dst) in [
            (&[SIZE][..], &[SIZE][..]),
            (&[4100, SIZE - 4100], &[16384, SIZE - 16384]),
        ] {
            let mut op = prepare(engine, id, src, dst)?;
            if src == [SIZE] && op.descriptors().0 != SIZE.div_ceil(limit) {
                return Err(DmaError::Invalid);
            }
            if src == [SIZE] {
                fill(&mut op, 0x77)?;
                op.submit()?;
                op.cancel()?;
                kernel::info!("dma-test: channel={} cancel={:?}", id.index, op.state());
            }
            for (seed, len) in [(0x5a, SIZE), (0x33, 4), (0x66, 8192), (0xa5, SIZE)] {
                op.configure(Route::MemoryToMemory, len)?;
                fill(&mut op, seed)?;
                op.submit()?;
                op.wait(WAIT_MS)?;
                verify(&mut op, seed, len)?;
            }
        }
        kernel::info!(
            "dma-test: channel={} limit={} bytes=65536,4,8192,65536 contiguous+sg IRQ OK",
            id.index,
            limit
        );
        if id.index >= 11 {
            let mut op = prepare(engine, id, &[SIZE], &[SIZE])?;
            fill(&mut op, id.index as u8)?;
            shared.push((id.index as u8, op));
        }
    }
    for (_, op) in &mut shared {
        op.submit()?;
    }
    for (seed, op) in &mut shared {
        op.wait(WAIT_MS)?;
        verify(op, *seed, SIZE)?;
    }
    kernel::info!("dma-test: shared channels={} integrity OK", shared.len());
    sched::thread_spawn(
        |_| {
            sched::msleep(6000);
            if let Err(e) = load() {
                kernel::warn!("dma-test: LOAD_ERROR {e:?}");
            }
            0
        },
        sched::ThreadArg::empty(),
        sched::ThreadAttrs::detached(),
    )
    .map_err(|_| DmaError::Busy)?;
    Ok(())
}

fn load() -> Result<(), DmaError> {
    let engine = Engine::get().ok_or(DmaError::Unsupported)?;
    let id = engine.channels()[0].id();
    let mut op = prepare(engine, id, &[SIZE], &[SIZE])?;
    fill(&mut op, 0x33)?;
    kernel::info!(
        "dma-test: LOAD_BEGIN channel={} bytes={} duration_ms={}",
        id.index,
        SIZE,
        LOAD_MS
    );
    let start = time::uptime_ms();
    let mut count = 0;
    while time::uptime_ms() - start < LOAD_MS {
        op.submit()?;
        op.wait(WAIT_MS)?;
        count += 1;
    }
    verify(&mut op, 0x33, SIZE)?;
    kernel::info!("dma-test: LOAD_END copies={count} integrity OK");
    Ok(())
}
