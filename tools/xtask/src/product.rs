use std::{
    collections::HashSet,
    fs,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

const PRODUCT_MANIFEST: &str = "user/c/programs.toml";
const PRODUCT_SCHEMA: u32 = 2;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Provider {
    Native,
    Sbase,
}

/// Machine outcome for a power-control program that does not return.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum TerminalOutcome {
    /// The same QEMU process resets and begins a fresh guest boot epoch.
    Reboot,
    /// QEMU exits successfully after the guest requests system power off.
    Poweroff,
}

/// One required smoke check, executed by the program's contract supervisor.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProgramTest {
    /// Arguments after the program name.
    #[serde(default)]
    pub(crate) args: Vec<String>,
    /// File contents for redirected stdin, or inherited stdin if absent.
    pub(crate) stdin: Option<String>,
    /// Exact captured stdout, or inherited stdout if absent.
    pub(crate) stdout: Option<String>,
    /// Normal child exit status, exclusive with a terminal outcome.
    pub(crate) expected_exit: Option<u8>,
    /// Required QEMU lifecycle transition for a power-control scenario.
    pub(crate) terminal: Option<TerminalOutcome>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
/// One executable declared by the userspace product manifest.
pub(crate) struct Program {
    name: String,
    provider: Provider,
    source: String,
    install: String,
    contract: String,
    contract_install: Option<String>,
    contract_case: Option<String>,
    /// Validated invocation data shared by the test and release gates.
    pub(crate) test: ProgramTest,
    #[serde(skip)]
    source_path: PathBuf,
}

impl Program {
    /// Return the stable build name without an extension.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Select the build path after validating the provider's source policy.
    ///
    /// # Returns
    ///
    /// True for a utility in the verified sbase inventory, false for native C.
    pub(crate) fn is_sbase(&self) -> bool {
        self.provider == Provider::Sbase
    }

    /// Return the validated C source for the selected provider.
    ///
    /// # Returns
    ///
    /// Native sources are canonical regular files below `user/c`. Sbase
    /// sources are single filenames relative to the verified source tree.
    pub(crate) fn source(&self) -> &Path {
        &self.source_path
    }

    /// Return the canonical release initramfs install path.
    pub(crate) fn install(&self) -> &str {
        &self.install
    }

    /// Return the supervisor role responsible for this program.
    ///
    /// # Returns
    ///
    /// The validated dynamic contract role from the registry.
    pub(crate) fn contract(&self) -> &str {
        &self.contract
    }

    /// Return the path used when staging the program in its contract image.
    pub(crate) fn contract_install(&self) -> &str {
        self.contract_install.as_deref().unwrap_or(&self.install)
    }

