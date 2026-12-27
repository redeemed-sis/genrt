//! QEMU-only devices. The character rendezvous proves an independent open can
//! complete while a reader sleeps. The block fixture has no physical storage.
use crate::{
    device::{self, Access, Device, DeviceFile, DeviceId, DeviceKind},
    errno::{self, Errno},
    fs::backend::seek_position,
    sync::Completion,
};
use alloc::{boxed::Box, sync::Arc};
use core::sync::atomic::{AtomicU8, Ordering};

struct Rendezvous {
    value: AtomicU8,
    ready: Completion,
}

impl Device for Rendezvous {
    fn open(self: Arc<Self>, _: Access, _: bool) -> Result<Box<dyn DeviceFile>, Errno> {
        Ok(Box::new(self))
    }
}

impl DeviceFile for Arc<Rendezvous> {
    fn read(&mut self, _: u64, out: &mut [u8], _: bool) -> Result<usize, Errno> {
        #[cfg(not(test))]
        super::assert_task_callback();
        if !self.ready.wait_timeout(5 * crate::time::counter_freq_hz()) {
            return Err(errno::ETIMEDOUT);
        }
        out[0] = self.value.load(Ordering::Acquire);
        Ok(1)
    }

    fn write(&mut self, _: u64, bytes: &[u8], _: bool) -> Result<usize, Errno> {
        if !self.ready.reader_blocked_for_test() {
            return Err(errno::EAGAIN);
        }
        self.value.store(bytes[0], Ordering::Release);
        self.ready.complete();
        Ok(1)
    }
}

struct ReadOnlyBlock;

const DATA: &[u8] = b"genrt";

impl Device for ReadOnlyBlock {
    fn open(self: Arc<Self>, _: Access, _: bool) -> Result<Box<dyn DeviceFile>, Errno> {
        Ok(Box::new(Self))
    }
}

impl DeviceFile for ReadOnlyBlock {
    fn read(&mut self, offset: u64, out: &mut [u8], _: bool) -> Result<usize, Errno> {
        let data = DATA.get(offset as usize..).unwrap_or_default();
        let count = data.len().min(out.len());
        out[..count].copy_from_slice(&data[..count]);
        Ok(count)
    }

    fn seek(&mut self, current: u64, displacement: i64, whence: u8) -> Result<u64, Errno> {
        seek_position(current, DATA.len() as u64, displacement, whence)
    }

    fn sync(&mut self) -> Result<(), Errno> {
        Ok(())
    }
}

pub(super) fn install() -> Result<(), Errno> {
    device::register(
        "test-char",
        DeviceId {
            major: 240,
            minor: 7,
        },
        DeviceKind::Character,
        Access::ReadWrite,
        Arc::new(Rendezvous {
            value: AtomicU8::new(0),
            ready: Completion::new(),
        }),
    )?;
    device::register(
        "test-block",
        DeviceId {
            major: 241,
            minor: 9,
        },
        DeviceKind::Block,
        Access::Read,
        Arc::new(ReadOnlyBlock),
    )
}
