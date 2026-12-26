use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};
use flate2::{Compression, GzBuilder};
use semver::Version;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tar::{Builder, Header};

use crate::{
    artifacts::{AARCH64_TARGET, Aarch64Artifacts, Profile},
    cli::LogLevel,
    hardware, initramfs, qemu,
    test::{self, Options, PreparedArtifacts},
    workflow,
};

mod launcher;

#[derive(Serialize)]
struct Manifest {
    project: &'static str,
    tag: String,
    prerelease: bool,
    git_commit: String,
    target: &'static str,
    cargo_profile: &'static str,
    kernel_features: Vec<String>,
    rustc_version: String,
    cargo_version: String,
    qemu_version: String,
    clang_version: String,
    aarch64_gcc_version: String,
    picolibc_version: String,
    llvm_ar_version: String,
    lld_version: String,
    files: Vec<ManifestFile>,
}

#[derive(Serialize)]
struct ManifestFile {
    path: String,
    sha256: String,
}

#[derive(Serialize)]
struct HardwareManifest {
    #[serde(flatten)]
    build: Manifest,
    platform: &'static str,
    kernel_verification: &'static str,
    userspace_verification: &'static str,
    kernel_elf_sha256: String,
    dtb_sha256: String,
    initramfs_sha256: String,
    dtc_version: String,
    mkimage_version: String,
    dumpimage_version: String,
    llvm_objcopy_version: String,
}

/// Verify and package tagged AArch64 QEMU and Raspberry Pi release artifacts.
///
/// # Arguments
///
/// * tag - Version label in v-prefixed SemVer form.
/// * output_dir - Directory receiving the QEMU archive, Pi FIT/manifest, and
///   SHA256SUMS. Unrelated existing output entries are rejected, never deleted.
///
/// # Returns
///
/// Returns success after checks, contract suites, production artifact
/// verification, and deterministic packaging complete.
///
/// # Errors
///
/// Returns an error for an invalid/unreachable tag, any failed gate, tool or
/// filesystem failure, or checksum/package generation failure.
pub(crate) fn run(tag: &str, output_dir: &Path) -> Result<()> {
    let version = parse_release_tag(tag)?;
    verify_release_source(tag)?;
    verify_existing_tag_reachable_from_main(tag)?;

    workflow::check()?;
    test::run(Options::ci_default())?;

    let artifacts = workflow::build_aarch64(Profile::Release, Some(LogLevel::Info), &[])?;
    crate::artifacts::verify_production_kernel(&artifacts.kernel_elf())?;
    let users = workflow::build_production_user_artifacts(Profile::Release, true)?;
    test::verify_product_contract_coverage(&users)?;

    let userspace_initramfs = test::prepare_userspace_contract_initramfs(
        Profile::Release,
        artifacts.root().join("release-userspace-contract.cpio"),
        &users,
    )?;
    run_prepared_contract("userspace-contract", &artifacts, userspace_initramfs)?;
    let userspace_contract_manifest =
        initramfs::manifest_path(&artifacts.root().join("release-userspace-contract.cpio"));
    let shell_initramfs = test::prepare_shell_contract_initramfs(
        Profile::Release,
        artifacts.root().join("release-shell-contract.cpio"),
        &users,
    )?;
    run_prepared_contract("shell-contract", &artifacts, shell_initramfs)?;

    let shell_contract_manifest =
        initramfs::manifest_path(&artifacts.root().join("release-shell-contract.cpio"));
    let reboot_initramfs = test::prepare_reboot_contract_initramfs(
        Profile::Release,
        artifacts.root().join("release-reboot-contract.cpio"),
        &users,
    )?;
    run_prepared_contract("reboot-contract", &artifacts, reboot_initramfs)?;
    let reboot_contract_manifest =
        initramfs::manifest_path(&artifacts.root().join("release-reboot-contract.cpio"));
    let poweroff_initramfs = test::prepare_poweroff_contract_initramfs(
        Profile::Release,
        artifacts.root().join("release-poweroff-contract.cpio"),
        &users,
    )?;
    run_prepared_contract("poweroff-contract", &artifacts, poweroff_initramfs)?;
    let poweroff_contract_manifest =
        initramfs::manifest_path(&artifacts.root().join("release-poweroff-contract.cpio"));

    let release_initramfs =
        workflow::build_initramfs_with_users(Profile::Release, None, None, None, &users)?;
    let release_manifest = initramfs::manifest_path(&release_initramfs);
    initramfs::verify(
        &release_initramfs,
        &release_manifest,
        initramfs::Policy::Production,
    )?;
    verify_userspace_identity(
        &users,
        &release_manifest,
        &userspace_contract_manifest,
        &shell_contract_manifest,
        &reboot_contract_manifest,
        &poweroff_contract_manifest,
    )?;
    let prepared = PreparedArtifacts {
        artifacts: artifacts.clone(),
        initramfs: release_initramfs,
    };

    // The kernel and userspace stay byte-identical to the tested artifacts.
    // Additional topology support needs only sanitized DTBs, not a rebuild.
    for cpu_count in 2..=qemu::MAX_CPUS {
        workflow::generate_qemu_virt_dtb(&Aarch64Artifacts::for_cpu_count(
            Profile::Release,
            cpu_count,
        ))?;
    }

    // Pi uses a distinct platform kernel, but never rebuilds the dynamically
    // tested userspace or substitutes a stale hardware-build initramfs.
    let pi = hardware::build_release(&prepared.initramfs)?;
    if sha256_file(&pi.initramfs)? != sha256_file(&prepared.initramfs)? {
        bail!("Pi FIT initramfs differs from verified QEMU release initramfs");
    }
    fs::create_dir_all(output_dir)
        .with_context(|| format!("failed to create {}", output_dir.display()))?;
    let archive = package(tag, &version, output_dir, &prepared)?;
    let mut assets = vec![archive];
    assets.extend(package_hardware(tag, &version, output_dir, &pi)?);
    write_checksums(output_dir, &assets)
}

