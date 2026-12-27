//! QEMU-only provider: authorize each command against the real calling thread.
use crate::{
    errno::{self, Errno},
    fs::procfs::{self, Caller, File, Mode},
    sched::ThreadId,
};
use alloc::boxed::Box;
use core::sync::atomic::{AtomicU8, Ordering};

static ACCEPTED: AtomicU8 = AtomicU8::new(0);

struct Command(ThreadId);

impl File for Command {
    fn write(&mut self, caller: Caller, command: &[u8]) -> Result<(), Errno> {
        #[cfg(not(test))]
        super::assert_task_callback();
        if caller != Some(self.0) {
            return Err(errno::EPERM);
        }
        if command != b"go\n" {
            return Err(errno::EINVAL);
        }
        ACCEPTED.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

pub(super) fn install() -> Result<(), Errno> {
    let dir = procfs::root()?.create_dir("test-only")?;
    dir.register_file("command", Mode::Control { max_bytes: 3 }, |caller| {
        #[cfg(not(test))]
        super::assert_task_callback();
        Ok(Box::new(Command(caller.ok_or(errno::EPERM)?)))
    })?;
    dir.register_file("result", Mode::ReadOnly, |_| {
        Ok(procfs::snapshot([
            0,
            0xff,
            ACCEPTED.load(Ordering::Relaxed),
        ]))
    })?;
    Ok(())
}
