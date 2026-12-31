//! Pinned upstream inventory, target-only build and runtime compatibility report.
use super::{
    AARCH64_USER_CRT0, Aarch64Artifacts, Profile, aarch64_user_compile_args, build_user_support,
    command_stdout, run_checked, user_linker,
};
use crate::{picolibc, product};
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

const ARCHIVE: &str = "user/c/third_party/sbase-0.1.tar.gz";
const SHA256: &str = "86f6bb67bcc7df3ba7a3f11da72eaeb2cf58c23e9a35a7dbcd316395d934c634";
const PATCHES: &[&str] = &["sbase-sleep.patch", "sbase-exec.patch", "sbase-copy.patch"];

/// Upstream and local changes shipped in each release image.
#[derive(serde::Serialize)]
pub(crate) struct Provenance {
    version: &'static str,
    source_sha256: &'static str,
    patches_sha256: BTreeMap<&'static str, String>,
    license: &'static str,
}

/// Identify the verified archive and patches used by the build.
/// # Returns
/// Deterministically ordered release metadata.
/// # Errors
/// Invalid archive or unreadable patch.
pub(crate) fn provenance() -> Result<Provenance> {
    archive()?;
    let mut patches_sha256 = BTreeMap::new();
    for &name in PATCHES {
        patches_sha256.insert(
            name,
            format!("{:x}", Sha256::digest(fs::read(vendor(name))?)),
        );
    }
    Ok(Provenance {
        version: "0.1",
        source_sha256: SHA256,
        patches_sha256,
        license: "MIT and per-file terms; see /usr/share/licenses/SBASE-LICENSE and /usr/share/licenses/SBASE-NOTICES",
    })
}

fn vendor(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../user/c/third_party")
        .join(name)
}

fn verified(bytes: &[u8]) -> Result<()> {
    ensure!(
        format!("{:x}", Sha256::digest(bytes)) == SHA256,
        "invalid {ARCHIVE} SHA-256"
    );
    Ok(())
}

fn archive() -> Result<tar::Archive<GzDecoder<&'static [u8]>>> {
    static SOURCE: OnceLock<Vec<u8>> = OnceLock::new();
    if SOURCE.get().is_none() {
        let bytes = fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(ARCHIVE),
        )?;
        verified(&bytes)?;
        let _ = SOURCE.set(bytes);
    }
    Ok(tar::Archive::new(GzDecoder::new(
        SOURCE.get().unwrap().as_slice(),
    )))
}

fn make_list(makefile: &str, variable: &str) -> Result<Vec<String>> {
    // The pinned release uses literal continued lists, not make expansion.
    let prefix = format!("{variable} =");
    let logical = makefile.replace("\\\n", " ");
    let list = logical
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .with_context(|| format!("missing upstream {variable}"))?;
    Ok(list.split_ascii_whitespace().map(str::to_owned).collect())
}

/// Read the names from the authenticated upstream Makefile.
/// # Returns
/// The ordered, duplicate-free BIN list.
/// # Errors
/// Rejects a corrupt archive or an unexpected inventory.
pub(crate) fn inventory() -> Result<Vec<String>> {
    let mut makefile = String::new();
    for entry in archive()?.entries()? {
        let mut file = entry?;
        if file.path()?.as_ref() == Path::new("sbase-0.1/Makefile") {
            file.read_to_string(&mut makefile)?;
            break;
        }
    }
    let names = make_list(&makefile, "BIN")?;
    ensure!(
        names.len() == 97 && names.iter().collect::<BTreeSet<_>>().len() == 97,
        "unexpected sbase 0.1 inventory"
    );
    Ok(names)
}

fn getconf(definitions: &str) -> String {
    let names = definitions
        .lines()
        .filter_map(|line| line.strip_prefix("#define ")?.split_whitespace().next())
        .collect::<BTreeSet<_>>();
    let mut out = String::new();
    for (table, prefix) in [
        ("sysconf", "_SC_"),
        ("pathconf", "_PC_"),
        ("confstr", "_CS_"),
        ("limits", ""),
    ] {
        out.push_str(&format!("static const struct var {table}_l[] = {{\n"));
        for &name in &names {
            let Some(key) = name.strip_prefix(prefix) else {
                continue;
            };
            if prefix.is_empty()
                && !(name.starts_with("_POSIX_")
                    || matches!(
                        name,
                        "CHAR_BIT"
                            | "CHAR_MAX"
                            | "CHAR_MIN"
                            | "INT_MAX"
                            | "INT_MIN"
                            | "LONG_MAX"
                            | "LONG_MIN"
                            | "SHRT_MAX"
                            | "SHRT_MIN"
                            | "NAME_MAX"
                            | "PATH_MAX"
                            | "SSIZE_MAX"
                    ))
            {
                continue;
            }
            if key
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            {
                out.push_str(&format!("  {{\"{key}\", {name}}},\n"));
            }
        }
        out.push_str("};\n");
    }
    out
}

