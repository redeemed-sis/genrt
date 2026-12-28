//! Fixed kernel limits also compiled by xtask to generate genrt/limits.h.

/// Maximum input pathname bytes, excluding the terminating NUL.
pub const GENRT_PATH_MAX: usize = 4096;
/// Maximum component bytes, excluding the directory record terminator.
pub const GENRT_NAME_MAX: usize = 255;
/// Descriptor slots in one process, including the three standard streams.
pub const GENRT_OPEN_MAX: usize = 32;
/// Size of a memory page in bytes.
pub const GENRT_PAGE_SIZE: usize = 4096;
/// Maximum bytes in each uname field, excluding the terminating NUL.
pub const GENRT_UTSNAME_LEN: usize = 64;
/// Working stack below the initial userspace SP, excluding argument pages.
pub const GENRT_USER_STACK_BYTES: usize = 64 * 1024;
/// Combined exec string, pointer table and alignment budget in bytes.
pub const GENRT_ARG_MAX: usize = 64 * 1024;
