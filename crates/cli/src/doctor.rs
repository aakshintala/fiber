//! `fiber doctor`: the startup report. It reads the home directory and
//! the local hub, runs no session, loads no Lua, connects to nothing but
//! the hub socket, and runs no credential command.

use std::io::{self, Write};
use std::path::Path;
use std::time::SystemTime;

use contract::ErrorCode;
use contract::feedback::{
    DoctorCrash, DoctorCredentialSource, DoctorFiber, DoctorHub, DoctorHubState, DoctorLogError,
    DoctorLogs, DoctorReadiness, DoctorReport, DoctorVerdict,
};
use contract::shapes::Failure;

use crate::{CliError, DoctorText};

mod files;
mod public;
mod startup;

// These reads return blockers only; catalog age changes deprecation
// metadata, which they neither report nor filter.
const BLOCKER_ONLY_NOW: SystemTime = SystemTime::UNIX_EPOCH;

pub(crate) use files::{age, clean, newest_crash, newest_error};
pub(crate) use startup::startup;

/// Reads the first startup blocker without building the doctor's full report.
pub fn first_blocker(
    home: &Path,
    workspace: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    has_userinfo: &dyn Fn(&str) -> bool,
) -> Option<(String, bool)> {
    startup(home, workspace, &[], env, has_userinfo, BLOCKER_ONLY_NOW)
        .blocker
        .map(|blocker| (blocker.line, blocker.key))
}

#[cfg(test)]
#[path = "doctor/doctor_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "doctor/socket_path_tests.rs"]
mod socket_path_tests;

/// The hub's state for one report: the injected seam `run` tests through,
/// and the bounded `probe` production fills.
#[derive(Clone)]
pub(crate) enum Hub {
    /// No hub socket, or a refused one.
    NotRunning,
    /// A hub answered the connect: its environment may still be unknown.
    Running {
        /// The hub's variables, or why they are unknown.
        environment: Result<contract::events::Variables, String>,
    },
    /// The connect failed another way.
    Unknown(String),
}

/// Everything `run` reads: the report's inputs, all injected but home.
struct Inputs<'a> {
    home: &'a Path,
    workspace: &'a Path,
    version: &'a str,
    now: SystemTime,
    env: &'a dyn Fn(&str) -> Option<String>,
    has_userinfo: &'a dyn Fn(&str) -> bool,
    hub: &'a dyn Fn(&Path, &dyn contract::clock::Clock) -> Hub,
    clock: &'a dyn contract::clock::Clock,
}

/// Builds one structured report, then prints that value on `out` and notices
/// on `err`. A closed `out` is the only failure once home and workspace resolve.
fn run(inputs: &Inputs<'_>, out: &mut dyn Write, err: &mut dyn Write) -> Result<bool, CliError> {
    let (report, notices) = collect(inputs);
    for notice in notices {
        // A notice lost to a closed stderr changes nothing.
        drop(writeln!(err, "fiber: {}", clean(&notice.message)));
    }
    for line in report_lines(&report) {
        writeln!(out, "{line}").map_err(CliError::DoctorReport)?;
    }
    Ok(matches!(report.verdict, DoctorVerdict::Ready))
}

/// Collects startup, hub and log facts once, without rendering them.
fn collect(inputs: &Inputs<'_>) -> (DoctorReport, Vec<contract::events::Notice>) {
    let checked = startup(
        inputs.home,
        inputs.workspace,
        &[],
        inputs.env,
        inputs.has_userinfo,
        inputs.now,
    );
    let verdict = if checked.blocker.is_some() {
        DoctorVerdict::Blocked {
            blockers: checked.blockers,
        }
    } else {
        DoctorVerdict::Ready
    };
    let guide_missing = !config::docs_dir(inputs.home).is_dir();
    let report = DoctorReport {
        verdict,
        fiber: DoctorFiber {
            version: inputs.version.to_owned(),
            permissions: checked.permissions,
            mcp_servers: checked.mcp_servers,
            user_guide_missing: guide_missing,
        },
        model: checked.model,
        providers: checked.providers,
        extensions: checked.extensions,
        hub: hub(inputs),
        logs: logs(inputs),
    };
    (report, checked.notices)
}

