use anyhow::{Context, Result, bail};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

use crate::artifacts::Aarch64Artifacts;

/// Canonical QEMU machine configuration used by all workflows.
pub(crate) const MACHINE: &str = "virt,gic-version=2";
/// Canonical emulated CPU model.
pub(crate) const CPU: &str = "cortex-a72";
/// Physical address of the QEMU-loaded DTB.
pub(crate) const DTB_LOAD_ADDR: &str = "0x40000000";
/// Physical address of the QEMU-loaded initramfs.
pub(crate) const INITRAMFS_LOAD_ADDR: &str = "0x47000000";
/// Maximum QEMU CPUs supported by the kernel's fixed logical CPU storage.
pub(crate) const MAX_CPUS: usize = 4;

/// QEMU behavior when the guest requests a system reset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResetBehavior {
    /// Reset the virtual machine and begin a fresh guest boot.
    Reset,
    /// Exit QEMU so an unexpected reset fails a bounded contract run.
    Exit,
}

/// Complete input set for one AArch64 QEMU invocation.
#[derive(Clone, Debug)]
pub(crate) struct Config {
    /// Final kernel ELF passed to QEMU.
    pub(crate) kernel: PathBuf,
    /// Platform DTB loaded into the boot-protocol slot.
    pub(crate) dtb: PathBuf,
    /// CPIO archive loaded into the reserved initramfs window.
    pub(crate) initramfs: PathBuf,
    /// Number of virtual CPUs represented by both QEMU and the loaded DTB.
    pub(crate) cpu_count: usize,
    /// Whether QEMU starts halted with a GDB server on the default port.
    pub(crate) wait_for_gdb: bool,
    /// QEMU action selected for a guest system reset.
    pub(crate) reset_behavior: ResetBehavior,
    /// Existing raw disks in guest discovery order; never implicitly formatted.
    pub(crate) disks: Vec<PathBuf>,
}

impl Config {
    /// Construct a QEMU configuration from canonical build artifacts.
    ///
    /// # Arguments
    ///
    /// * artifacts - Kernel and DTB paths for one build profile.
    /// * initramfs - Exact archive to pass to QEMU.
    ///
    /// # Returns
    ///
    /// Returns a non-debugging launch configuration.
    pub(crate) fn from_artifacts(artifacts: &Aarch64Artifacts, initramfs: PathBuf) -> Self {
        Self {
            kernel: artifacts.kernel_elf(),
            dtb: artifacts.dtb(),
            initramfs,
            cpu_count: artifacts.cpu_count(),
            wait_for_gdb: false,
            reset_behavior: ResetBehavior::Reset,
            disks: artifacts.disks().to_vec(),
        }
    }

    /// Build the canonical QEMU command shared by run, debug, tests, and dist.
    ///
    /// # Returns
    ///
    /// Returns an unspawned command using the artifact CPU count for `-smp`.
    /// Callers choose inherited or piped stdio.
    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new("qemu-system-aarch64");
        command
            .args(["-machine", MACHINE, "-cpu", CPU, "-smp"])
            .arg(self.cpu_count.to_string())
            .args([
                "-display", "none", "-monitor", "none", "-nic", "none", "-serial", "stdio",
            ]);
        match self.reset_behavior {
            ResetBehavior::Reset => {
                command.args(["-action", "reboot=reset,shutdown=poweroff"]);
            }
            ResetBehavior::Exit => {
                command.arg("-no-reboot");
            }
        }
        command
            .arg("-kernel")
            .arg(&self.kernel)
            .arg("-device")
            .arg(format!(
                "loader,file={},addr={DTB_LOAD_ADDR}",
                self.dtb.display()
            ))
            .arg("-device")
            .arg(format!(
                "loader,file={},addr={INITRAMFS_LOAD_ADDR},force-raw=on",
                self.initramfs.display()
            ));
        if self.wait_for_gdb {
            command.args(["-S", "-s"]);
        }
        append_disks(&mut command, &self.disks);
        command
    }

    /// Render the canonical command as a shell-readable multiline string.
    ///
    /// Returns display text only; this method does not invoke QEMU.
    pub(crate) fn display(&self) -> String {
        let command = self.command();
        let mut parts = Vec::new();
        parts.push(command.get_program().to_string_lossy().into_owned());
        parts.extend(
            command
                .get_args()
                .map(|arg| shell_quote(&arg.to_string_lossy())),
        );
        parts.join(" \\\n  ")
    }
}

