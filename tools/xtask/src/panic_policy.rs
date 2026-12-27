//! Select a fatal policy for each kernel build, including test and dist images.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::{fs, num::NonZeroU32, process::Command};

const CONFIG: &str = "arch/aarch64/platform/panic.toml";

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Policies {
    raspberrypi_3b_plus: Policy,
    qemu_virt: Policy,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Policy {
    Halt {},
    Reboot { timeout_ms: NonZeroU32 },
}

impl Policy {
    fn timeout_ms(&self) -> u32 {
        match self {
            Self::Halt {} => 0,
            Self::Reboot { timeout_ms } => timeout_ms.get(),
        }
    }
}

/// Supply a tracked compile-time input, overriding any inherited setting.
/// The architecture checks the selected timeout against its hardware limit.
/// # Arguments
/// * `cargo` - Kernel build command, not yet started.
/// * `pi` - Select Raspberry Pi rather than QEMU virt.
/// # Returns
/// Nothing after configuring the command. Reads the host file and allocates.
/// # Errors
/// Missing configuration, unknown fields/actions or invalid timeout.
pub(crate) fn configure(cargo: &mut Command, pi: bool) -> Result<()> {
    let text = fs::read_to_string(CONFIG).context(CONFIG)?;
    let policies: Policies = toml::from_str(&text).context(CONFIG)?;
    let policy = if pi {
        policies.raspberrypi_3b_plus
    } else {
        policies.qemu_virt
    };
    cargo.env("GENRT_PANIC_TIMEOUT_MS", policy.timeout_ms().to_string());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reboot_accepts_a_positive_timeout() {
        for invalid in [
            "action = 'reset'",
            "action = 'reboot'",
            "action = 'reboot'\ntimeout_ms = 0",
            "action = 'halt'\ntimeout_ms = 100",
        ] {
            assert!(toml::from_str::<Policy>(invalid).is_err(), "{invalid}");
        }
        let valid = "action = 'reboot'\ntimeout_ms = 250";
        assert_eq!(toml::from_str::<Policy>(valid).unwrap().timeout_ms(), 250);
        assert_eq!(
            toml::from_str::<Policy>("action = 'halt'")
                .unwrap()
                .timeout_ms(),
            0
        );
    }
}
