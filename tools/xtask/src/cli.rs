use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

use crate::artifacts::Profile;

/// Parsed xtask command line.
#[derive(Parser)]
#[command(name = "xtask")]
#[command(about = "Engineering workflow helper for genrt")]
pub(crate) struct Cli {
    /// Selected workflow and command-specific arguments.
    #[command(subcommand)]
    pub(crate) command: Commands,
}

/// Repository workflow commands exposed by xtask.
#[derive(Subcommand)]
pub(crate) enum Commands {
    Doctor,
    Check,
    /// Probe all utilities against the target runtime and report compatibility.
    SbaseCheck,
    TestAarch64 {
        #[arg(long)]
        case: Option<String>,
        #[arg(long)]
        list: bool,
        #[arg(long, value_enum)]
        profile: Option<Profile>,
        #[arg(long, default_value_t = 60)]
        timeout_secs: u64,
        #[arg(long, default_value = "target/test-results")]
        artifacts_dir: PathBuf,
        #[arg(long)]
        keep_going: bool,
        /// Instrument selected kernels and include opt-in diagnostic cases.
        #[arg(long)]
        wake_profile: bool,
    },
    Ci,
    Dist {
        #[arg(long)]
        tag: String,
        #[arg(long, default_value = "dist")]
        output_dir: PathBuf,
    },
    RepoTree,
    /// Create a new raw MBR/FAT32 data disk; never overwrite an existing path.
    DiskCreate {
        /// New image path; its parent directory must already exist.
        #[arg(long)]
        output: PathBuf,
        /// Total disk size in MiB; partition alignment is automatic.
        #[arg(long, default_value_t = 128)]
        size_mib: u64,
        /// FAT volume label, at most 11 printable ASCII bytes.
        #[arg(long, default_value = "GENRT", conflicts_with = "layout")]
        label: String,
        /// TOML partition sizes, labels and optional source directories.
        #[arg(long)]
        layout: Option<PathBuf>,
    },
    QemuCmd {
        /// Attach an existing raw disk read-write; repeat in guest discovery order.
        #[arg(long)]
        disk: Vec<PathBuf>,
        #[arg(long, value_enum)]
        arch: Arch,
        #[arg(long)]
        initramfs: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = Profile::Debug)]
        profile: Profile,
        /// CPU count represented by both the existing DTB and QEMU `-smp`.
        #[arg(long, default_value_t = 1)]
        cpus: usize,
        #[arg(long)]
        wake_profile: bool,
    },
    GdbCmd {
        #[arg(long, value_enum)]
        arch: Arch,
    },
    BuildAarch64 {
        /// Include a modern virtio-mmio disk in the DTB; repeat for more disks.
        #[arg(long)]
        disk: Vec<PathBuf>,
        #[arg(long, value_enum)]
        log_level: Option<LogLevel>,
        #[arg(long, value_enum, default_value_t = Profile::Debug)]
        profile: Profile,
        /// CPU count encoded in the generated DTB; supported range is 1..=4.
        #[arg(long, default_value_t = 1)]
        cpus: usize,
        #[arg(long)]
        wake_profile: bool,
    },
    /// Build the Pi 3B+ runtime with kernel, DTB and production initramfs (FIT).
    #[command(name = "build-raspberrypi-3b-plus")]
    BuildRaspberrypi3bPlus {
        /// Run finite DMA copy checks and a timed memory-copy load in a separate Pi FIT.
        #[arg(long, conflicts_with = "wake_profile")]
        dma_test: bool,
        #[arg(long)]
        wake_profile: bool,
    },
    /// Build the standalone test-only FAT benchmark for transfer to a board.
    BuildFatBench,
    /// Build the manual Raspberry Pi UART load fixture outside the product image.
    BuildUartTransferLoad,
    BuildUserHello,
    BuildUserFault,
    BuildUserReadFile,
    BuildUserShell,
    BuildUserEcho,
    BuildUserCat,
    BuildUserLs,
    BuildUserPwd,
    BuildInitramfs {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        init: Option<PathBuf>,
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = Profile::Debug)]
        profile: Profile,
    },
    RunAarch64 {
        /// Attach an existing raw disk read-write; repeat in guest discovery order.
        #[arg(long)]
        disk: Vec<PathBuf>,
        #[arg(long, value_enum)]
        log_level: Option<LogLevel>,
        #[arg(long)]
        initramfs: Option<PathBuf>,
        #[arg(long)]
        initramfs_root: Option<PathBuf>,
        #[arg(long)]
        init: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = Profile::Debug)]
        profile: Profile,
        /// CPU count encoded in the generated DTB and passed to QEMU `-smp`.
        #[arg(long, default_value_t = 1)]
        cpus: usize,
        #[arg(long)]
        wake_profile: bool,
    },
    DebugAarch64 {
        /// Attach an existing raw disk read-write; repeat in guest discovery order.
        #[arg(long)]
        disk: Vec<PathBuf>,
        #[arg(long, value_enum)]
        log_level: Option<LogLevel>,
        #[arg(long)]
        initramfs: Option<PathBuf>,
        #[arg(long)]
        initramfs_root: Option<PathBuf>,
        #[arg(long)]
        init: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = Profile::Debug)]
        profile: Profile,
        /// CPU count encoded in the generated DTB and passed to QEMU `-smp`.
        #[arg(long, default_value_t = 1)]
        cpus: usize,
        #[arg(long)]
        wake_profile: bool,
    },
}

/// Architecture selector retained by command-preview helpers.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum Arch {
    Aarch64,
    X8664,
    Riscv64,
}

/// Compile-time kernel logging threshold.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    /// Return the Cargo feature corresponding to this log threshold.
    ///
    /// The returned static string can be passed directly in a feature list and
    /// requires no allocation.
    pub(crate) const fn feature_name(self) -> &'static str {
        match self {
            Self::Error => "log-level-error",
            Self::Warn => "log-level-warn",
            Self::Info => "log-level-info",
            Self::Debug => "log-level-debug",
            Self::Trace => "log-level-trace",
        }
    }
}