pub(super) struct Build {
    _lock: fs::File,
    profile: Profile,
    sysroot: &'static picolibc::Sysroot,
    support: PathBuf,
    source: PathBuf,
    cache: PathBuf,
    libraries: Vec<PathBuf>,
    flags: Vec<String>,
}

fn unpack(directory: &Path, key: &mut Sha256) -> Result<PathBuf> {
    let source = directory.join("sbase-0.1");
    if source.exists() {
        fs::remove_dir_all(&source)?;
    }
    archive()?.unpack(directory)?;
    let license = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../user/initramfs/usr/share/licenses/SBASE-LICENSE");
    ensure!(
        fs::read(source.join("LICENSE"))? == fs::read(&license)?,
        "sbase license differs from the verified release"
    );
    ensure!(
        license.with_file_name("SBASE-NOTICES").is_file(),
        "missing sbase source notices"
    );
    key.update(SHA256);
    for patch in PATCHES {
        let path = vendor(patch);
        key.update(fs::read(&path)?);
        run_checked(
            Command::new("patch")
                .args(["--quiet", "--batch", "--forward", "--fuzz=0", "-p1", "-d"])
                .arg(&source)
                .arg("-i")
                .arg(path),
            patch,
        )?;
    }
    Ok(source)
}

impl Build {
    pub(super) fn prepare(profile: Profile) -> Result<Self> {
        let root = Aarch64Artifacts::new(profile).root().join("user");
        let directory = root.join("sbase");
        fs::create_dir_all(&directory)?;
        let lock = fs::File::create(directory.join("lock"))?;
        lock.lock()?;
        let sysroot = picolibc::prepare()?;
        let support = build_user_support(&root, profile)?;
        let mut key = Sha256::new();
        key.update(include_bytes!("sbase.rs"));
        key.update(include_bytes!("workflow.rs"));
        let source = unpack(&directory, &mut key)?;
        for tool in ["clang", "llvm-ar", "ld.lld"] {
            key.update(command_stdout(Command::new(tool).arg("--version"), tool)?);
        }
        for path in [
            Path::new("user/c/linker.ld"),
            Path::new(AARCH64_USER_CRT0),
            Path::new("user/c/include"),
            Path::new("user/c/aarch64/include"),
            &root.join("support/include"),
            &support,
            &sysroot.headers,
            &sysroot.libc,
            &sysroot.builtins,
        ] {
            picolibc::fingerprint(path, &mut key)?;
        }
        let makefile = fs::read_to_string(source.join("Makefile"))?;
        let flags = make_list(&makefile, "CPPFLAGS")?;
        let cache = directory.join(format!("{:x}", key.finalize()));
        fs::create_dir_all(&cache)?;
        let mut build = Self {
            _lock: lock,
            profile,
            sysroot,
            support,
            source,
            cache,
            libraries: Vec::new(),
            flags,
        };
        let definitions = command_stdout(
            build.compiler().args([
                "-dM",
                "-E",
                "-include",
                "limits.h",
                "-include",
                "unistd.h",
                "-x",
                "c",
                "/dev/null",
            ]),
            "target getconf definitions",
        )?;
        fs::write(build.source.join("getconf.h"), getconf(&definitions))?;
        let crt = build.cache.join("crt0.o");
        if !intact(&crt)? {
            run_checked(
                Command::new("clang")
                    .args(aarch64_user_compile_args(profile))
                    .arg("-isystem")
                    .arg(&sysroot.headers)
                    .args(["-c", AARCH64_USER_CRT0, "-o"])
                    .arg(&crt),
                "sbase startup",
            )?;
            record(&crt)?;
        }
        for (variable, name) in [("LIBUTILOBJ", "libutil.a"), ("LIBUTFOBJ", "libutf.a")] {
            let library = build.cache.join(name);
            if !intact(&library)? {
                let mut ar = Command::new("llvm-ar");
                let tmp = library.with_extension("tmp");
                if tmp.exists() {
                    fs::remove_file(&tmp)?;
                }
                ar.arg("rcsD").arg(&tmp);
                for object in make_list(&makefile, variable)? {
                    let obj = build.cache.join(&object);
                    fs::create_dir_all(obj.parent().unwrap())?;
                    let input = build.source.join(object).with_extension("c");
                    build.compile(&input, &obj)?;
                    ar.arg(obj);
                }
                run_checked(&mut ar, name)?;
                fs::rename(tmp, &library)?;
                record(&library)?;
            }
            build.libraries.push(library);
        }
        Ok(build)
    }

