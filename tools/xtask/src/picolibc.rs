//! Offline AArch64 userspace sysroot shared by production and guest programs.
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

const ARCHIVE: &str = "user/c/third_party/picolibc-1.8.12.tar.gz";
const SHA256: &str = "910a28f42f67b5b136c6b8793d89876b21aa80ae8406df77644422da6e772e8a";
const PATCH: &str = "user/c/third_party/picolibc.patch";

/// Header directory and static libraries for one verified cross build.
pub(crate) struct Sysroot {
    pub(crate) headers: PathBuf,
    pub(crate) libc: PathBuf,
    pub(crate) builtins: PathBuf,
}

fn output(cmd: &mut Command) -> Result<String> {
    let result = cmd.output().with_context(|| format!("running {cmd:?}"))?;
    ensure!(
        result.status.success(),
        "{cmd:?} failed:\n{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

// Include header names as well as contents: a missing header could silently
// fall back to another search path.
/// Add a sorted tree of file names and contents to a build fingerprint.
/// # Arguments
/// * `path` - File or directory containing build inputs.
/// * `hash` - Digest to extend in traversal order.
/// # Errors
/// Returns an error when an input cannot be enumerated or read.
pub(crate) fn fingerprint(path: &Path, hash: &mut Sha256) -> Result<()> {
    if path.is_dir() {
        let mut files = fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
        files.sort_by_key(|entry| entry.file_name());
        for entry in files {
            hash.update(entry.file_name().as_encoded_bytes());
            fingerprint(&entry.path(), hash)?;
        }
    } else {
        hash.update(Sha256::digest(fs::read(path)?));
    }
    Ok(())
}

impl Sysroot {
    fn digest(&self) -> Result<String> {
        let mut hash = Sha256::new();
        fingerprint(&self.headers, &mut hash)?;
        fingerprint(&self.libc, &mut hash)?;
        Ok(format!("{:x}", hash.finalize()))
    }
}

/// Prepare Clang's freestanding C environment once per invocation.
///
/// # Returns
/// Paths to the shared, content-keyed build and target compiler runtime.
/// # Errors
/// Returns an error for bad source integrity, missing tools or build failures.
pub(crate) fn prepare() -> Result<&'static Sysroot> {
    static ROOT: OnceLock<Sysroot> = OnceLock::new();
    if let Some(root) = ROOT.get() {
        return Ok(root);
    }

    let archive = fs::read(ARCHIVE)?;
    ensure!(
        format!("{:x}", Sha256::digest(&archive)) == SHA256,
        "invalid {ARCHIVE} SHA-256"
    );
    let builtins = PathBuf::from(output(
        Command::new("aarch64-linux-gnu-gcc").arg("-print-libgcc-file-name"),
    )?);
    ensure!(builtins.is_file(), "missing AArch64 libgcc.a");
    let mut key = Sha256::new();
    key.update(include_bytes!("picolibc.rs"));
    key.update(fs::read(PATCH)?);
    for tool in ["clang", "cmake", "ninja", "llvm-objcopy"] {
        key.update(output(Command::new(tool).arg("--version"))?);
    }
    key.update(std::env::current_dir()?.as_os_str().as_encoded_bytes());
    let directory = PathBuf::from("target/picolibc").join(format!("{:x}", key.finalize()));
    fs::create_dir_all(&directory)?;
    let lock = fs::File::create(directory.join("lock"))?;
    lock.lock()?;
    let source = directory.join("picolibc-1.8.12");
    let build = directory.join("build");
    let libc = build.join("libc.a");
    let headers = build.join("picolibc/include");
    let ready = directory.join("ready");
    let sysroot = Sysroot {
        headers,
        libc,
        builtins,
    };
    if ready.is_file() {
        ensure!(
            fs::read_to_string(&ready)? == sysroot.digest()?,
            "inconsistent Picolibc cache; clean {} and retry",
            directory.display()
        );
    } else {
        println!("building Picolibc 1.8.12 for AArch64");
        tar::Archive::new(GzDecoder::new(archive.as_slice())).unpack(&directory)?;
        output(
            Command::new("patch")
                .args(["--batch", "--fuzz=0", "-p1", "-d"])
                .arg(&source)
                .stdin(fs::File::open(PATCH)?),
        )?;
        let root = directory.canonicalize()?;
        let flags = [
            &format!("-ffile-prefix-map={}=picolibc", root.display()),
            "-march=armv8-a+simd",
            "-fno-stack-protector",
            "-fno-pic",
            "-fno-unwind-tables",
            "-fno-asynchronous-unwind-tables",
            "-ffunction-sections",
            "-fdata-sections",
        ]
        .join(" ");
        output(
            Command::new("cmake")
                .env_remove("CMAKE_TOOLCHAIN_FILE")
                .env_remove("CMAKE_PREFIX_PATH")
                .args(["-G", "Ninja", "-S"])
                .arg(&source)
                .arg("-B")
                .arg(&build)
                .args([
                    "-DCMAKE_BUILD_TYPE=MinSizeRel",
                    "-DCMAKE_C_COMPILER=clang",
                    "-DCMAKE_ASM_COMPILER=clang",
                    "-DCMAKE_C_COMPILER_TARGET=aarch64-none-elf",
                    "-DCMAKE_ASM_COMPILER_TARGET=aarch64-none-elf",
                    "-DCMAKE_SYSTEM_NAME=Generic",
                    "-DCMAKE_SYSTEM_PROCESSOR=aarch64",
                    "-DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY",
                    "-DCMAKE_ASM_FLAGS=-march=armv8-a+simd",
                    "-DENABLE_MALLOC=OFF",
                    "-DPOSIX_CONSOLE=ON",
                    "-DTESTS=OFF",
                    "-D__THREAD_LOCAL_STORAGE=OFF",
                    "-D__SINGLE_THREAD=ON",
                    "-D__GLOBAL_ERRNO=ON",
                    "-D__IO_LONG_LONG=ON",
                    "-D__IO_FLOAT=ON",
                ])
                .arg(format!("-DCMAKE_C_FLAGS={flags}")),
        )?;
        output(
            Command::new("cmake")
                .arg("--build")
                .arg(&build)
                .args(["--target", "c"]),
        )?;
        // mktemp.c also exports mkstemps. Pulling that object must not
        // conflict with the port's exclusive-create-only mkstemp.
        output(
            Command::new("llvm-objcopy")
                .arg("--weaken-symbol=mkstemp")
                .arg(&sysroot.libc),
        )?;
        fs::write(ready, sysroot.digest()?)?;
    }
    Ok(ROOT.get_or_init(|| sysroot))
}