/// Captures the local hub's state and environment without connecting elsewhere.
fn hub(inputs: &Inputs<'_>) -> DoctorHub {
    match (inputs.hub)(inputs.home, inputs.clock) {
        Hub::NotRunning => DoctorHub {
            state: DoctorHubState::NotRunning,
            path: Vec::new(),
            variables: Vec::new(),
            source: None,
        },
        Hub::Unknown(reason) => DoctorHub {
            state: DoctorHubState::Unknown {
                reason: clean(&reason),
            },
            path: Vec::new(),
            variables: Vec::new(),
            source: None,
        },
        Hub::Running { environment } => match environment {
            Ok(variables) => DoctorHub {
                state: DoctorHubState::Running,
                // "" is an environment with no `PATH`, which splits into one
                // empty entry: it has none.
                path: std::env::split_paths(std::ffi::OsStr::new(&variables.path))
                    .filter(|_| !variables.path.is_empty())
                    .map(|path| clean(&path.to_string_lossy()))
                    .collect(),
                variables: variables.names.iter().map(|name| clean(name)).collect(),
                source: Some(match variables.source {
                    contract::events::VariablesSource::LoginShell => "login shell".to_owned(),
                    contract::events::VariablesSource::Inherited => {
                        "inherited, because the login-shell capture failed".to_owned()
                    }
                }),
            },
            Err(reason) => DoctorHub {
                state: DoctorHubState::EnvironmentUnknown {
                    reason: clean(&reason),
                },
                path: Vec::new(),
                variables: Vec::new(),
                source: None,
            },
        },
    }
}

/// Captures the newest diagnostic files and whether the user guide is missing.
fn logs(inputs: &Inputs<'_>) -> DoctorLogs {
    let directory = config::logs_dir(inputs.home);
    let newest_error = newest_error(&directory).map(|(file, timestamp, code, message)| {
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(timestamp);
        DoctorLogError {
            path: directory.join(&file),
            file,
            age: age(inputs.now, at),
            code: ErrorCode::from_name(&clean(&code)),
            message: clean(&message),
        }
    });
    let newest_crash =
        newest_crash(&config::crashes_dir(inputs.home)).map(|(path, modified)| DoctorCrash {
            age: age(inputs.now, modified),
            path,
        });
    DoctorLogs {
        directory,
        newest_error,
        newest_crash,
    }
}

/// The plain-text form shared by `fiber doctor` and feedback reports.
fn report_text(report: &DoctorReport) -> String {
    let mut text = report_lines(report).join("\n");
    text.push('\n');
    text
}