    fn compiler(&self) -> Command {
        let mut cc = Command::new("clang");
        cc.args(aarch64_user_compile_args(self.profile))
            .arg("-I")
            .arg(self.support.parent().unwrap().join("include"))
            .arg("-isystem")
            .arg(&self.sysroot.headers)
            .args(&self.flags)
            .args(["-include", "stddef.h"]);
        cc
    }

    fn compile(&self, input: &Path, obj: &Path) -> Result<()> {
        command_stdout(
            self.compiler().arg("-c").arg(input).arg("-o").arg(obj),
            &format!("compile {}", input.display()),
        )?;
        Ok(())
    }

    fn probe(&self, name: &str, compiled: &mut bool) -> Result<PathBuf> {
        let elf = self.cache.join(format!("{name}.elf"));
        if !intact(&elf)? {
            let obj = elf.with_extension("o");
            self.compile(&self.source.join(format!("{name}.c")), &obj)?;
            *compiled = true;
            let mut linker = Command::new("ld.lld");
            let args = user_linker(
                &mut linker,
                &elf,
                &self.cache.join("crt0.o"),
                &obj,
                &self.libraries,
                &self.support,
                self.sysroot,
            );
            command_stdout(args.arg("--strip-all"), &format!("link {name}"))?;
            record(&elf)?;
        }
        *compiled = true;
        Ok(elf)
    }

    pub(super) fn install(&self, name: &str) -> Result<PathBuf> {
        let input = self.probe(name, &mut false)?;
        let output = Aarch64Artifacts::new(self.profile).user_elf(name);
        fs::copy(input, &output)?;
        Ok(output)
    }
}

fn record(path: &Path) -> Result<()> {
    fs::write(
        path.with_extension("sha256"),
        Sha256::digest(fs::read(path)?),
    )?;
    Ok(())
}

fn intact(path: &Path) -> Result<bool> {
    let stamp = path.with_extension("sha256");
    Ok(path.is_file()
        && stamp.is_file()
        && fs::read(stamp)?[..] == Sha256::digest(fs::read(path)?)[..])
}

/// First missing capability for a command outside the initial selection.
/// # Arguments
/// * `name` - Upstream command name.
/// # Returns
/// Empty for required commands.
pub(crate) fn deferral(name: &str) -> &'static str {
    match name {
        "time" => "process CPU accounting",
        "chmod" | "chown" | "chgrp" | "xinstall" | "uudecode" => {
            "permission and ownership semantics"
        }
        "ln" | "link" | "readlink" | "touch" | "tar" => "extended filesystem operations",
        "kill" | "nohup" | "setsid" | "tee" | "yes" => "signals and process control",
        "nice" | "renice" => "scheduling priorities",
        "mkfifo" | "mknod" => "IPC and special files",
        "cols" => "terminal control",
        "sponge" => "temporary storage",
        "ed" => "interactive editing",
        "chroot" | "flock" => "filesystem isolation and locking",
        "logger" | "cron" => "logging and scheduled execution",
        "tftp" => "networking",
        _ => "",
    }
}

#[derive(serde::Serialize)]
struct Row {
    name: String,
    selection: &'static str,
    reason: &'static str,
    compile: &'static str,
    link: &'static str,
    diagnostic: String,
    sha256: Option<String>,
    patches: Vec<&'static str>,
    case: Option<String>,
    runtime: &'static str,
}

const REPORT: &str = "target/sbase-check.json";

fn report(rows: &[Row]) -> Result<()> {
    let path = Path::new(REPORT);
    fs::write(path, serde_json::to_vec_pretty(rows)?)?;
    println!("sbase compatibility: {}", path.display());
    Ok(())
}