fn verify_userspace_identity(
    users: &workflow::ProductionUserArtifacts,
    release: &Path,
    userspace_contract: &Path,
    shell_contract: &Path,
    reboot_contract: &Path,
    poweroff_contract: &Path,
) -> Result<()> {
    let invocation_plan = crate::product_contract::Plan::load()?;
    for program in users.programs() {
        let release_hash = initramfs::entry_sha256(release, program.install())?
            .ok_or_else(|| anyhow::anyhow!("release manifest has no {}", program.install()))?;
        let built_hash = sha256_file(program.elf())?;
        if release_hash != built_hash {
            bail!(
                "release {} differs from built {} ELF",
                program.install(),
                program.name()
            );
        }
        if program.contract() == "structural" {
            println!(
                "release coverage: {} present_in_contract_image=false invocation_declared=false invocation_executed=false contract_passed=false structural_only=true path={}",
                program.name(),
                program.install()
            );
            continue;
        }
        let contract_manifest = match program.contract() {
            "shell" => shell_contract,
            "userspace" => userspace_contract,
            "reboot" => reboot_contract,
            "poweroff" => poweroff_contract,
            other => bail!("unsupported product contract role {other:?}"),
        };
        let tested_hash = initramfs::entry_sha256(contract_manifest, program.contract_install())?
            .ok_or_else(|| {
            anyhow::anyhow!(
                "{} contract manifest has no {}",
                program.contract(),
                program.contract_install()
            )
        })?;
        if release_hash != tested_hash {
            bail!(
                "release {} differs from dynamically tested {} ELF",
                program.install(),
                program.name()
            );
        }
        let invocation = invocation_plan.for_program(program.name()).ok_or_else(|| {
            anyhow::anyhow!("missing invocation for dynamic program {}", program.name())
        })?;
        println!(
            "release coverage: {} present_in_contract_image=true invocation_declared=true invocation_executed=true contract_passed=true structural_only=false role={} case={} path={} expected_exit={:?} terminal={:?}",
            program.name(),
            program.contract(),
            invocation.case(),
            invocation.path(),
            invocation.expected_exit(),
            invocation.terminal()
        );
    }
    Ok(())
}

fn run_prepared_contract(
    case: &str,
    artifacts: &crate::artifacts::Aarch64Artifacts,
    initramfs: PathBuf,
) -> Result<()> {
    test::run(Options {
        wake_profile: false,
        case: Some(case.to_owned()),
        list: false,
        profile: Some(Profile::Release),
        timeout_secs: 90,
        artifacts_dir: PathBuf::from("target/production-contracts"),
        keep_going: false,
        prepared: Some(PreparedArtifacts {
            artifacts: artifacts.clone(),
            initramfs,
        }),
    })
}

