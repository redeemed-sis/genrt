use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Result, bail};

pub(crate) use crate::product::TerminalOutcome;
use crate::product::{self, Program};

/// One validated execution that dynamically covers a production program.
#[derive(Clone, Debug)]
pub(crate) struct Invocation {
    program: Program,
    path: String,
}

impl Invocation {
    /// Return the product program name used as argv[0].
    ///
    /// # Returns
    ///
    /// The exact program key from the registry.
    pub(crate) fn program(&self) -> &str {
        self.program.name()
    }

    /// Return the contract role whose supervisor executes this invocation.
    ///
    /// # Returns
    ///
    /// The role inherited from the product declaration.
    pub(crate) fn contract(&self) -> &str {
        self.program.contract()
    }

    /// Return the protocol case emitted around this invocation.
    ///
    /// # Returns
    ///
    /// The unique case identifier required by registry validation.
    pub(crate) fn case(&self) -> &str {
        self.program
            .contract_case()
            .expect("validated contract case")
    }

    /// Return the exact guest executable path passed to `execve`.
    ///
    /// # Returns
    ///
    /// The absolute guest path derived from the contract installation.
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    /// Return the expected child exit code.
    ///
    /// # Returns
    ///
    /// The bounded status compared after `waitpid`, or `None` for power control.
    pub(crate) const fn expected_exit(&self) -> Option<u8> {
        self.program.test.expected_exit
    }

    /// Return the terminal outcome expected instead of a process exit status.
    ///
    /// # Returns
    ///
    /// Restart or power-off for terminal production programs, and `None` for
    /// ordinary programs that return an exit status.
    pub(crate) const fn terminal(&self) -> Option<TerminalOutcome> {
        self.program.test.terminal
    }
}

/// Validated one-to-one dynamic invocation plan for production programs.
pub(crate) struct Plan {
    invocations: Vec<Invocation>,
}

impl Plan {
    /// Read the product registry and allocate one invocation per program.
    ///
    /// # Returns
    ///
    /// A plan in registry order, including programs with dedicated supervisors.
    ///
    /// # Errors
    ///
    /// Propagates product manifest, test and source validation failures.
    pub(crate) fn load() -> Result<Self> {
        let invocations = product::load()?
            .into_iter()
            .map(|program| Invocation {
                path: format!("/{}", program.contract_install()),
                program,
            })
            .collect();
        Ok(Self { invocations })
    }

    /// Find the invocation that dynamically covers one product program.
    ///
    /// # Arguments
    ///
    /// * `program` - Product name from `user/c/programs.toml`.
    ///
    /// # Returns
    ///
    /// The unique invocation, or `None` for an unknown program.
    pub(crate) fn for_program(&self, program: &str) -> Option<&Invocation> {
        self.invocations
            .iter()
            .find(|invocation| invocation.program() == program)
    }

    /// Select the same ordered invocations for supervisor and host expectations.
    ///
    /// # Arguments
    ///
    /// * `contract` - Supervisor role in the product registry.
    ///
    /// # Returns
    ///
    /// Registry-order iterator, empty for an unknown role.
    pub(crate) fn for_contract(&self, contract: &str) -> impl Iterator<Item = &Invocation> {
        self.invocations
            .iter()
            .filter(move |invocation| invocation.contract() == contract)
    }

    /// Generate and write the C invocation table consumed by one test supervisor.
    ///
    /// # Arguments
    ///
    /// * `output_dir` - Directory to create or reuse for `product_contracts.h`.
    /// * `contract` - Dynamic role selected for the supervisor.
    ///
    /// # Returns
    ///
    /// The generated header path.
    ///
    /// # Errors
    ///
    /// Returns an error when the role has no invocation or the output cannot
    /// be created or written.
    pub(crate) fn write_c_header(&self, output_dir: &Path, contract: &str) -> Result<PathBuf> {
        let header = self.c_header(contract)?;
        fs::create_dir_all(output_dir)?;
        let path = output_dir.join("product_contracts.h");
        fs::write(&path, header)?;
        Ok(path)
    }

    fn c_header(&self, contract: &str) -> Result<String> {
        let selected = self.for_contract(contract).collect::<Vec<_>>();
        if selected.is_empty() {
            bail!("program contract role {contract:?} has no invocations");
        }
        let mut header = String::from(
            "#pragma once
#include <stddef.h>

struct gtrt_program_contract {
    const char *case_name;
    const char *path;
    char *const *argv;
    int expected_exit;
    const char *input;
    const char *output;
};

",
        );
        for (index, invocation) in selected.iter().enumerate() {
            write!(header, "static char *gtrt_contract_{index}_argv[] = {{")?;
            write!(header, "{}, ", c_string(invocation.program()))?;
            for arg in &invocation.program.test.args {
                write!(header, "{}, ", c_string(arg))?;
            }
            header.push_str("NULL};\n");
        }
        header
            .push_str("\nstatic const struct gtrt_program_contract GTRT_PROGRAM_CONTRACTS[] = {\n");
        for (index, invocation) in selected.iter().enumerate() {
            let test = &invocation.program.test;
            writeln!(
                header,
                "    {{{}, {}, gtrt_contract_{index}_argv, {}, {}, {}}},",
                c_string(invocation.case()),
                c_string(invocation.path()),
                invocation.expected_exit().map(i16::from).unwrap_or(-1),
                optional_string(test.stdin.as_deref()),
                optional_string(test.stdout.as_deref()),
            )?;
        }
        writeln!(
            header,
            "}};\n#define GTRT_PROGRAM_CONTRACT_COUNT {}",
            selected.len()
        )?;
        Ok(header)
    }
}

fn optional_string(value: Option<&str>) -> String {
    value.map_or_else(|| "NULL".to_owned(), c_string)
}

fn c_string(value: &str) -> String {
    let mut literal = String::from("\"");
    for byte in value.bytes() {
        match byte {
            b'"' => literal.push_str("\\\""),
            b'\\' => literal.push_str("\\\\"),
            b'\n' => literal.push_str("\\n"),
            b'\r' => literal.push_str("\\r"),
            b'\t' => literal.push_str("\\t"),
            // Fixed-width octal can't absorb following digits. Escape '?' too
            // so that no pair in the manifest can form a C trigraph.
            b'?' | 0..=31 | 127..=255 => write!(literal, "\\{byte:03o}").unwrap(),
            _ => literal.push(char::from(byte)),
        }
    }
    literal.push('"');
    literal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_drives_invocation_identity_and_arguments() {
        let plan = Plan::load().unwrap();
        assert_eq!(plan.invocations.len(), product::load().unwrap().len());
        let init = plan.for_program("init").unwrap();
        assert_eq!(init.path(), "/.__genrt_test__/bin/init");
        assert_eq!(init.case(), "production-init-exec-smoke");
        let storage = plan.c_header("storage").unwrap();
        assert!(storage.contains(r#"{"wc", "-l", NULL}"#));
        assert!(storage.contains(r#""sbase-wc", "/bin/wc","#));
        assert!(storage.contains(r#", 0, "hello\nworld\n", "2\n"}"#));
        assert!(!storage.contains(init.case()));
        assert!(plan.c_header("unknown").is_err());
    }

    #[test]
    fn c_literals_keep_empty_redirects_and_exact_bytes() {
        assert_eq!(optional_string(None), "NULL");
        assert_eq!(optional_string(Some("")), "\"\"");
        assert_eq!(
            c_string("\"\\\n\r\t\x017??/\u{e9}"),
            r#""\"\\\n\r\t\0017\077\077/\303\251""#
        );
    }
}
