//! Production reports. Capture owner data first, then format without locks.
use super::{Caller, File, Mode, Registration, sequential};
use crate::{
    cpu, dtb,
    errno::{self, Errno},
    memory, time,
};
use alloc::{boxed::Box, format};

struct Snapshot<T>(T);

/// Serve immutable bytes (including binary data) from offset zero.
/// # Arguments
/// * `data` - Owned text, shared byte storage or a static slice.
/// # Returns
/// One boxed session, allocated on open in task context. Reads and rewinds
/// neither allocate nor clone the backing store. Reopen to refresh.
pub fn snapshot(data: impl AsRef<[u8]> + Send + 'static) -> Box<dyn File> {
    Box::new(Snapshot(data))
}

impl<T: AsRef<[u8]> + Send + 'static> File for Snapshot<T> {
    fn read(&mut self, _: Caller, offset: u64, out: &mut [u8]) -> Result<usize, Errno> {
        let bytes = self.0.as_ref().get(offset as usize..).unwrap_or_default();
        let count = bytes.len().min(out.len());
        out[..count].copy_from_slice(&bytes[..count]);
        Ok(count)
    }

    fn rewind(&mut self, _: Caller) -> Result<(), Errno> {
        Ok(())
    }
}

pub(super) fn install(root: &Registration) -> Result<(), Errno> {
    root.register_file("uptime", Mode::ReadOnly, |_| {
        let elapsed = time::since_boot().ok_or(errno::EIO)?;
        Ok(snapshot(format!(
            "{}.{:09}\n",
            elapsed.seconds, elapsed.nanoseconds
        )))
    })?;
    root.register_file("version", Mode::ReadOnly, |_| {
        Ok(snapshot(concat!(
            "genrt ",
            env!("CARGO_PKG_NAME"),
            " ",
            env!("CARGO_PKG_VERSION"),
            "\n"
        )))
    })?;
    root.register_file("meminfo", Mode::ReadOnly, |_| meminfo())?;
    root.register_file("cpuinfo", Mode::ReadOnly, |_| cpuinfo())?;
    root.register_file("mounts", Mode::ReadOnly, |_| {
        Ok(snapshot(crate::fs::vfs::namespace()?.mount_report()?))
    })?;
    Ok(())
}

fn meminfo() -> Result<Box<dyn File>, Errno> {
    // Bootstrap permanently transfers part of usable RAM to the heap.
    let usable: usize = memory::usable_ranges()
        .iter()
        .map(|r| r.frame_count())
        .sum();
    let heap = memory::heap_range().ok_or(errno::EIO)?.frame_count();
    let frames = usable.checked_sub(heap).ok_or(errno::EIO)?;
    let free = memory::free_frame_count().ok_or(errno::EIO)?;
    let (used_bytes, free_bytes) = memory::kernel_heap::usage().ok_or(errno::EIO)?;
    let page = memory::PAGE_SIZE;
    Ok(snapshot(format!(
        "FrameSize: {page} B\nFramesTotal: {frames}\nFramesFree: {free}\n\
         KernelHeapUsed: {used_bytes} B\nKernelHeapFree: {free_bytes} B\n"
    )))
}

fn cpuinfo() -> Result<Box<dyn File>, Errno> {
    let ids = cpu::hardware_ids();
    let frequency = time::counter_freq_hz();
    let model = dtb::runtime()
        .and_then(|tree| tree.fdt().all_nodes().next())
        .and_then(|root| root.find_property_str("model"))
        .filter(|s| !s.is_empty() && !s.contains(['\n', '\r']));
    // Fixed labels and three 64-bit numbers plus a single firmware string.
    sequential(160 + model.map_or(0, str::len), move |index, out| {
        let Some(Some(id)) = ids.get(index) else {
            return Ok(false);
        };
        writeln!(out, "processor: {index}\nhardware_id: {id:#x}").map_err(|_| errno::EOVERFLOW)?;
        if let Some(model) = model {
            writeln!(out, "platform: {model}").map_err(|_| errno::EOVERFLOW)?;
        }
        if frequency != 0 {
            writeln!(out, "counter_hz: {frequency}").map_err(|_| errno::EOVERFLOW)?;
        }
        writeln!(out).map_err(|_| errno::EOVERFLOW)?;
        Ok(true)
    })
}