/// Renders the report's facts in their accepted order.
fn report_lines(report: &DoctorReport) -> Vec<String> {
    let mut lines = match &report.verdict {
        DoctorVerdict::Ready => vec![
            "✓ A session can start.".to_owned(),
            "No key is checked against its server.".to_owned(),
        ],
        DoctorVerdict::Blocked { blockers } => {
            std::iter::once("✗ A session can't start.".to_owned())
                .chain(blockers.iter().cloned())
                .collect()
        }
    };
    lines.push(String::new());
    lines.push("Fiber".to_owned());
    lines.push(format!("fiber {}", report.fiber.version));
    if let Some(permissions) = &report.fiber.permissions {
        lines.push(format!("permissions: {permissions}"));
    }
    if let Some(count) = report.fiber.mcp_servers {
        lines.push(format!("MCP servers: {count}"));
    }
    if report.fiber.user_guide_missing {
        lines.push("user guide not installed: run `fiber update`".to_owned());
    }

    lines.push(String::new());
    lines.push("Model".to_owned());
    match (&report.model.name, &report.model.provider) {
        (Some(model), Some(provider)) => {
            lines.push(format!("model: {model} (provider {provider})"));
        }
        (Some(model), None) => lines.push(format!("model: {model}")),
        (None, _) => lines.push("model: none".to_owned()),
    }
    if let Some(line) = contract::feedback::doctor_reviewer_line(&report.model) {
        lines.push(line.to_owned());
    }
    if let Some(credential) = &report.model.credential {
        lines.push(format!(
            "credential {}: {} ({})",
            credential.label,
            credential_source_text(&credential.source),
            readiness_text(credential.readiness)
        ));
    }

    lines.push(String::new());
    lines.push("Providers".to_owned());
    for provider in &report.providers {
        lines.push(format!(
            "{}: {}",
            provider.name,
            readiness_text(provider.readiness)
        ));
        if let Some(warning) = &provider.models_dev_warning {
            lines.push(warning.clone());
        }
        for credential in &provider.credentials {
            let marker = if provider.is_default
                && report.model.credential.as_ref().is_some_and(|selected| {
                    selected.label == credential.label && selected.source == credential.source
                }) {
                "*"
            } else {
                " "
            };
            lines.push(format!(
                "  {marker} {}  {} ({})",
                credential.label,
                credential_source_text(&credential.source),
                readiness_text(credential.readiness)
            ));
        }
    }

    if !report.extensions.is_empty() {
        lines.push(String::new());
        lines.push("Extensions".to_owned());
        for secret in &report.extensions {
            match &secret.status {
                contract::feedback::DoctorExtensionSecretStatus::Missing { login } => {
                    lines.push(format!(
                        "secret {} (from {}) is not stored: run `{login}`",
                        secret.name, secret.extension
                    ))
                }
                contract::feedback::DoctorExtensionSecretStatus::Unreadable { reason } => lines
                    .push(format!(
                        "secret {} (from {}) cannot be read: {reason}",
                        secret.name, secret.extension
                    )),
            }
        }
    }

    lines.push(String::new());
    lines.push("Hub".to_owned());
    match &report.hub.state {
        DoctorHubState::NotRunning => lines.push("hub: not running".to_owned()),
        DoctorHubState::Running => lines.push("hub: running".to_owned()),
        DoctorHubState::Unknown { reason } => lines.push(format!("hub: unknown ({reason})")),
        DoctorHubState::EnvironmentUnknown { reason } => {
            lines.push("hub: running".to_owned());
            lines.push(format!("hub environment: unknown ({reason})"));
        }
    }
    if let Some(source) = &report.hub.source {
        lines.push(format!("hub environment: {source}"));
        let path = if report.hub.path.is_empty() {
            "not set".to_owned()
        } else {
            report.hub.path.join(":")
        };
        lines.push(format!("hub PATH: {path}"));
        lines.push(format!(
            "hub variables: {}",
            report.hub.variables.join(", ")
        ));
    }

    lines.push(String::new());
    lines.push("Logs".to_owned());
    lines.push(format!("logs: {}", report.logs.directory.display()));
    if let Some(error) = &report.logs.newest_error {
        lines.push(format!(
            "newest error: {}, {} old, {}: {}",
            error.file,
            error.age,
            error.code.name(),
            error.message
        ));
    } else {
        lines.push("newest error: none".to_owned());
    }
    if let Some(crash) = &report.logs.newest_crash {
        lines.push(format!(
            "newest crash: {}, {} old",
            crash.path.display(),
            crash.age
        ));
    } else {
        lines.push("newest crash: none".to_owned());
    }
    lines
}

fn readiness_text(readiness: DoctorReadiness) -> &'static str {
    match readiness {
        DoctorReadiness::Found => "key found",
        DoctorReadiness::NotChecked => "not checked",
        DoctorReadiness::Missing => "no key",
    }
}

/// The plain-text form of each credential source, shared by report projections.
fn credential_source_text(source: &DoctorCredentialSource) -> String {
    match source {
        DoctorCredentialSource::Stored { path } => format!("stored in {path}"),
        DoctorCredentialSource::Environment { name } => format!("environment variable {name}"),
        DoctorCredentialSource::File { path } => format!("file {path}"),
        DoctorCredentialSource::Command { program } => format!("command {program} (not run)"),
        DoctorCredentialSource::Extension { description } => {
            format!("read by credential() (not checked): {description}")
        }
        DoctorCredentialSource::Missing => "nothing stored or configured".to_owned(),
        DoctorCredentialSource::Unreadable { reason } => format!("cannot be read: {reason}"),
    }
}

