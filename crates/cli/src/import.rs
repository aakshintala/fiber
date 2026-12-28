//! `fiber import <source>` (`docs/configuration.md`, "Importing";
//! `docs/invocation.md`, "Commands and flags"): copies mapped settings into
//! Fiber home and skills into `~/.agents/skills/` once, printing what landed
//! and what was left behind with reasons. Names only, never secret values.

use std::io;
use std::path::Path;

use config::ImportSource;
use contract::clock::Clock;

use crate::{CliError, finish, write_line};

/// Copies mapped settings into Fiber home and skills into
/// `~/.agents/skills/` once, printing what landed and what was left behind
/// with reasons: names only, never secret values.
pub fn import(
    source: ImportSource,
    check: &dyn contract::skills::PersonalSourceCheck,
    clock: &dyn Clock,
) -> i32 {
    finish(run(source, check, clock))
}

/// Resolves Fiber home and the person's home from the environment, runs
/// the import against those paths, and prints what landed and what was
/// left behind with reasons.
fn run(
    source: ImportSource,
    check: &dyn contract::skills::PersonalSourceCheck,
    clock: &dyn Clock,
) -> Result<(), CliError> {
    let home = config::fiber_home_from_env()?;
    let Some(home_env) = std::env::var_os("HOME") else {
        return Err(CliError::Forwarded(doors::failure(
            contract::ErrorCode::IoFailed,
            "HOME is not set, so the source home cannot be found.",
        )));
    };
    let home_env = Path::new(&home_env);
    if !home_env.is_absolute() {
        return Err(CliError::Forwarded(doors::failure(
            contract::ErrorCode::IoFailed,
            "HOME must be an absolute path, so the source home cannot be found.",
        )));
    }
    let already = crate::setup::receipt_completed(&home, source);
    let report = config::import_source(
        &home,
        &config::source_home(home_env, source),
        &config::agents_skills_dir(home_env),
        source,
        check,
        clock,
    )?;
    let mut out = io::stdout();
    if report.imported == config::Imported::default() && report.left_behind.is_empty() {
        let found = if already {
            "already imported from"
        } else {
            "nothing to import from"
        };
        let dir = config::source_home(Path::new("~"), source);
        write_line(&mut out, &format!("{found} {}", dir.display()))?;
    }
    for name in &report.imported.skills {
        write_line(&mut out, &format!("imported skill {name}"))?;
    }
    for name in &report.imported.commands {
        write_line(&mut out, &format!("imported command {name}"))?;
    }
    for name in &report.imported.instructions {
        write_line(&mut out, &format!("imported instruction {name}"))?;
    }
    for name in &report.imported.mcp_servers {
        write_line(&mut out, &format!("imported server {name}"))?;
    }
    for left in &report.left_behind {
        write_line(
            &mut out,
            &format!("left behind {}: {}", left.item, left.reason),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "a failure is the test's")]

    use std::time::Duration;

    use fakes::Deadline;
    use fakes::TempDir;
    use fakes::clock::FakeClock;

    use super::*;

    /// The child's marker: set, the test runs the entry and exits with
    /// its code, so the parent proves what `import` returns. Only this
    /// crate's own tests run against its mutants (`docs/testing/mutants.md`,
    /// "Proving a test bites"), so the exit codes the binary tests pin
    /// still need tests here: replacing the entry's return with a constant
    /// must fail one of them.
    const CHILD: &str = "FIBER_CLI_IMPORT_CHILD";

    /// How long the re-run child may run before the test kills it and
    /// fails: the import reads local files only.
    const CHILD_WITHIN: Duration = Duration::from_secs(10);

    fn child_name() -> String {
        module_path!().split_once("::").unwrap().1.to_owned()
    }

    /// The failure exit code, and nothing else, is pinned here: output
    /// and landed files are pinned by `crates/main/tests/commands/import.rs`. What
    /// only a child proves is the branch `run` takes before any import:
    /// no `HOME` in the environment.
    #[test]
    fn import_without_a_home_dir_exits_nonzero() {
        if std::env::var_os(CHILD).is_some() {
            let clock = FakeClock::new();
            std::process::exit(import(
                ImportSource::Codex,
                &config::no_personal_sources,
                clock.as_ref(),
            ));
        }
        let fixture = TempDir::new("fiber-import-cli");
        let output = fakes::rerun_prepared(
            &format!("{}::import_without_a_home_dir_exits_nonzero", child_name()),
            &[(CHILD, "1")],
            Deadline::after(CHILD_WITHIN),
            |command| {
                command
                    .env("FIBER_HOME", fixture.path().join("home"))
                    .env_remove("HOME");
            },
        );
        assert_ne!(output.status.code(), Some(0), "{output:?}");
    }

    /// A relative `HOME` is refused before any import path is derived.
    #[test]
    fn relative_home_is_refused() {
        const CHILD_RELATIVE: &str = "FIBER_CLI_IMPORT_CHILD_RELATIVE";
        if std::env::var_os(CHILD_RELATIVE).is_some() {
            let clock = FakeClock::new();
            std::process::exit(import(
                ImportSource::Codex,
                &config::no_personal_sources,
                clock.as_ref(),
            ));
        }
        let fixture = TempDir::new("fiber-import-cli-relative-home");
        let output = fakes::rerun_prepared(
            &format!("{}::relative_home_is_refused", child_name()),
            &[(CHILD_RELATIVE, "1")],
            Deadline::after(CHILD_WITHIN),
            |command| {
                command
                    .env("FIBER_HOME", fixture.path().join("home"))
                    .env("HOME", "relative-home");
            },
        );
        assert_ne!(output.status.code(), Some(0), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("HOME must be an absolute path, so the source home cannot be found."),
            "{output:?}"
        );
    }

    /// The child's success marker: set, the test runs the entry and
    /// exits with its code, so the parent proves the success path returns
    /// zero.
    const CHILD_SUCCESS: &str = "FIBER_CLI_IMPORT_CHILD_SUCCESS";

    /// The success exit code, and nothing else: with a person's home
    /// holding no source home the import succeeds, so a constant entry
    /// return fails this test.
    #[test]
    fn import_success_exits_zero() {
        if std::env::var_os(CHILD_SUCCESS).is_some() {
            let clock = FakeClock::new();
            std::process::exit(import(
                ImportSource::Codex,
                &config::no_personal_sources,
                clock.as_ref(),
            ));
        }
        let fixture = TempDir::new("fiber-import-cli");
        let output = fakes::rerun_prepared(
            &format!("{}::import_success_exits_zero", child_name()),
            &[(CHILD_SUCCESS, "1")],
            Deadline::after(CHILD_WITHIN),
            |command| {
                command
                    .env("FIBER_HOME", fixture.path().join("home"))
                    .env("HOME", fixture.path());
            },
        );
        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }
}
