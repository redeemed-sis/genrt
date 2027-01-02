//! Append-only device registry. Registration is task work, not an IRQ path.
//! Only slot transfers hold a spinlock. Published entries keep their identity
//! and remain available throughout this boot.

mod disk;
pub use disk::register_disk;

use crate::{
    errno::{self, Errno},
    sync::{OncePublication, Slot},
};
use alloc::{boxed::Box, sync::Arc, vec::Vec};

/// Device class, independent of the concrete driver.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceKind {
    /// Byte stream or character-oriented device.
    Character,
    /// Block-addressable storage.
    Block,
}

/// Explicit driver family and instance numbers. Major zero is reserved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeviceId {
    /// Stable driver family number in the common device number space.
    pub major: u32,
    /// Driver-assigned instance within that family.
    pub minor: u32,
}

/// Supported or requested directions of data transfer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    /// Input only.
    Read,
    /// Output only.
    Write,
    /// Both directions.
    ReadWrite,
}

/// Driver factory. Called once per independent open, never for descriptor aliases.
pub trait Device: Send + Sync + 'static {
    /// Identify the terminal independently of any mutable I/O session.
    /// # Returns
    /// The same logical terminal for every open, or none for other devices.
    /// Constant, allocation-free and nonblocking.
    fn terminal(&self) -> Option<&crate::tty::Terminal> {
        None
    }

    /// Establish private state outside registry and VFS locks. May allocate
    /// and sleep in task context.
    /// # Arguments
    /// * `self` - Owned reference to the selected implementation.
    /// * `access` - Directions already checked against registration capabilities.
    /// * `nonblock` - Allow a stream to reserve its resource before it is ready.
    /// # Returns
    /// One session. Its destructor releases resources on last close or failed open.
    /// # Errors
    /// Driver-specific admission or initialization failure.
    fn open(self: Arc<Self>, access: Access, nonblock: bool) -> Result<Box<dyn DeviceFile>, Errno>;
}

/// Lifecycle hook for a session restricted to the opening process image.
pub trait ImagePrivate: Send + Sync {
    /// Release abandoned ownership on exec, exit or fault, outside table locks.
    /// # Returns
    /// Nothing. Idempotent across aliases; must not allocate or block.
    fn abandon(&self);
}

/// Exclusively borrowed by one open description, including across sleeps.
/// Transfers borrow existing kernel staging; do not retain slices or allocate
/// per transfer. Drop must not block, flush or submit I/O. UART teardown
/// may mask TX and discard one bounded FIFO batch.
pub trait DeviceFile: Send {
    /// # Returns
    /// A shared cleanup handle for non-inheritable sessions, otherwise None.
    /// Captured once during open, without waiting or performing I/O.
    fn private_owner(&self) -> Option<Arc<dyn ImagePrivate>> {
        None
    }

    /// Bound a stream transfer before usercopy.
    /// # Arguments
    /// * `write` - True for output, false for input.
    /// # Returns
    /// Maximum bytes per call or None for unrestricted I/O. Nonblocking,
    /// allocation-free. Finite limits also size reusable staging at open.
    fn transfer_limit(&self, _write: bool) -> Option<usize> {
        None
    }

    /// Capture the observation side before lending the session to transfers.
    /// # Returns
    /// Shared stream readiness or None for synchronous I/O. Called once at
    /// open in task context; may allocate, never polls the hardware for I/O.
    fn readiness(&self) -> Option<Arc<dyn crate::fs::poll::Readiness>> {
        None
    }

    /// Receive into kernel staging, possibly sleeping.
    /// # Arguments
    /// * `self` - Exclusive session.
    /// * `offset` - Shared byte position before transfer.
    /// * `out` - Writable staging.
    /// * `nonblock` - On streams, return EAGAIN rather than wait for input.
    /// # Returns
    /// Bytes filled, zero at EOF.
    /// # Errors
    /// `ENOTSUP` by default, otherwise driver errors.
    fn read(&mut self, offset: u64, out: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        let _ = (offset, out, nonblock);
        Err(errno::ENOTSUP)
    }

    /// Submit staged bytes, possibly sleeping.
    /// # Arguments
    /// * `self` - Exclusive session.
    /// * `offset` - Shared byte position before transfer.
    /// * `bytes` - Read-only staging.
    /// * `nonblock` - On streams, return partial progress or EAGAIN instead of waiting.
    /// # Returns
    /// Accepted byte count, including partial transfers.
    /// # Errors
    /// `ENOTSUP` by default, otherwise driver errors.
    fn write(&mut self, offset: u64, bytes: &[u8], nonblock: bool) -> Result<usize, Errno> {
        let _ = (offset, bytes, nonblock);
        Err(errno::ENOTSUP)
    }

    /// Compute the next position without modifying the shared offset.
    /// # Arguments
    /// * `self` - Exclusive session; may sleep in task context.
    /// * `current` - Position before the seek.
    /// * `displacement` - Signed byte displacement.
    /// * `whence` - Start (0), current (1), or end (2).
    /// # Returns
    /// Absolute byte position on success.
    /// # Errors
    /// `ESPIPE` by default, otherwise invalid range or driver errors.
    fn seek(&mut self, current: u64, displacement: i64, whence: u8) -> Result<u64, Errno> {
        let _ = (current, displacement, whence);
        Err(errno::ESPIPE)
    }