/// Validate a user-supplied raw disk before building or starting QEMU.
/// # Arguments
/// * `path` - Existing regular image file; symlinks resolve to their target.
/// # Returns
/// Canonical UTF-8 path. No formatting, partitioning, truncation or writes occur.
/// # Errors
/// Rejects nonexistent/nonregular/non-UTF8 files and non-sector-sized images.
pub(crate) fn validate_disk(path: &Path) -> Result<PathBuf> {
    let path = path
        .canonicalize()
        .with_context(|| format!("invalid disk {}", path.display()))?;
    let metadata = path.metadata()?;
    if !metadata.is_file()
        || metadata.len() < 512
        || metadata.len() % 512 != 0
        || path.to_str().is_none()
    {
        bail!("--disk requires an existing sector-aligned regular UTF-8 raw image");
    }
    Ok(path)
}

/// Validate distinct images without modifying them.
/// # Arguments
/// * `paths` - Existing raw images in guest discovery order.
/// # Returns
/// Canonical paths for QEMU, possibly empty.
/// # Errors
/// Invalid image or duplicate image (including hard links on Unix).
pub(crate) fn validate_disks(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut disks = Vec::with_capacity(paths.len());
    #[cfg(unix)]
    let mut identities = std::collections::HashSet::new();
    for path in paths {
        let disk = validate_disk(path)?;
        #[cfg(unix)]
        let duplicate = {
            use std::os::unix::fs::MetadataExt;
            let info = disk.metadata()?;
            !identities.insert((info.dev(), info.ino()))
        };
        #[cfg(not(unix))]
        let duplicate = disks.contains(&disk);
        if duplicate {
            bail!("duplicate --disk image {}", disk.display());
        }
        disks.push(disk);
    }
    Ok(disks)
}

/// Append the same modern virtio-mmio block attachments to dump and run.
/// # Arguments
/// * `command` - QEMU command being constructed.
/// * `disks` - Validated images; an empty slice leaves diskless arguments unchanged.
/// # Returns
/// Nothing. JSON filenames prevent commas/options in paths becoming QEMU syntax.
pub(crate) fn append_disks(command: &mut Command, disks: &[PathBuf]) {
    if disks.is_empty() {
        return;
    }
    command.args(["-global", "virtio-mmio.force-legacy=false"]);
    // QEMU virt assigns the highest free MMIO slot first. Its DTB lists
    // them lowest first, so attach in reverse to preserve --disk order.
    for (index, disk) in disks.iter().enumerate().rev() {
        let file = format!("genrt-file-{index}");
        let name = format!("genrt-disk-{index}");
        command.arg("-blockdev").arg(
            serde_json::json!({
                "driver": "file", "node-name": file, "filename": disk,
            })
            .to_string(),
        );
        command.arg("-blockdev").arg(
            serde_json::json!({
                "driver": "raw", "node-name": name, "file": file,
            })
            .to_string(),
        );
        command
            .arg("-device")
            .arg(format!("virtio-blk-device,drive={name}"));
    }
}

