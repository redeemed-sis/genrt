//! System-wide identity. Only the nodename can change after boot.
use crate::{errno, sync::SpinLock};

/// Maximum bytes in any utsname field, excluding the terminating NUL.
pub(crate) const NAME_MAX: usize = 64;
type Field = [u8; NAME_MAX + 1];
type UtsName = [Field; 5];

// Arrays have no padding. C verifies the five corresponding field offsets.
const _: () = assert!(size_of::<Field>() == 65 && size_of::<UtsName>() == 325);

const fn field(value: Option<&str>) -> Field {
    let bytes = match value {
        Some(text) => text,
        None => "unknown",
    }
    .as_bytes();
    assert!(bytes.len() <= NAME_MAX);
    let mut result = [0; NAME_MAX + 1];
    let mut i = 0;
    while i < bytes.len() {
        result[i] = bytes[i];
        i += 1;
    }
    result
}

const SYSTEM: Field = field(Some("genrt"));
const RELEASE: Field = field(option_env!("GENRT_RELEASE"));
const VERSION: Field = field(option_env!("GENRT_VERSION"));
const MACHINE: Field = field(option_env!("GENRT_MACHINE"));
static HOSTNAME: SpinLock<Field> = SpinLock::new(SYSTEM);

/// Immutable procfs line from the same build metadata as uname.
pub(crate) const PROC_VERSION: &str = match option_env!("GENRT_PROC_VERSION") {
    Some(line) => line,
    None => "genrt kernel unknown\n",
};

/// Capture the wire fields in sys/utsname.h order before usercopy.
/// # Returns
/// A zero-padded snapshot. Only the fixed-size node copy takes the lock;
/// no allocation, blocking or user memory access.
pub(crate) fn uname() -> UtsName {
    let node = *HOSTNAME.lock();
    [SYSTEM, node, RELEASE, VERSION, MACHINE]
}

/// Publish one validated system-wide name in task context. No allocation,
/// sleep or usercopy; invalid requests leave the previous name intact.
/// # Arguments
/// * `name` - Kernel-owned bytes, excluding any terminator.
/// # Returns
/// Zero once the complete name has replaced the old one.
/// # Errors
/// EINVAL for empty, oversized or NUL-containing names.
pub(crate) fn set_hostname(name: &[u8]) -> Result<usize, errno::Errno> {
    if name.is_empty() || name.len() > NAME_MAX || name.contains(&0) {
        return Err(errno::EINVAL);
    }
    let mut next = [0; NAME_MAX + 1];
    next[..name.len()].copy_from_slice(name);
    *HOSTNAME.lock() = next;
    Ok(0)
}
