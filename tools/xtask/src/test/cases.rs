use std::{fs, path::Path};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::{artifacts::Profile, product_contract::Plan};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(super) enum InitImage {
    KernelContract,
    UserFault,
    UserspaceContract,
    VfsContract,
    StorageWrite,
    StorageVerify,
    SmpUserspaceContract,
    ShellContract,
    RebootContract,
    PoweroffContract,
    SmpRebootContract,
    WakeProfileContract,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Termination {
    /// Require the supervisor's terminal `DONE ... PASS` record.
    #[default]
    Protocol,
    /// Require QEMU to exit successfully after a PSCI system-off request.
    Poweroff,
    /// Require a fresh supervisor `READY` epoch after a PSCI reset request.
    Reboot,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Case {
    pub(super) name: String,
    pub(super) suite: String,
    pub(super) supervisor: String,
    #[serde(default = "default_profile")]
    pub(super) profile: Profile,
    #[serde(default = "default_log_level")]
    pub(super) log_level: String,
    #[serde(default)]
    pub(super) kernel_features: Vec<String>,
    #[serde(default = "default_cpu_count")]
    pub(super) cpu_count: usize,
    pub(super) init: InitImage,
    #[serde(default)]
    pub(super) termination: Termination,
    #[serde(default = "default_case_timeout")]
    pub(super) timeout_secs: u64,
    #[serde(default = "default_step_timeout")]
    pub(super) step_timeout_secs: u64,
    pub(super) steps: Vec<Step>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Step {
    SendLine {
        value: String,
    },
    Expect {
        producer: String,
        event: String,
        subject: String,
        detail: Option<String>,
    },
    ExpectCase {
        producer: String,
        subject: String,
    },
    Challenge {
        command: String,
        producer: String,
        subject: String,
    },
}

fn default_profile() -> Profile {
    Profile::Debug
}

fn default_log_level() -> String {
    "info".to_owned()
}

fn default_case_timeout() -> u64 {
    60
}

fn default_cpu_count() -> usize {
    1
}

fn default_step_timeout() -> u64 {
    15
}

pub(super) fn load_all(root: &Path) -> Result<Vec<Case>> {
    let mut paths = fs::read_dir(root)
        .with_context(|| format!("failed to read QEMU cases from {}", root.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("failed to enumerate {}", root.display()))?;
    paths.retain(|path| path.extension().is_some_and(|ext| ext == "toml"));
    paths.sort();

    let plan = Plan::load()?;
    let mut cases = Vec::new();
    for path in paths {
        let source = fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let mut case: Case = toml::from_str(&source)
            .with_context(|| format!("failed to parse {}", path.display()))?;
        validate_cpu_count(&case)?;
        validate_vfs_fixture(&case)?;
        validate_storage_fixture(&case)?;
        insert_program_steps(&mut case, &plan)?;
        if cases
            .iter()
            .any(|existing: &Case| existing.name == case.name)
        {
            bail!("duplicate QEMU case name {}", case.name);
        }
        cases.push(case);
    }
    if cases.is_empty() {
        bail!("no QEMU cases found in {}", root.display());
    }
    Ok(cases)
}

// Mirror the two supervisor loops. Interactive shell and machine power
// transitions keep their own trigger and lifecycle records.
fn insert_program_steps(case: &mut Case, plan: &Plan) -> Result<()> {
    let (role, position) = match case.init {
        InitImage::UserspaceContract => ("userspace", case.steps.len()),
        InitImage::StorageWrite => {
            let index = case
                .steps
                .iter()
                .position(|step| {
                    matches!(step, Step::ExpectCase { producer, subject }
                    if producer == &case.supervisor && subject == "temporary-creation")
                })
                .context("storage-contract requires temporary-creation before program checks")?;
            ("storage", index + 1)
        }
        _ => return Ok(()),
    };
    let checks = plan.for_contract(role).map(|invocation| Step::ExpectCase {
        producer: case.supervisor.clone(),
        subject: invocation.case().to_owned(),
    });
    case.steps.splice(position..position, checks);
    Ok(())
}

fn validate_cpu_count(case: &Case) -> Result<()> {
    if !(1..=crate::qemu::MAX_CPUS).contains(&case.cpu_count) {
        bail!(
            "QEMU case {} requests {} CPUs; supported range is 1..={}",
            case.name,
            case.cpu_count,
            crate::qemu::MAX_CPUS
        );
    }
    Ok(())
}

fn validate_vfs_fixture(case: &Case) -> Result<()> {
    let image = matches!(case.init, InitImage::VfsContract);
    let feature = case.kernel_features.iter().any(|f| f == "qemu-test-vfs");
    if image != feature {
        bail!(
            "QEMU case {} must pair vfs-contract init with qemu-test-vfs",
            case.name
        );
    }
    if image && case.cpu_count != 4 {
        bail!("QEMU case {} requires four CPUs for VFS workers", case.name);
    }
    Ok(())
}

fn validate_storage_fixture(case: &Case) -> Result<()> {
    if matches!(case.init, InitImage::StorageVerify) {
        bail!("storage-verify is an internal second-boot image, not a standalone case");
    }
    if matches!(case.init, InitImage::StorageWrite)
        && (case.cpu_count != 4
            || case.termination != Termination::Poweroff
            || case.name != "storage-contract")
    {
        bail!("storage-contract requires four CPUs, controlled disk ownership and poweroff");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_steps_follow_supervisor_order() {
        let plan = Plan::load().unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/qemu/cases");
        let cases = load_all(&root).unwrap();
        for (role, anchor, following) in [
            ("userspace", "rtbench-cli-validation", &[][..]),
            (
                "storage",
                "temporary-creation",
                &[
                    "sbase-files",
                    "sbase-processes",
                    "sbase-clocks",
                    "uname-cli",
                ][..],
            ),
        ] {
            let case = cases
                .iter()
                .find(|case| case.name == format!("{role}-contract"))
                .unwrap();
            let mut steps = case.steps.iter().skip_while(
                |step| !matches!(step, Step::ExpectCase { subject, .. } if subject == anchor),
            );
            assert!(steps.next().is_some());
            for expected in plan
                .for_contract(role)
                .map(|inv| inv.case())
                .chain(following.iter().copied())
            {
                assert!(
                    matches!(steps.next(), Some(Step::ExpectCase { producer, subject })
                    if producer == &case.supervisor && subject == expected),
                    "missing {expected}"
                );
            }
            if role == "userspace" {
                assert!(steps.next().is_none());
            }
        }
    }

    #[test]
    fn storage_fixture_requires_controlled_two_boot_lifecycle() {
        let mut case: Case = toml::from_str(include_str!(
            "../../../../tests/qemu/cases/storage-contract.toml"
        ))
        .unwrap();
        validate_storage_fixture(&case).unwrap();
        case.init = InitImage::StorageVerify;
        assert!(validate_storage_fixture(&case).is_err());
        case.init = InitImage::StorageWrite;
        case.cpu_count = 1;
        assert!(validate_storage_fixture(&case).is_err());
        case.cpu_count = 4;
        case.termination = Termination::Protocol;
        assert!(validate_storage_fixture(&case).is_err());
    }

    #[test]
    fn vfs_fixture_requires_matching_feature_image_and_topology() {
        let source = include_str!("../../../../tests/qemu/cases/vfs-contract.toml");
        let mut case: Case = toml::from_str(source).unwrap();
        assert!(validate_vfs_fixture(&case).is_ok());
        case.kernel_features.clear();
        assert!(
            validate_vfs_fixture(&case)
                .unwrap_err()
                .to_string()
                .contains("pair")
        );
        case.kernel_features.push("qemu-test-vfs".to_owned());
        case.init = InitImage::UserspaceContract;
        assert!(validate_vfs_fixture(&case).is_err());
        case.init = InitImage::VfsContract;
        case.cpu_count = 1;
        assert!(
            validate_vfs_fixture(&case)
                .unwrap_err()
                .to_string()
                .contains("four CPUs")
        );
    }

    #[test]
    fn rejects_unknown_case_fields() {
        let source = r#"
            name = "case"
            suite = "suite"
            supervisor = "supervisor"
            init = "kernel-contract"
            timeout_sec = 10
            steps = []
        "#;
        assert!(toml::from_str::<Case>(source).is_err());
    }

    #[test]
    fn defaults_to_one_cpu_and_rejects_excessive_topology() {
        let source = r#"
            name = "case"
            suite = "suite"
            supervisor = "supervisor"
            init = "kernel-contract"
            steps = []
        "#;
        let mut case = toml::from_str::<Case>(source).expect("valid case");
        assert_eq!(case.cpu_count, 1);
        assert_eq!(case.termination, Termination::Protocol);
        assert!(validate_cpu_count(&case).is_ok());

        case.cpu_count = crate::qemu::MAX_CPUS + 1;
        assert!(validate_cpu_count(&case).is_err());
    }
}
