//! Explicitly owned storage-contract fixture. Never formats a user --disk path.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
};

const OFFSET: u64 = 1024 * 1024;
const PARTITION_BYTES: u64 = 64 * 1024 * 1024;
const PAYLOAD_BYTES: usize = 2 * 65536 + 37;

/// Create FAT and raw test images, never format a user disk.
/// # Arguments
/// * `directory` - Case artifact directory owning all generated files.
/// # Returns
/// Canonical image paths in guest discovery order.
/// # Errors
/// Filesystem, invalid path, missing host tools or bounded subprocess failures.
pub(super) fn prepare(directory: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(directory)?;
    let image = directory.join("storage-test.raw");
    if image.exists() || image.is_symlink() {
        fs::remove_file(&image)?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&image)?;
    file.set_len(OFFSET + 2 * PARTITION_BYTES)?;
    let mut mbr = [0u8; 512];
    for index in 0..2 {
        let entry = 446 + index * 16;
        let start = OFFSET + index as u64 * PARTITION_BYTES;
        mbr[entry + 4] = 0x0c;
        mbr[entry + 8..entry + 12].copy_from_slice(&((start / 512) as u32).to_le_bytes());
        mbr[entry + 12..entry + 16]
            .copy_from_slice(&((PARTITION_BYTES / 512) as u32).to_le_bytes());
    }
    mbr[510..].copy_from_slice(&[0x55, 0xaa]);
    file.write_all(&mbr)?;
    file.sync_all()?;
    drop(file);
    for (index, label) in ["GENRTTEST", "GENRTEXTRA"].into_iter().enumerate() {
        let sector = ((OFFSET + index as u64 * PARTITION_BYTES) / 512).to_string();
        run(
            "mkfs.fat",
            &[
                "--invariant",
                "-F",
                "32",
                "-s",
                "1",
                "-i",
                &format!("0024002{}", index + 4),
                "-n",
                label,
                "-h",
                &sector,
                &format!("--offset={sector}"),
                image.to_str().context("non-UTF8 test image")?,
                &(PARTITION_BYTES / 1024).to_string(),
            ],
            None,
        )?;
    }
    let spec = format!("{}@@{OFFSET}", image.canonicalize()?.display());
    run("mmd", &["-i", &spec, "::/SUB"], None)?;
    run("mmd", &["-i", &spec, "::/EXTRA"], None)?;
    let seed = directory.join("seed.txt");
    fs::write(&seed, b"host FAT seed\n")?;
    // 2023-11-14 22:13:20 UTC, exactly representable in a FAT directory.
    fs::File::open(&seed)?
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))?;
    run(
        "mcopy",
        &[
            "-m",
            "-i",
            &spec,
            seed.to_str().context("non-UTF8 test path")?,
            "::/SUB/seed.txt",
        ],
        None,
    )?;
    let extra = directory.join("extra.txt");
    fs::write(&extra, b"second FAT seed\n")?;
    let extra_spec = format!(
        "{}@@{}",
        image.canonicalize()?.display(),
        OFFSET + PARTITION_BYTES
    );
    run(
        "mcopy",
        &[
            "-i",
            &extra_spec,
            extra.to_str().context("non-UTF8 test path")?,
            "::/seed.txt",
        ],
        None,
    )?;
    let mut path = "::/DEEP".to_owned();
    let mut directories = vec!["-i".to_owned(), spec.clone()];
    for depth in 0..31 {
        directories.push(path.clone());
        if depth != 30 {
            path.push_str("/d");
        }
    }
    run(
        "mmd",
        &directories.iter().map(String::as_str).collect::<Vec<_>>(),
        None,
    )?;
    run(
        "mcopy",
        &[
            "-i",
            &spec,
            seed.to_str().context("non-UTF8 seed")?,
            &format!("{path}/leaf.txt"),
        ],
        None,
    )?;
    seed_traversal(directory, &spec)?;
    let raw = directory.join("storage-raw.raw");
    if raw.exists() || raw.is_symlink() {
        fs::remove_file(&raw)?;
    }
    fs::File::create_new(&raw)?.write_all(&raw_fixture())?;
    crate::qemu::validate_disks(&[image, raw])
}

// A non-FAT partition in slot 3, with distinguishable sectors and space
// outside the partition at both ends to catch translation and EOF errors.
fn raw_fixture() -> Vec<u8> {
    let mut image = vec![0; 261 * 512];
    let entry = 446 + 2 * 16;
    image[entry + 4] = 0x83;
    image[entry + 8..entry + 12].copy_from_slice(&2u32.to_le_bytes());
    image[entry + 12..entry + 16].copy_from_slice(&258u32.to_le_bytes());
    image[510..512].copy_from_slice(&[0x55, 0xaa]);
    for (i, byte) in image[2 * 512..260 * 512].iter_mut().enumerate() {
        *byte = pattern(i);
    }
    image
}

