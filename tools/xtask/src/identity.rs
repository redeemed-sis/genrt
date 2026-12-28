//! Resolve the source identity once per xtask invocation, not on the target.
use semver::Version;
use std::{process::Command, sync::OnceLock};

/// Build-time strings shared by kernel builds and the guest ABI contract.
pub(crate) struct Identity {
    /// SemVer of the nearest release tag, or "unknown" without one.
    pub(crate) release: String,
    /// Source revision, independent of the build machine and clock.
    pub(crate) version: String,
    /// Display release with a revision suffix for development builds.
    pub(crate) display: String,
}

fn resolve(description: &str) -> Identity {
    // Split from the right: a prerelease or build identifier may contain '-'.
    let mut parts = description.rsplitn(3, '-');
    let revision = parts.next().unwrap_or_default();
    let distance = parts.next();
    let tag = parts.next().and_then(|s| s.strip_prefix('v'));
    let release = tag
        .and_then(|s| Version::parse(s).ok())
        .map_or_else(|| "unknown".to_owned(), |v| v.to_string());
    let hash = revision.strip_prefix('g').unwrap_or(revision);
    let version = if hash.is_empty() {
        "unknown".to_owned()
    } else {
        format!("git.{hash}")
    };
    let mut display = release.clone();
    if !hash.is_empty() && (distance != Some("0") || release == "unknown") {
        display.push(if release.contains('+') { '.' } else { '+' });
        display.push_str(&version);
    }
    Identity {
        release,
        version,
        display,
    }
}

/// Read only local Git metadata. Packaging test labels never change the OS.
/// # Returns
/// A cached identity. The first call runs Git and allocates on the build host;
/// missing metadata yields explicit unknown fields.
pub(crate) fn current() -> &'static Identity {
    static BUILD: OnceLock<Identity> = OnceLock::new();
    BUILD.get_or_init(|| {
        let output = Command::new("git")
            .args([
                "describe",
                "--tags",
                "--match",
                "v[0-9]*",
                "--long",
                "--always",
                "--abbrev=12",
                "HEAD",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success());
        let description = output
            .as_ref()
            .and_then(|o| std::str::from_utf8(&o.stdout).ok());
        resolve(description.unwrap_or_default().trim())
    })
}

impl Identity {
    /// Set Cargo-tracked inputs for the two AArch64 kernels.
    /// # Arguments
    /// * `cargo` - Pending kernel build command.
    /// # Returns
    /// Success after preparing the environment. Does not launch Cargo.
    /// # Errors
    /// Reject metadata that cannot fit the public ABI instead of truncating it.
    pub(crate) fn configure(&self, cargo: &mut Command) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.release.len() <= 64 && self.version.len() <= 64,
            "uname release and revision must each fit in 64 bytes: {} ({})",
            self.release,
            self.version
        );
        cargo
            .env("GENRT_RELEASE", &self.release)
            .env("GENRT_VERSION", &self.version)
            .env("GENRT_MACHINE", "aarch64")
            .env(
                "GENRT_PROC_VERSION",
                format!("genrt kernel {}\n", self.display),
            );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_keeps_release_and_revision_separate() {
        let exact = resolve("v0.6.0-rc.1+pi-0-g123456789abc");
        assert_eq!(exact.release, "0.6.0-rc.1+pi");
        assert_eq!(exact.display, exact.release);
        assert_eq!(exact.version, "git.123456789abc");
        let dev = resolve("v0.5.0-67-g2975a0da2c0c");
        assert_eq!(dev.release, "0.5.0");
        assert_eq!(dev.display, "0.5.0+git.2975a0da2c0c");
        assert_eq!(resolve("cafecafecafe").display, "unknown+git.cafecafecafe");
        assert_eq!(resolve("").display, "unknown");
        let tag = |len| resolve(&format!("v1.2.3+{}-0-g123456789abc", "x".repeat(len)));
        assert!(tag(58).configure(&mut Command::new("cargo")).is_ok());
        assert!(tag(59).configure(&mut Command::new("cargo")).is_err());
    }
}