fn parse_release_tag(tag: &str) -> Result<Version> {
    let raw = tag
        .strip_prefix('v')
        .ok_or_else(|| anyhow::anyhow!("release tag must start with 'v'"))?;
    if raw.is_empty() || raw.starts_with('v') {
        bail!("invalid release tag {tag:?}");
    }
    Version::parse(raw).with_context(|| format!("invalid SemVer release tag {tag:?}"))
}

fn verify_existing_tag_reachable_from_main(tag: &str) -> Result<()> {
    let tag_ref = format!("refs/tags/{tag}");
    if !command_success(Command::new("git").args(["show-ref", "--verify", "--quiet", &tag_ref]))? {
        println!("dist: {tag} is a local version label; no Git tag reachability check required");
        return Ok(());
    }
    let main_ref = if command_success(Command::new("git").args([
        "show-ref",
        "--verify",
        "--quiet",
        "refs/remotes/origin/main",
    ]))? {
        "refs/remotes/origin/main"
    } else {
        "refs/heads/main"
    };
    if !command_success(Command::new("git").args([
        "merge-base",
        "--is-ancestor",
        &tag_ref,
        main_ref,
    ]))? {
        bail!("tag {tag} is not reachable from {main_ref}");
    }
    Ok(())
}

fn verify_release_source(tag: &str) -> Result<()> {
    let tag_ref = format!("refs/tags/{tag}");
    if !command_success(Command::new("git").args(["show-ref", "--verify", "--quiet", &tag_ref]))? {
        return Ok(());
    }
    let tag_commit =
        command_line(Command::new("git").args(["rev-parse", &format!("{tag}^{{commit}}")]))?;
    let head = command_line(Command::new("git").args(["rev-parse", "HEAD"]))?;
    if tag_commit != head {
        bail!("release tag {tag} points to {tag_commit}, but HEAD is {head}");
    }
    let status = command_line(Command::new("git").args(["status", "--porcelain"]))?;
    if !status.is_empty() {
        bail!("release tag builds require a clean worktree");
    }
    Ok(())
}