fn pattern(i: usize) -> u8 {
    (i * 37 + 11 + (i >> 9) + (i % 2) * (i >> 17)) as u8
}

// Reuse the same 256 small source files in 17 separate FAT directories.
// Each partition-relative directory slot is a distinct object, even for
// identical names. Bound host work to one mcopy process per directory.
fn seed_traversal(directory: &Path, spec: &str) -> Result<()> {
    let source = crate::disk::Staging::new(directory)?;
    let mut files = Vec::new();
    for index in 0..256 {
        let path = source.path().join(format!("F{index:03}"));
        let mut file = fs::File::create_new(&path)?;
        file.write_all(&[index as u8])?;
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))?;
        files.push(path);
    }
    run("mmd", &["-i", spec, "::/SCALE"], None)?;
    for shard in 0..17 {
        let target = format!("::/SCALE/D{shard:02}");
        run("mmd", &["-i", spec, &target], None)?;
        let mut args = vec!["-m", "-i", spec];
        for path in &files {
            args.push(path.to_str().context("non-UTF8 traversal seed path")?);
        }
        args.push(&target);
        run("mcopy", &args, None)?;
    }
    Ok(())
}

/// Independently extract, compare and structurally check the stopped guest disk.
/// # Arguments
/// * `directory` - Same owned case directory used by `prepare`, after QEMU reap.
/// # Returns
/// Success after exact payload comparison and fsck; retains checksum/evidence.
/// # Errors
/// Missing/corrupt payload, mismatch, host-tool timeout/failure or filesystem I/O.
pub(super) fn verify(directory: &Path) -> Result<()> {
    if fs::read(directory.join("storage-raw.raw"))? != raw_fixture() {
        bail!("read-only block fixture changed");
    }
    let image = directory.join("storage-test.raw");
    let spec = format!("{}@@{OFFSET}", image.canonicalize()?.display());
    for (name, expected) in [
        ("LIFE.BIN", b"new\0\0\0\0\0".as_slice()),
        ("REDIRECT.TXT", b"first\nsecond\n".as_slice()),
        ("COPY.TXT", b"first\nsecond\nrecovered\n".as_slice()),
        ("COMPLETED.TXT", b"completed\n".as_slice()),
        ("TAB_COPY.TXT", b"completed\n".as_slice()),
    ] {
        let extracted = directory.join(format!("{name}.host.txt"));
        run(
            "mcopy",
            &["-o", "-i", &spec, &format!("::/{name}")],
            Some(&extracted),
        )?;
        if fs::read(&extracted)? != expected {
            bail!("host extraction differs from expected content in {name}");
        }
    }
    let output = directory.join("persist.host.bin");
    run(
        "mcopy",
        &["-o", "-i", &spec, "::/PERSIST.BIN"],
        Some(&output),
    )?;
    let actual = fs::read(&output)?;
    let expected = (0..PAYLOAD_BYTES).map(pattern).collect::<Vec<_>>();
    if actual != expected {
        bail!("host FAT extraction differs from expected persistent payload");
    }
    let hash = format!("{:x}", Sha256::digest(&actual));
    fs::write(
        directory.join("persistence.sha256"),
        format!("{hash}  PERSIST.BIN\n"),
    )?;
    // fsck needs a volume, not an MBR image. Extract a bounded test-only copy.
    for index in 0..2 {
        let mut source = fs::File::open(&image)?;
        source.seek(SeekFrom::Start(OFFSET + index * PARTITION_BYTES))?;
        let partition = directory.join(format!("partition{}.host.fat", index + 1));
        let mut destination = fs::File::create(&partition)?;
        let copied = std::io::copy(
            &mut std::io::Read::take(source, PARTITION_BYTES),
            &mut destination,
        )?;
        if copied != PARTITION_BYTES {
            bail!("short FAT partition extraction");
        }
        drop(destination);
        run("fsck.fat", &["-n"], Some(&partition))?;
    }
    Ok(())
}

fn run(tool: &str, arguments: &[&str], last: Option<&Path>) -> Result<()> {
    let mut command = Command::new("timeout");
    command
        .env("TZ", "UTC0")
        .args(["20s", tool])
        .args(arguments);
    if let Some(path) = last {
        command.arg(path);
    }
    let output = command
        .output()
        .with_context(|| format!("failed to run {tool}; install dosfstools and mtools"))?;
    if !output.status.success() {
        bail!(
            "{tool} failed: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persistence_fixture_has_bounded_sector_aligned_partitions() {
        assert_eq!(OFFSET % 512, 0);
        assert_eq!(PARTITION_BYTES % 512, 0);
        assert!(PAYLOAD_BYTES > 4096 && PAYLOAD_BYTES < PARTITION_BYTES as usize);
    }
}
