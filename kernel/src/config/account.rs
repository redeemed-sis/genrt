//! Fixed process identity shared by VFS, the initramfs builder and libc.

/// Real and effective user ID, also used for synthetic file ownership.
pub(crate) const UID: u32 = 0;
/// Real and effective primary group ID. There are no supplementary groups.
pub(crate) const GID: u32 = 0;