    /// Synchronize pending output in task context. May sleep.
    /// # Arguments
    /// * `self` - Exclusive session.
    /// # Returns
    /// Success once synchronized.
    /// # Errors
    /// `ENOTSUP` by default, otherwise driver errors.
    fn sync(&mut self) -> Result<(), Errno> {
        Err(errno::ENOTSUP)
    }
}

/// Fully initialized publication, shared by the registry and pinned device nodes.
pub(crate) struct Registration {
    pub(crate) name: Box<str>,
    pub(crate) id: DeviceId,
    pub(crate) kind: DeviceKind,
    pub(crate) access: Access,
    pub(crate) driver: Driver,
}

/// A block class alone does not grant filesystem access to a sector device.
pub(crate) enum Driver {
    Device(Arc<dyn Device>),
    Storage(Arc<crate::block::view::BlockView>),
}

/// A consistent prefix of publication order is visible to each reader.
pub(crate) struct Registry(Slot<Vec<Arc<Registration>>>);

static SYSTEM: OncePublication<Arc<Registry>> = OncePublication::new();

/// Publish the system registry once, before platform probing.
/// # Returns
/// The initially empty registry. Allocates in initialization task context.
/// # Errors
/// `EBUSY` on repeated initialization.
pub(crate) fn initialize() -> Result<Arc<Registry>, Errno> {
    let registry = Arc::new(Registry::new());
    SYSTEM.publish(registry.clone()).map_err(|_| errno::EBUSY)?;
    Ok(registry)
}

/// Register a fully initialized device from preemptible kernel task context.
/// May sleep on the table lease. Allocation and linear duplicate checks
/// run without a spinlock. Not a real-time or interrupt operation.
/// # Arguments
/// * `name` - Single ASCII component using letters, digits, dot, dash or underscore.
/// * `id` - Explicit family and instance numbers, independent of registration order.
/// * `kind` - Device class.
/// * `access` - Allowed transfer directions.
/// * `driver` - Implementation pinned for the rest of this boot.
/// # Returns
/// Success once the device is discoverable, without opening it.
/// # Errors
/// `EPERM` outside task context, `EINVAL` before initialization or for an
/// invalid name or reserved major, `ENAMETOOLONG` beyond 255 bytes, `EEXIST`
/// for a duplicate name or identity, `ENOMEM` on failed table reservation.
pub fn register(
    name: &str,
    id: DeviceId,
    kind: DeviceKind,
    access: Access,
    driver: Arc<dyn Device>,
) -> Result<(), Errno> {
    let registry = SYSTEM.get().ok_or(errno::EINVAL)?;
    registry.insert(name, id, kind, access, driver)
}

impl Registry {
    /// Construct a private empty registry.
    /// # Returns
    /// An empty registry without allocation or blocking.
    pub(crate) fn new() -> Self {
        Self(Slot::new(Vec::new()))
    }

    /// Borrow entries in publication order. May sleep on contention.
    /// # Arguments
    /// * `read` - Inspect the entries without calling drivers or reentering the registry.
    /// # Returns
    /// The inspection result. The table itself is neither copied nor freed.
    pub(crate) fn with_entries<R>(&self, read: impl FnOnce(&[Arc<Registration>]) -> R) -> R {
        self.0.with(|entries| read(entries))
    }

    /// Append to a registry in task context.
    /// # Arguments
    /// * `self` - Destination registry.
    /// * `name` - Canonical component to copy.
    /// * `id` - Family and instance numbers.
    /// * `kind` - Device class.
    /// * `access` - Supported directions.
    /// * `driver` - Implementation pinned on success.
    /// # Returns
    /// Success after publication. May sleep or allocate outside spinlocks.
    /// # Errors
    /// `EPERM` outside task context, `EINVAL` or `ENAMETOOLONG` for invalid input,
    /// `EEXIST` for conflicts, `ENOMEM` for failed table reservation.
    pub(crate) fn insert(
        &self,
        name: &str,
        id: DeviceId,
        kind: DeviceKind,
        access: Access,
        driver: Arc<dyn Device>,
    ) -> Result<(), Errno> {
        self.publish(name, id, kind, access, Driver::Device(driver))
    }

    fn publish(
        &self,
        name: &str,
        id: DeviceId,
        kind: DeviceKind,
        access: Access,
        driver: Driver,
    ) -> Result<(), Errno> {
        // Host threads have no kernel CPU binding or IRQ state.
        #[cfg(not(test))]
        if !crate::sync::preempt::is_preemptible() {
            return Err(errno::EPERM);
        }
        if name.len() > crate::config::GENRT_NAME_MAX {
            return Err(errno::ENAMETOOLONG);
        }
        if id.major == 0
            || matches!(name, "" | "." | ".." | "shm")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Err(errno::EINVAL);
        }

        let entry = Arc::new(Registration {
            name: name.into(),
            id,
            kind,
            access,
            driver,
        });
        self.0.with(|entries| {
            if entries
                .iter()
                .any(|e| e.name.as_ref() == name || e.id == id)
            {
                return Err(errno::EEXIST);
            }
            entries.try_reserve(1).map_err(|_| errno::ENOMEM)?;
            // Keep the caller's reference until after the lease is returned,
            // including on failure, so no driver destructor runs inside it.
            entries.push(entry.clone());
            Ok(())
        })
    }
}