    /// Return the protocol case proving dynamic coverage.
    ///
    /// # Returns
    ///
    /// The native scenario ID or generated sbase ID. Only unvalidated entries
    /// can lack a case.
    pub(crate) fn contract_case(&self) -> Option<&str> {
        self.contract_case.as_deref()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProductManifest {
    schema: u32,
    program: Vec<Program>,
}

/// Read the product registry and validate it against the pinned source inventory.
/// This performs filesystem I/O and allocates the ordered declarations.
///
/// # Returns
///
/// Returns the ordered program declarations used for build, staging, and
/// release coverage.
///
/// # Errors
///
/// Returns an error for I/O or TOML failures, unsupported schema/providers,
/// invalid sources, duplicate identities, missing roles or invalid tests.
pub(crate) fn load() -> Result<Vec<Program>> {
    let manifest_path = repository_root().join(PRODUCT_MANIFEST);
    let source = fs::read_to_string(&manifest_path)
        .with_context(|| format!("failed to read {}", manifest_path.display()))?;
    let mut manifest: ProductManifest =
        toml::from_str(&source).with_context(|| format!("failed to parse {PRODUCT_MANIFEST}"))?;
    if manifest.schema != PRODUCT_SCHEMA {
        bail!("unsupported product manifest schema {}", manifest.schema);
    }
    validate_programs(&mut manifest.program, &crate::sbase::inventory()?)?;
    Ok(manifest.program)
}

fn validate_programs(programs: &mut [Program], inventory: &[String]) -> Result<()> {
    let upstream: HashSet<_> = inventory.iter().map(String::as_str).collect();
    let mut names = HashSet::new();
    let mut installs = HashSet::new();
    let mut contract_installs = HashSet::new();
    let mut dynamic_contract_cases = HashSet::new();
    let mut sbase_count = 0;
    for program in programs {
        if !valid_identifier(program.name()) || !names.insert(program.name.clone()) {
            bail!(
                "invalid or duplicate product program name {:?}",
                program.name
            );
        }
        validate_archive_path(program.install())?;
        validate_archive_path(program.contract_install())?;
        if !installs.insert(program.install.clone()) {
            bail!("duplicate product install path {:?}", program.install);
        }
        if !contract_installs.insert(program.contract_install().to_owned()) {
            bail!(
                "duplicate contract install path {:?}",
                program.contract_install()
            );
        }
        if program.is_sbase() != upstream.contains(program.name()) {
            bail!(
                "provider does not match sbase inventory for {}",
                program.name
            );
        }
        if program.is_sbase() {
            if program.source != format!("{}.c", program.name) {
                bail!(
                    "invalid sbase source {:?} for {}",
                    program.source,
                    program.name
                );
            }
            let case = format!("sbase-{}", program.name);
            if program.contract != "storage"
                || program.install != format!("bin/{}", program.name)
                || program.contract_install.is_some()
                || program.contract_case().is_some_and(|id| id != case)
            {
                bail!("invalid sbase install or contract for {}", program.name);
            }
            program.source_path = PathBuf::from(&program.source);
            program.contract_case = Some(case);
            sbase_count += 1;
        } else {
            let expected_role = match program.name() {
                "shell" | "poweroff" | "reboot" => program.name(),
                _ => "userspace",
            };
            if program.contract() != expected_role
                || (program.name() == "init") != (program.install() == "init")
                || program
                    .install()
                    .strip_prefix("bin/")
                    .is_some_and(|name| upstream.contains(name))
            {
                bail!("invalid native install or contract for {}", program.name);
            }
            program.source_path = validate_product_source(&program.source)?;
        }
        let case = program.contract_case().unwrap_or_default();
        if !valid_identifier(case) || !dynamic_contract_cases.insert(case.to_owned()) {
            bail!(
                "invalid or duplicate contract case {:?} for {}",
                case,
                program.name
            );
        }
        validate_test(program)?;
    }
    for required in ["init", "shell", "reboot", "poweroff"] {
        if !names.contains(required) {
            bail!("product manifest requires {required}");
        }
    }
    // Keep the production floor without blocking promotion from deferred BIN.
    for name in inventory {
        if !names.contains(name) && crate::sbase::deferral(name).is_empty() {
            bail!("required sbase command {name} has no invocation");
        }
    }
    if sbase_count < 69 || names.len() - sbase_count < 10 {
        bail!(
            "incomplete product selection: {sbase_count} sbase, {} native",
            names.len() - sbase_count
        );
    }
    Ok(())
}

fn validate_test(program: &Program) -> Result<()> {
    let test = &program.test;
    // A failed setup or exec must never satisfy the expected child status.
    // The API and shell supervisors use 125/126; storage uses 250/251.
    match (program.contract(), test.expected_exit, test.terminal) {
        ("shell" | "userspace", Some(125 | 126), _) | ("storage", Some(250 | 251), _) => {
            bail!("reserved supervisor failure status for {}", program.name)
        }
        ("reboot", None, Some(TerminalOutcome::Reboot))
        | ("poweroff", None, Some(TerminalOutcome::Poweroff))
        | ("shell" | "userspace" | "storage", Some(_), None) => {}
        _ => bail!("invalid test outcome for {}", program.name),
    }
    // Reserve argv[0] for the registered name. Embedded NULs would silently
    // truncate C strings, including the supervisor's expected output.
    if test.args.len() >= 16
        || test
            .args
            .iter()
            .any(|arg| arg.len() > 256 || arg.contains('\0'))
    {
        bail!("invalid test arguments for {}", program.name);
    }
    for data in test.stdin.iter().chain(&test.stdout) {
        if program.contract() != "storage" || data.len() > 4096 || data.contains('\0') {
            bail!("invalid test stream for {}", program.name);
        }
    }
    Ok(())
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .to_path_buf()
}

fn validate_product_source(source: &str) -> Result<PathBuf> {
    let root = repository_root().canonicalize()?;
    let allowed_root = root.join("user/c").canonicalize()?;
    validate_product_source_below(source, &root, &allowed_root)
}

fn validate_product_source_below(
    source: &str,
    root: &Path,
    allowed_root: &Path,
) -> Result<PathBuf> {
    let relative = Path::new(source);
    if !source.starts_with("user/c/")
        || relative.extension().is_none_or(|ext| ext != "c")
        || relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        bail!("product source must be a canonical repository-relative path: {source:?}");
    }

    let resolved = root
        .join(relative)
        .canonicalize()
        .with_context(|| format!("failed to resolve product source {source:?}"))?;
    if !resolved.starts_with(allowed_root) || !resolved.is_file() {
        bail!("product source must be a regular file below user/c: {source:?}");
    }
    Ok(resolved)
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn validate_archive_path(path: &str) -> Result<()> {
    if path.is_empty() || path.contains('\0') || path.starts_with('/') || path.ends_with('/') {
        bail!("non-canonical product install path {path:?}");
    }
    if path
        .split('/')
        .any(|component| component.is_empty() || matches!(component, "." | ".."))
    {
        bail!("non-canonical product install path {path:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use core::sync::atomic::{AtomicUsize, Ordering};

    #[cfg(unix)]
    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn repository_product_manifest_is_valid() {
        let programs = load().unwrap();
        assert_eq!(programs.iter().filter(|p| p.install() == "init").count(), 1);
        for program in programs.iter().filter(|p| p.is_sbase()) {
            assert_eq!(
                program.source(),
                Path::new(&format!("{}.c", program.name()))
            );
            assert_eq!(program.contract(), "storage");
            assert_eq!(program.contract_install(), program.install());
        }
    }

    #[test]
    fn rejects_duplicate_identities() {
        let inventory = crate::sbase::inventory().unwrap();
        let programs = load().unwrap();
        let mut duplicate = programs.clone();
        duplicate[1].name = duplicate[0].name.clone();
        assert!(validate_programs(&mut duplicate, &inventory).is_err());
        let mut duplicate = programs.clone();
        duplicate[1].install = duplicate[0].install.clone();
        assert!(validate_programs(&mut duplicate, &inventory).is_err());
        let mut duplicate = programs;
        duplicate[1].contract_case = duplicate[0].contract_case.clone();
        assert!(validate_programs(&mut duplicate, &inventory).is_err());
    }

    #[test]
    fn rejects_unknown_provider_missing_test_and_unknown_fields() {
        let source = r#"
            schema = 2
            [[program]]
            name = "utility"
            provider = "sbase"
            source = "utility.c"
            install = "bin/utility"
            contract = "storage"
        "#;
        assert!(toml::from_str::<ProductManifest>(source).is_err());
        let complete = format!("{source}\n[program.test]\nexpected_exit = 0\n");
        assert!(toml::from_str::<ProductManifest>(&complete).is_ok());
        for invalid in [
            complete.replace("sbase", "unknown"),
            complete.replace("schema = 2", "schema = 2\nunexpected = true"),
            complete.replace("expected_exit", "expected_status"),
            complete.replace("expected_exit = 0", "expected_exit = 256"),
        ] {
            assert!(toml::from_str::<ProductManifest>(&invalid).is_err());
        }
    }

    #[test]
    fn rejects_unknown_utilities_wrong_sources_and_native_substitutes() {
        let mut inventory = crate::sbase::inventory().unwrap();
        let programs = load().unwrap();
        let index = programs.iter().position(Program::is_sbase).unwrap();
        for source in ["../other.c", "other.c", "user/c/init.c"] {
            let mut invalid = programs.clone();
            invalid[index].source = source.to_owned();
            assert!(validate_programs(&mut invalid, &inventory).is_err());
        }
        let mut invalid = programs.clone();
        invalid[index].provider = Provider::Native;
        invalid[index].contract = "userspace".to_owned();
        invalid[index].source = "user/c/init.c".to_owned();
        assert!(validate_programs(&mut invalid, &inventory).is_err());
        inventory.retain(|name| name != programs[index].name());
        assert!(validate_programs(&mut programs.clone(), &inventory).is_err());
    }

    #[test]
    fn rejects_missing_or_ambiguous_results_and_invalid_streams() {
        let programs = load().unwrap();
        let program = programs.iter().find(|p| p.is_sbase()).unwrap();
        let mut invalid = program.clone();
        invalid.test.expected_exit = None;
        assert!(validate_test(&invalid).is_err());
        invalid.test.expected_exit = Some(251);
        assert!(validate_test(&invalid).is_err());
        let mut invalid = program.clone();
        invalid.test.terminal = Some(TerminalOutcome::Reboot);
        assert!(validate_test(&invalid).is_err());
        let mut invalid = program.clone();
        invalid.test.args = vec![String::new(); 16];
        assert!(validate_test(&invalid).is_err());
        let mut invalid = program.clone();
        invalid.test.args = vec!["x\0y".to_owned()];
        assert!(validate_test(&invalid).is_err());
        let mut invalid = program.clone();
        invalid.test.stdin = Some("x\0y".to_owned());
        assert!(validate_test(&invalid).is_err());
        let mut invalid = program.clone();
        invalid.test.stdout = Some("x".repeat(4097));
        assert!(validate_test(&invalid).is_err());
        let mut native = programs
            .iter()
            .find(|p| p.contract() == "userspace")
            .unwrap()
            .clone();
        native.test.stdout = Some(String::new());
        assert!(validate_test(&native).is_err());
    }

    #[test]
    fn rejects_product_sources_outside_user_tree() {
        for source in [
            "tests/qemu/user/api_case.c",
            "../outside.c",
            "/tmp/outside.c",
            "user/c/missing.c",
            "user/c/../c/init.c",
            "user/c/programs.toml",
        ] {
            assert!(
                validate_product_source(source).is_err(),
                "accepted {source}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_product_source_symlink_escape() {
        use std::os::unix::fs::symlink;

        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("genrt-product-source-{}-{id}", std::process::id()));
        let allowed = root.join("user/c");
        fs::create_dir_all(&allowed).unwrap();
        fs::write(root.join("outside.c"), b"int main(void) { return 0; }").unwrap();
        symlink(root.join("outside.c"), allowed.join("escape.c")).unwrap();

        assert!(validate_product_source_below("user/c/escape.c", &root, &allowed).is_err());
        let _ = fs::remove_dir_all(root);
    }
}