fn shell_quote(value: &str) -> String {
    if value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-._/:,=".contains(&byte))
    {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::Profile;

    #[test]
    fn disk_dump_and_launch_share_json_attachment_and_diskless_stays_unchanged() {
        let disk = PathBuf::from("/tmp/disk,unsafe=on with 'quotes'.raw");
        let plain = Aarch64Artifacts::for_cpu_count(Profile::Debug, 4);
        let attached = plain
            .clone()
            .with_disks(vec!["first.raw".into(), disk.clone()]);
        assert_ne!(plain.dtb(), attached.dtb());
        let normal = Config::from_artifacts(&plain, PathBuf::from("init.cpio"));
        assert!(!normal.command().get_args().any(|arg| arg == "-blockdev"));
        let config = Config::from_artifacts(&attached, PathBuf::from("init.cpio"));
        let mut dump = Command::new("qemu-system-aarch64");
        append_disks(&mut dump, attached.disks());
        let expected = dump.get_args().collect::<Vec<_>>();
        let launched = config.command();
        let actual = launched.get_args().collect::<Vec<_>>();
        assert!(actual.ends_with(&expected));
        let filename: serde_json::Value =
            serde_json::from_str(expected[3].to_str().unwrap()).unwrap();
        assert_eq!(filename["filename"], disk.to_str().unwrap());
        assert_eq!(filename["driver"], "file");
        assert_eq!(filename["node-name"], "genrt-file-1");
        assert_eq!(
            expected.last().unwrap(),
            &"virtio-blk-device,drive=genrt-disk-0"
        );
    }

    #[test]
    fn disk_validation_never_creates_or_truncates_input() {
        let root = std::env::temp_dir().join(format!("genrt-raw-disk-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        assert!(validate_disk(&root).is_err());
        let path = root.join("disk.raw");
        assert!(validate_disk(&path).is_err());
        let original = [0x71; 512];
        std::fs::write(&path, original).unwrap();
        assert_eq!(validate_disk(&path).unwrap(), path.canonicalize().unwrap());
        #[cfg(unix)]
        {
            let alias = root.join("alias.raw");
            std::fs::hard_link(&path, &alias).unwrap();
            assert!(validate_disks(&[path.clone(), alias]).is_err());
        }
        assert_eq!(std::fs::read(&path).unwrap(), original);
        std::fs::write(&path, [0; 513]).unwrap();
        assert!(validate_disk(&path).is_err());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 513);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn command_uses_artifact_cpu_topology() {
        let artifacts = Aarch64Artifacts::for_cpu_count(Profile::Debug, 4);
        let config = Config::from_artifacts(&artifacts, PathBuf::from("initramfs.cpio"));
        let command = config.command();
        let args = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let smp = args
            .iter()
            .position(|arg| arg == "-smp")
            .expect("QEMU command must contain -smp");
        assert_eq!(args.get(smp + 1).map(String::as_str), Some("4"));
        assert!(!args.iter().any(|arg| arg == "-no-reboot"));
    }

    #[test]
    fn production_command_keeps_qemu_running_across_reset() {
        let artifacts = Aarch64Artifacts::for_cpu_count(Profile::Debug, 1);
        let mut config = Config::from_artifacts(&artifacts, PathBuf::from("initramfs.cpio"));
        config.reset_behavior = ResetBehavior::Reset;
        let command = config.command();
        let args = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(!args.iter().any(|arg| arg == "-no-reboot"));
        let action = args
            .iter()
            .position(|arg| arg == "-action")
            .expect("terminal QEMU command must contain -action");
        assert_eq!(
            args.get(action + 1).map(String::as_str),
            Some("reboot=reset,shutdown=poweroff")
        );
    }

    #[test]
    fn bounded_contract_can_exit_on_an_unexpected_reset() {
        let artifacts = Aarch64Artifacts::for_cpu_count(Profile::Debug, 1);
        let mut config = Config::from_artifacts(&artifacts, PathBuf::from("initramfs.cpio"));
        config.reset_behavior = ResetBehavior::Exit;
        let args = config
            .command()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(args.iter().any(|arg| arg == "-no-reboot"));
        assert!(!args.iter().any(|arg| arg == "-action"));
    }
}