pub(super) fn check() -> Result<()> {
    if Path::new(REPORT).exists() {
        fs::remove_file(REPORT)?;
    }
    let programs = product::load()?;
    let build = Build::prepare(Profile::Release)?;
    let mut rows = Vec::new();
    for name in inventory()? {
        let selected = programs
            .iter()
            .find(|program| program.name() == name && program.is_sbase());
        let case = selected.and_then(|p| p.contract_case()).map(str::to_owned);
        let reason = if selected.is_some() {
            ""
        } else {
            deferral(&name)
        };
        ensure!(
            selected.is_some() || !reason.is_empty(),
            "missing required command {name}"
        );
        let mut compiled = false;
        let result = build.probe(&name, &mut compiled);
        let sha256 = result.as_ref().ok().map(|elf| digest(elf)).transpose()?;
        let patches = match name.as_str() {
            "sleep" => vec!["sbase-sleep.patch"],
            "env" | "which" | "find" | "xargs" => vec!["sbase-exec.patch"],
            // These utilities also link the patched libutil copy helpers.
            "cp" | "mv" | "cat" | "tail" | "sponge" | "xinstall" => vec!["sbase-copy.patch"],
            _ => Vec::new(),
        };
        let row = Row {
            name,
            selection: if selected.is_some() {
                "production"
            } else {
                "deferred"
            },
            reason,
            compile: if compiled { "passed" } else { "failed" },
            link: if !compiled {
                "not attempted"
            } else if result.is_ok() {
                "passed"
            } else {
                "failed"
            },
            diagnostic: result.err().map(|e| format!("{e:#}")).unwrap_or_default(),
            sha256,
            patches,
            case,
            runtime: if selected.is_some() {
                "pending"
            } else {
                "unsupported"
            },
        };
        println!(
            "{}: {} compile={} link={} {}",
            row.name,
            row.selection,
            row.compile,
            row.link,
            row.diagnostic.lines().next().unwrap_or(reason)
        );
        rows.push(row);
    }
    drop(build);
    report(&rows)?;
    ensure!(
        rows.iter()
            .all(|row| row.case.is_none() || row.sha256.is_some()),
        "selected sbase commands failed"
    );
    let users = super::build_production_user_artifacts(Profile::Release, true)?;
    crate::test::verify_product_contract_coverage(&users)?;
    let run = crate::test::storage_contract(Profile::Release, &users, |subject, reason| {
        if let Some(row) = rows
            .iter_mut()
            .find(|row| row.case.as_deref() == Some(subject))
        {
            row.runtime = "failed";
            row.diagnostic = reason.to_owned();
        }
    });
    if run.is_err() {
        report(&rows)?;
    }
    let manifest = run?;
    for row in rows.iter_mut().filter(|row| row.case.is_some()) {
        let tested = crate::initramfs::entry_sha256(&manifest, &format!("bin/{}", row.name))?;
        ensure!(
            tested == row.sha256,
            "tested ELF differs from probe for {}",
            row.name
        );
        row.runtime = "passed";
    }
    report(&rows)
}

fn digest(path: &Path) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(fs::read(path)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authenticated_sources_are_patched_fresh_and_changed_outputs_miss_cache() -> Result<()> {
        assert!(verified(b"invalid archive").is_err());
        let root = std::env::temp_dir().join(format!("genrt-sbase-{}", std::process::id()));
        fs::create_dir(&root)?;
        let mut key = Sha256::new();
        let src = unpack(&root, &mut key)?;
        let sleep = src.join("sleep.c");
        assert!(fs::read_to_string(&sleep)?.contains("nanosleep("));
        record(&sleep)?;
        assert!(intact(&sleep)?);
        fs::write(&sleep, "stale")?;
        assert!(!intact(&sleep)?);
        let mut second = Sha256::new();
        unpack(&root, &mut second)?;
        assert_eq!(key.finalize(), second.finalize());
        assert!(fs::read_to_string(&sleep)?.contains("nanosleep("));
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn getconf_uses_target_selectors_and_aliases() {
        let header = getconf(
            "#define _SC_PAGESIZE 10\n#define _SC_PAGE_SIZE _SC_PAGESIZE\n#define _PC_NAME_MAX 9\n#define _CS_PATH 1\n#define SSIZE_MAX 42\n",
        );
        for key in ["PAGESIZE", "PAGE_SIZE", "NAME_MAX", "PATH", "SSIZE_MAX"] {
            assert!(header.contains(&format!("\"{key}\"")));
        }
        assert!(!header.contains("ARG_MAX"));
    }
}