fn package(
    tag: &str,
    version: &Version,
    output_dir: &Path,
    prepared: &PreparedArtifacts,
) -> Result<PathBuf> {
    let bundle_name = format!("genrt-aarch64-qemu-virt-{tag}");
    let staging = output_dir.join(".staging").join(&bundle_name);
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;

    let initramfs_manifest = initramfs::manifest_path(&prepared.initramfs);
    let mut sources = vec![
        ("genrt-aarch64.elf", prepared.artifacts.kernel_elf()),
        ("initramfs.cpio", prepared.initramfs.clone()),
        ("initramfs.manifest.json", initramfs_manifest),
        ("LICENSE", PathBuf::from("LICENSE")),
    ];
    // DTB basenames come from the same artifact model used by run/debug.
    let dtbs = (1..=qemu::MAX_CPUS)
        .map(|count| Aarch64Artifacts::for_cpu_count(Profile::Release, count).dtb())
        .collect::<Vec<_>>();
    for dtb in &dtbs {
        sources.push((dtb.file_name().unwrap().to_str().unwrap(), dtb.clone()));
    }
    for (name, source) in &sources {
        fs::copy(source, staging.join(name))
            .with_context(|| format!("failed to stage release artifact {}", source.display()))?;
    }

    fs::write(staging.join("run.sh"), launcher::script())?;
    fs::write(staging.join("RUN.md"), launcher::guide())?;

    let files = bundle_files()
        .iter()
        .filter(|name| *name != "manifest.json")
        .map(|name| {
            Ok(ManifestFile {
                path: name.clone(),
                sha256: sha256_file(&staging.join(name))?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let manifest = build_manifest(tag, version, vec!["log-level-info".to_owned()], files)?;
    fs::write(
        staging.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    verify_bundle(&staging, &manifest)?;

    let epoch = command_line(Command::new("git").args(["show", "-s", "--format=%ct", "HEAD"]))?
        .parse::<u64>()
        .context("tag commit timestamp is not an integer")?;
    let archive = output_dir.join(format!("{bundle_name}.tar.gz"));
    write_deterministic_archive(&archive, &bundle_name, &staging, epoch)?;
    let repeated = staging.join("repeat.tar.gz");
    write_deterministic_archive(&repeated, &bundle_name, &staging, epoch)?;
    if sha256_file(&archive)? != sha256_file(&repeated)? {
        bail!("release archive serialization is not deterministic");
    }
    fs::remove_dir_all(output_dir.join(".staging"))?;
    println!("built {}", archive.display());
    Ok(archive)
}

fn build_manifest(
    tag: &str,
    version: &Version,
    kernel_features: Vec<String>,
    files: Vec<ManifestFile>,
) -> Result<Manifest> {
    Ok(Manifest {
        project: "genrt",
        tag: tag.to_owned(),
        prerelease: !version.pre.is_empty(),
        git_commit: command_line(Command::new("git").args(["rev-parse", "HEAD"]))?,
        target: AARCH64_TARGET,
        cargo_profile: "release",
        kernel_features,
        rustc_version: command_line(Command::new("rustc").arg("--version"))?,
        cargo_version: command_line(Command::new("cargo").arg("--version"))?,
        qemu_version: command_first_line(Command::new("qemu-system-aarch64").arg("--version"))?,
        aarch64_gcc_version: command_first_line(
            Command::new("aarch64-linux-gnu-gcc").arg("--version"),
        )?,
        picolibc_version: "1.8.12".to_owned(),
        clang_version: command_first_line(Command::new("clang").arg("--version"))?,
        llvm_ar_version: command_line(Command::new("llvm-ar").arg("--version"))?,
        lld_version: command_first_line(Command::new("ld.lld").arg("--version"))?,
        files,
    })
}

fn package_hardware(
    tag: &str,
    version: &Version,
    output_dir: &Path,
    pi: &hardware::Artifacts,
) -> Result<Vec<PathBuf>> {
    crate::artifacts::verify_production_kernel(&pi.kernel_elf)?;
    let name = format!("genrt-raspberrypi-3b-plus-{tag}");
    let fit = output_dir.join(format!("{name}.itb"));
    let expected = sha256_file(&pi.image)?;
    fs::copy(&pi.image, &fit)?;
    if sha256_file(&fit)? != expected {
        bail!("staged Pi FIT differs from verified build");
    }
    let manifest = HardwareManifest {
        build: build_manifest(
            tag,
            version,
            vec![hardware::RELEASE_FEATURE.to_owned()],
            vec![ManifestFile {
                path: format!("{name}.itb"),
                sha256: expected,
            }],
        )?,
        platform: "raspberrypi-3b-plus",
        kernel_verification: "structural-only; no automated physical-board boot",
        userspace_verification: "production ELFs byte-identical to QEMU contracts",
        kernel_elf_sha256: sha256_file(&pi.kernel_elf)?,
        dtb_sha256: sha256_file(&pi.dtb)?,
        initramfs_sha256: sha256_file(&pi.initramfs)?,
        dtc_version: command_first_line(Command::new("dtc").arg("--version"))?,
        mkimage_version: command_first_line(Command::new("mkimage").arg("-V"))?,
        dumpimage_version: command_first_line(Command::new("dumpimage").arg("-V"))?,
        llvm_objcopy_version: command_line(Command::new("llvm-objcopy").arg("--version"))?,
    };
    let metadata = output_dir.join(format!("{name}.manifest.json"));
    fs::write(&metadata, serde_json::to_vec_pretty(&manifest)?)?;
    println!("built {}", fit.display());
    Ok(vec![fit, metadata])
}

fn write_checksums(output_dir: &Path, assets: &[PathBuf]) -> Result<()> {
    let mut names = assets
        .iter()
        .map(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("invalid release asset {}", path.display()))
        })
        .collect::<Result<Vec<_>>>()?;
    names.sort();
    let mut actual = fs::read_dir(output_dir)?
        .map(|entry| {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                bail!("release output must contain only regular files");
            }
            Ok(entry.file_name().to_string_lossy().into_owned())
        })
        .collect::<Result<Vec<_>>>()?;
    actual.retain(|name| name != "SHA256SUMS");
    actual.sort();
    if actual != names {
        bail!("release output does not match declared assets; use a dedicated directory");
    }
    let checksum = names
        .iter()
        .map(|name| {
            Ok(format!(
                "{}  {name}\n",
                sha256_file(&output_dir.join(name))?
            ))
        })
        .collect::<Result<String>>()?;
    fs::write(output_dir.join("SHA256SUMS"), checksum)?;
    Ok(())
}

// One sorted inventory owns both manifest coverage and tar membership. The
// manifest cannot hash itself; SHA256SUMS covers it through the whole archive.
fn bundle_files() -> Vec<String> {
    let mut files = [
        "genrt-aarch64.elf",
        "initramfs.cpio",
        "initramfs.manifest.json",
        "LICENSE",
        "manifest.json",
        "RUN.md",
        "run.sh",
    ]
    .map(str::to_owned)
    .to_vec();
    files.extend(
        (1..=qemu::MAX_CPUS)
            .map(|count| launcher::config(count).dtb.to_string_lossy().into_owned()),
    );
    files.sort();
    files
}

fn verify_bundle(root: &Path, manifest: &Manifest) -> Result<()> {
    let mut actual = fs::read_dir(root)?
        .map(|entry| {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                bail!("release entry must be a regular file: {:?}", entry.path());
            }
            Ok(entry.file_name().to_string_lossy().into_owned())
        })
        .collect::<Result<Vec<_>>>()?;
    actual.sort();
    if actual != bundle_files() {
        bail!("release inventory does not match the declared bundle");
    }
    let expected = actual.iter().filter(|name| *name != "manifest.json");
    if !expected.eq(manifest.files.iter().map(|file| &file.path)) {
        bail!("release manifest does not cover the exact payload");
    }
    for file in &manifest.files {
        if sha256_file(&root.join(&file.path))? != file.sha256 {
            bail!("release hash mismatch for {}", file.path);
        }
    }
    Ok(())
}

fn write_deterministic_archive(
    output: &Path,
    root_name: &str,
    root: &Path,
    epoch: u64,
) -> Result<()> {
    let file = File::create(output)?;
    let encoder = GzBuilder::new()
        .mtime(u32::try_from(epoch).unwrap_or(u32::MAX))
        .write(file, Compression::best());
    let mut tar = Builder::new(encoder);
    for name in bundle_files() {
        let path = root.join(&name);
        let mut source = File::open(&path)?;
        let size = source.metadata()?.len();
        let mut header = Header::new_gnu();
        header.set_size(size);
        header.set_mode(if name.ends_with(".elf") || name == "run.sh" {
            0o755
        } else {
            0o644
        });
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(epoch);
        header.set_cksum();
        tar.append_data(&mut header, format!("{root_name}/{name}"), &mut source)?;
    }
    tar.into_inner()?.finish()?;
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn command_success(command: &mut Command) -> Result<bool> {
    Ok(command.status()?.success())
}

fn command_line(command: &mut Command) -> Result<String> {
    let output = command.output()?;
    if !output.status.success() {
        bail!(
            "command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn command_first_line(command: &mut Command) -> Result<String> {
    Ok(command_line(command)?
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "genrt-dist-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn validates_release_tags() {
        assert!(parse_release_tag("v0.1.0").is_ok());
        assert!(parse_release_tag("v1.0.0-rc.2").is_ok());
        assert!(parse_release_tag("1.0.0").is_err());
        assert!(parse_release_tag("vnot-semver").is_err());
    }

    #[test]
    fn checksums_cover_all_platform_assets_and_reject_missing_or_extra_entries() {
        let directory = temp_dir();
        let assets = [
            directory.join("qemu.tar.gz"),
            directory.join("pi.itb"),
            directory.join("pi.manifest.json"),
        ];
        for (index, path) in assets.iter().enumerate() {
            fs::write(path, format!("asset-{index}")).unwrap();
        }
        write_checksums(&directory, &assets).unwrap();
        let first = fs::read_to_string(directory.join("SHA256SUMS")).unwrap();
        let expected = ["pi.itb", "pi.manifest.json", "qemu.tar.gz"]
            .iter()
            .map(|name| format!("{}  {name}\n", sha256_file(&directory.join(name)).unwrap()))
            .collect::<String>();
        assert_eq!(first, expected);
        let mut reversed = assets.clone();
        reversed.reverse();
        write_checksums(&directory, &reversed).unwrap();
        assert_eq!(
            fs::read_to_string(directory.join("SHA256SUMS")).unwrap(),
            first
        );

        fs::write(directory.join("unrelated"), "keep").unwrap();
        assert!(write_checksums(&directory, &assets).is_err());
        assert_eq!(
            fs::read_to_string(directory.join("unrelated")).unwrap(),
            "keep"
        );
        fs::remove_file(directory.join("unrelated")).unwrap();
        fs::remove_file(&assets[1]).unwrap();
        assert!(write_checksums(&directory, &assets).is_err());
        fs::create_dir(&assets[1]).unwrap();
        assert!(write_checksums(&directory, &assets).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    fn sample_manifest() -> Manifest {
        Manifest {
            project: "genrt",
            tag: "v1.0.0".to_owned(),
            prerelease: false,
            git_commit: "abc".to_owned(),
            target: AARCH64_TARGET,
            cargo_profile: "release",
            kernel_features: Vec::new(),
            rustc_version: "rustc".to_owned(),
            cargo_version: "cargo".to_owned(),
            qemu_version: "qemu".to_owned(),
            aarch64_gcc_version: "gcc".to_owned(),
            picolibc_version: "1.8.12".to_owned(),
            clang_version: "clang".to_owned(),
            llvm_ar_version: "llvm-ar".to_owned(),
            lld_version: "lld".to_owned(),
            files: vec![ManifestFile {
                path: "LICENSE".to_owned(),
                sha256: "00".to_owned(),
            }],
        }
    }

    #[test]
    fn manifest_and_checksum_are_stable_json_and_text() {
        let manifest = sample_manifest();
        let json = serde_json::to_string(&manifest).unwrap();
        assert!(json.contains("\"tag\":\"v1.0.0\""));
        assert!(json.contains("\"path\":\"LICENSE\""));
        assert!(json.contains("\"llvm_ar_version\":\"llvm-ar\""));
        assert_eq!(
            format!("{}  {}\n", "00", "archive.tar.gz"),
            "00  archive.tar.gz\n"
        );
    }

    #[test]
    fn bundle_round_trip_preserves_inventory_hashes_modes_and_bytes() {
        let directory = temp_dir();
        let staging = directory.join("staging");
        fs::create_dir(&staging).unwrap();
        for name in bundle_files() {
            fs::write(staging.join(&name), name.as_bytes()).unwrap();
        }
        fs::write(staging.join("run.sh"), launcher::script()).unwrap();
        fs::write(staging.join("RUN.md"), launcher::guide()).unwrap();
        let mut manifest = sample_manifest();
        manifest.files = bundle_files()
            .into_iter()
            .filter(|name| name != "manifest.json")
            .map(|path| ManifestFile {
                sha256: sha256_file(&staging.join(&path)).unwrap(),
                path,
            })
            .collect();
        fs::write(
            staging.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        verify_bundle(&staging, &manifest).unwrap();

        let first = directory.join("first.tar.gz");
        let second = directory.join("second.tar.gz");
        write_deterministic_archive(&first, "bundle", &staging, 123).unwrap();
        write_deterministic_archive(&second, "bundle", &staging, 123).unwrap();
        assert_eq!(fs::read(&first).unwrap(), fs::read(&second).unwrap());
        let mut archive =
            tar::Archive::new(flate2::read::GzDecoder::new(File::open(&first).unwrap()));
        let mut names = Vec::new();
        for entry in archive.entries().unwrap() {
            let entry = entry.unwrap();
            let path = entry.path().unwrap().into_owned();
            let name = path.strip_prefix("bundle").unwrap().to_str().unwrap();
            names.push(name.to_owned());
            assert_eq!(entry.header().uid().unwrap(), 0);
            assert_eq!(entry.header().gid().unwrap(), 0);
            assert_eq!(entry.header().mtime().unwrap(), 123);
            assert_eq!(
                entry.header().mode().unwrap(),
                if name == "run.sh" || name.ends_with(".elf") {
                    0o755
                } else {
                    0o644
                }
            );
        }
        assert_eq!(names, bundle_files());
        let extracted = directory.join("extracted");
        tar::Archive::new(flate2::read::GzDecoder::new(File::open(&first).unwrap()))
            .unpack(&extracted)
            .unwrap();
        verify_bundle(&extracted.join("bundle"), &manifest).unwrap();
        #[cfg(unix)]
        assert!(
            Command::new(extracted.join("bundle/run.sh"))
                .arg("--help")
                .output()
                .unwrap()
                .status
                .success()
        );

        fs::write(staging.join("run.sh"), "tampered").unwrap();
        assert!(verify_bundle(&staging, &manifest).is_err());
        fs::write(staging.join("run.sh"), launcher::script()).unwrap();
        let omitted = manifest.files.pop().unwrap();
        assert!(verify_bundle(&staging, &manifest).is_err());
        manifest.files.push(omitted);
        fs::write(staging.join("unexpected"), "extra").unwrap();
        assert!(verify_bundle(&staging, &manifest).is_err());
        fs::remove_dir_all(directory).unwrap();
    }
}