/// The hub's state over the bounded diagnostic exchange: one connection
/// within [`STATUS_WITHIN`], starting nothing. A hub that answers the
/// connect but stays silent, refuses, or garbles its variables is still
/// running, with its environment unknown.
fn probe(home: &Path, clock: &dyn contract::clock::Clock) -> Hub {
    use crate::hub_status::{Diagnostic, STATUS_WITHIN, diagnose};
    match diagnose(home, clock, STATUS_WITHIN) {
        Diagnostic::Absent => Hub::NotRunning,
        Diagnostic::Connected(result) => {
            let environment = match result {
                Ok(reply) => reply.variables,
                Err(failure) => Err(failure.message),
            };
            Hub::Running { environment }
        }
        Diagnostic::Failed(failure) => Hub::Unknown(failure.message),
    }
}

/// The public entry point: resolves home without creating anything and
/// reports. 0 when a session can start, 1 with the first blocker,
/// otherwise the failure's code.
pub fn doctor(
    version: &str,
    clock: &dyn contract::clock::Clock,
    remote: &dyn contract::McpRemote,
) -> i32 {
    let home = match config::fiber_home_path_from_env() {
        Ok(home) => home,
        Err(error) => return crate::fail(CliError::Config(error).into()),
    };
    let workspace = match std::env::current_dir() {
        Ok(workspace) => workspace,
        Err(source) => {
            return crate::fail(CliError::DoctorDirectory(source).into());
        }
    };
    let now = clock.wall();
    match run(
        &Inputs {
            home: &home,
            workspace: &workspace,
            version,
            now,
            env: &|name| std::env::var(name).ok(),
            has_userinfo: &|url| remote.has_userinfo(url),
            hub: &probe,
            clock,
        },
        &mut io::stdout(),
        &mut io::stderr(),
    ) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(error) => crate::finish_code(Err::<i32, CliError>(error)),
    }
}

/// Runs the production report into a buffer and returns its plain-text form,
/// whole and with the account labels and email addresses taken out.
/// The values come from the structured report used by `fiber doctor` and `/doctor`.
pub fn capture(
    home: &Path,
    workspace: &Path,
    version: &str,
    clock: &dyn contract::clock::Clock,
    remote: &dyn contract::McpRemote,
) -> Result<DoctorText, CliError> {
    let inputs = Inputs {
        home,
        workspace,
        version,
        now: clock.wall(),
        env: &|name| std::env::var(name).ok(),
        has_userinfo: &|url| remote.has_userinfo(url),
        hub: &probe,
        clock,
    };
    let report = collect(&inputs).0;
    let full = report_text(&report);
    let public = public::public_text(&full, &public::labels(&report));
    Ok(DoctorText { full, public })
}

/// Captures the structured report for the `/doctor` reader.
pub fn capture_report(
    home: &Path,
    workspace: &Path,
    version: &str,
    clock: &dyn contract::clock::Clock,
    remote: &dyn contract::McpRemote,
) -> Result<DoctorReport, CliError> {
    let inputs = Inputs {
        home,
        workspace,
        version,
        now: clock.wall(),
        env: &|name| std::env::var(name).ok(),
        has_userinfo: &|url| remote.has_userinfo(url),
        hub: &probe,
        clock,
    };
    Ok(collect(&inputs).0)
}

/// Annotates a fresh session's failure with the doctor line for the same
/// cause: `<line>\n<original>`, keeping code, provider and retry. Only a
/// key blocker whose code matches, with no provider detail, annotates.
pub fn with_fix(failure: Failure, overrides: &[String]) -> Failure {
    let (Ok(home), Ok(workspace)) = (config::fiber_home_path_from_env(), std::env::current_dir())
    else {
        return failure;
    };
    fix_at(failure, overrides, &home, &workspace, &|name| {
        std::env::var(name).ok()
    })
}

/// `with_fix` against explicit inputs, so tests name the home, workspace
/// and environment instead of the process's.
pub(crate) fn fix_at(
    failure: Failure,
    overrides: &[String],
    home: &Path,
    workspace: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Failure {
    let checked = startup(
        home,
        workspace,
        overrides,
        env,
        &|_| false,
        BLOCKER_ONLY_NOW,
    );
    let Some(blocker) = checked.blocker else {
        return failure;
    };
    if !blocker.key || blocker.code != failure.code || failure.provider.is_some() {
        return failure;
    }
    Failure {
        message: format!("{}\n{}", blocker.line, failure.message),
        ..failure
    }
}
