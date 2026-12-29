//! Picking the reviewer model at login (`docs/model-routing.md`,
//! "Logging in"): the chosen provider's model list with the saved choice
//! preselected, and the one-key save. Shared by `fiber login` and the
//! terminal app's `/login`: neither runs a second credential transaction,
//! and neither starts any other extension.

use std::io::{self, BufRead, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use config::{Config, Sources, get_global, replace_global};
use contract::{ErrorCode, clock::Clock};
use extensions::{Browser, Providers, login_provider};

use crate::CliError;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::Errno;
use serde_json::Value;

use super::installed;
use crate::setup::{Answer, ModelList};

/// The reviewer choice for one provider: its models as local IDs, in the
/// provider's order, never padded with a stale saved ID, with the saved or
/// package choice preselected. Empty `models` is an explicit skip, even
/// when `selected` names a saved pick. Holds only local IDs and public
/// notices, never a secret or a live VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewerModels {
    /// The provider's model IDs, in its order.
    pub models: Vec<String>,
    /// The IDs its data recommends: the prompt lists these first, then
    /// `Other…`, which opens the rest (`docs/model-routing.md`,
    /// "Recommended models"). Empty lists every model flat.
    pub recommended: Vec<String>,
    /// The saved pick, else the package default, kept even when the list
    /// does not name it.
    pub selected: Option<String>,
    /// Whether `selected` is the saved pick rather than the package default.
    pub saved: bool,
    /// One line per discovery problem, already redacted.
    pub notices: Vec<String>,
}

/// The setting path `providers."<name>".<setting>`, quoting names with a dot.
fn provider_setting_key(name: &str, setting: &str) -> String {
    if name.contains('.') {
        format!("providers.\"{name}\".{setting}")
    } else {
        format!("providers.{name}.{setting}")
    }
}

/// `providers."<name>".reviewer_model`, with a name holding a dot quoted;
/// each provider keeps its own reviewer pick.
fn reviewer_key(name: &str) -> String {
    provider_setting_key(name, "reviewer_model")
}

/// The key's segments, refusing before any read or write when the existing
/// display/parse syntax cannot represent `name`: a name it cannot
/// round-trip, such as one holding both a dot and a quote, never becomes a
/// dotted path. The credential and every config byte stay as they were.
fn reviewer_segments(name: &str) -> Result<Vec<String>, CliError> {
    let key = reviewer_key(name);
    let expected = vec![
        "providers".to_owned(),
        name.to_owned(),
        "reviewer_model".to_owned(),
    ];
    match config::path::parse(&key) {
        Some(segments) if segments == expected => Ok(segments),
        _ => Err(CliError::ReviewerNameUnrepresentable { key: key.clone() }),
    }
}

/// Discovery never opens a browser: the handle only satisfies the VM
/// builder, and no discovery callback may reach it.
struct NoBrowser;

impl Browser for NoBrowser {
    fn open(&self, _url: &str) {}

    fn show(&self, _url: &str, _code: &str) {}

    fn attended(&self) -> bool {
        false
    }
}

/// Runs a credential command to completion, killing it at `timeout`: the
/// runner discovery's credential check takes. Time passes on the login's
/// injected clock, never the process clock. A stored credential answers
/// that check first, so this runs only for a configured command source.
fn run_command(
    command: &mut Command,
    timeout: Duration,
    clock: &Arc<dyn Clock>,
) -> io::Result<std::process::Output> {
    let mut child = support::spawn::spawn(command)?;
    let start = clock.now();
    loop {
        match child.try_wait()? {
            Some(_) => return child.wait_with_output(),
            None if clock.now().saturating_duration_since(start) >= timeout => {
                if child.kill().is_err() {
                    // Already gone: the wait below still reaps it.
                }
                drop(child.wait());
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the credential command timed out",
                ));
            }
            None => clock.sleep(Duration::from_millis(10)),
        }
    }
}

/// A provider error with its secret-bearing text replaced: no callback
/// text, path or value reaches a notice, an error or a log. Only the
/// requested provider and its admitted extension are named.
fn redacted(provider: &str, owner: &str) -> String {
    format!("`{provider}`'s model list from `{owner}` is unavailable; keeping the stored list.")
}

/// The transport cause when `message` is a `models()` failure that never
/// reached the host: DNS, or a refused or unroutable connection. A timeout, a
/// TLS failure (ureq wraps a rustls failure in an I/O error too) and a host
/// that answered are not.
// debt: reads ureq's and the OS's wording behind `host.http: `, because the
// failure code does not cross the Lua error; when the host.http error carries
// a code across the Lua boundary, classify by `connection_failed` instead.
fn unreachable_cause(message: &str) -> Option<&str> {
    const UNREACHABLE_IO: [&str; 4] = [
        "failed to lookup address information",
        "Connection refused",
        "Network is unreachable",
        "No route to host",
    ];
    let (_, cause) = message.split_once(": host.http: ")?;
    match cause.strip_prefix("io: ") {
        Some(cause) => UNREACHABLE_IO
            .iter()
            .any(|wording| cause.starts_with(wording))
            .then_some(cause),
        None => matches!(cause, "host not found" | "connection failed").then_some(cause),
    }
}

/// The one line for an unreachable host: the configured per-account hosts,
/// the cause, the credential `label` being logged in, the setting to check,
/// and that the credential is saved. `None`
/// when the provider declares no per-account host or none has a value.
fn unreachable_line(
    data: &config::ProviderData,
    config: &Config,
    owner: &str,
    label: &str,
    cause: &str,
) -> Option<String> {
    let mut settings = Vec::new();
    let mut hosts = Vec::new();
    for (setting, declared) in &data.placeholders {
        let value = match config.extensions().get(owner, &[], setting) {
            Ok(Some(Value::String(value))) if !value.is_empty() => Some(value),
            _ => declared
                .env
                .as_deref()
                .and_then(|variable| std::env::var(variable).ok()),
        };
        if let Some(host) = value
            .as_deref()
            .and_then(Providers::validate_host)
            .map(str::to_owned)
        {
            settings.push(format!("`{setting}`"));
            hosts.push(host);
        }
    }
    if hosts.is_empty() {
        return None;
    }
    Some(format!(
        "Couldn't reach {}: {cause} (label `{label}`). Check {}; the login is saved.",
        hosts.join(", "),
        settings.join(", "),
    ))
}

/// Reads the reviewer choice for the installed provider `name`: its models
/// through its own admitted extension only, preselecting the saved global
/// value, else the package default. The caller has stored the credential:
/// discovery runs only for a provider with one, serving its data or cache
/// otherwise, and every notice crossing the discovery seam is redacted. A
/// malformed or unreadable configuration is an error, never permission to
/// guess. Writes nothing except the provider's own model cache, which a
/// successful uncached discovery updates as it returns. `key_login_label`
/// classifies only a failed `models()` callback's HTTP 401 as a rejected key;
/// callback text and other HTTP statuses remain generic.
pub fn reviewer_models(
    home: &Path,
    providers: &Providers,
    name: &str,
    key_login_label: Option<&str>,
    clock: Arc<dyn Clock>,
) -> Result<ReviewerModels, CliError> {
    reviewer_models_inner(home, providers, name, key_login_label, None, clock)
}

/// Reads reviewer choices after a key login, using only that invocation's key
/// for model discovery even when another label is configured for the provider.
pub fn reviewer_models_for_login(
    home: &Path,
    providers: &Providers,
    name: &str,
    label: &str,
    clock: Arc<dyn Clock>,
) -> Result<ReviewerModels, CliError> {
    reviewer_models_inner(home, providers, name, Some(label), Some(label), clock)
}

fn reviewer_models_inner(
    home: &Path,
    providers: &Providers,
    name: &str,
    key_login_label: Option<&str>,
    discovery_label: Option<&str>,
    clock: Arc<dyn Clock>,
) -> Result<ReviewerModels, CliError> {
    let data = installed(providers, name)?.clone();
    let key = reviewer_key(name);
    let stored = match get_global(home, &key)? {
        Some(value) => value.as_str().map(str::to_owned),
        None => None,
    };
    let saved = stored.is_some();
    let selected = stored.or_else(|| data.reviewer_model.clone());
    let fallback: Vec<String> = data.models.iter().map(|model| model.id.clone()).collect();
    let Some(owner) = providers.extension_of(name).map(str::to_owned) else {
        // No recorded owner: no hook to run, so the data file's list
        // stands, with no notice.
        return Ok(ReviewerModels {
            models: fallback,
            recommended: data.recommended,
            selected,
            saved,
            notices: Vec::new(),
        });
    };
    // The home layers are discovery's configuration: the stored
    // credential it checks was just written to the global file, so the
    // check does not depend on the launch directory.
    let (_, project) = crate::project_of(home, home)?;
    let overrides = discovery_label
        .map(|label| {
            format!(
                "{}={}",
                super::credential_key(name),
                Value::String(label.to_owned())
            )
        })
        .into_iter()
        .collect();
    let config = Config::load(Sources {
        home: home.to_path_buf(),
        workspace: home.to_path_buf(),
        project,
        overrides,
    })?;
    let lua = match login_provider(
        home,
        providers,
        name,
        Arc::new(NoBrowser),
        Arc::clone(&clock),
    ) {
        Ok(lua) => lua,
        Err(_) => {
            return Ok(ReviewerModels {
                models: fallback,
                recommended: data.recommended,
                selected,
                saved,
                notices: vec![redacted(name, &owner)],
            });
        }
    };
    // A temporary registry takes the admission: the installed providers
    // stay as loaded, and the VM drops with this return.
    let mut temp = providers.clone();
    let run = |command: &mut Command, timeout: Duration| run_command(command, timeout, &clock);
    let (discovery_notices, http_status) = if key_login_label.is_some() {
        temp.add_lua_for_login(&owner, &lua, &config, &run, &|name| {
            std::env::var(name).ok()
        })
    } else {
        (
            temp.add_lua_detailed(&owner, &lua, &config, &run, &|name| {
                std::env::var(name).ok()
            }),
            None,
        )
    };
    if let (Some(label), Some(401)) = (key_login_label, http_status) {
        return Err(CliError::Rejected {
            code: ErrorCode::AuthenticationFailed,
            message: format!("Rejected key for `{name}` under label `{label}`."),
        });
    }
    let had_invalid_models = discovery_notices
        .iter()
        .any(|discovery| discovery.notice.code == contract::ErrorCode::ModelInvalid);
    let mut rejected_by_reason: Vec<(String, Vec<String>)> = Vec::new();
    for discovery in discovery_notices
        .iter()
        .filter(|discovery| discovery.notice.code == contract::ErrorCode::ModelInvalid)
    {
        let Some(id) = discovery.rejected_model_id.as_deref() else {
            continue;
        };
        let reason = discovery
            .rejected_model_reason
            .as_deref()
            .unwrap_or("failed validation.");
        if let Some((_, models)) = rejected_by_reason
            .iter_mut()
            .find(|(known_reason, _)| known_reason == reason)
        {
            if !models.iter().any(|known| known == id) {
                models.push(id.to_owned());
            }
        } else {
            rejected_by_reason.push((reason.to_owned(), vec![id.to_owned()]));
        }
    }
    // A login whose host never answered keeps its credential and says so in
    // one line, instead of the generic notice (`docs/model-routing.md`, "A
    // per-account host").
    let unreachable = key_login_label.and_then(|label| {
        let cause = discovery_notices
            .iter()
            .find_map(|discovery| unreachable_cause(&discovery.notice.message))?;
        unreachable_line(&data, &config, &owner, label, cause)
    });
    let mut notices: Vec<String> = match unreachable {
        Some(line) => vec![line],
        None => discovery_notices
            .into_iter()
            .filter(|discovery| discovery.notice.code != contract::ErrorCode::ModelInvalid)
            .map(|_| redacted(name, &owner))
            .collect(),
    };
    let models: Vec<String> = temp
        .get(name)
        .map(|data| data.models.iter().map(|model| model.id.clone()).collect())
        .unwrap_or(fallback);
    if had_invalid_models {
        let reasons = rejected_by_reason
            .iter()
            .map(|(reason, ids)| {
                let count = ids.len();
                let noun = if count == 1 { "model" } else { "models" };
                let verb = if count == 1 { "has" } else { "have" };
                let names = ids
                    .iter()
                    .map(|id| format!("`{id}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{count} {noun} ({names}) {verb} validator reason \"{reason}\"")
            })
            .collect::<Vec<_>>()
            .join("; ");
        let status = if models.is_empty() {
            "none are left."
        } else {
            "keeping the listed ones."
        };
        notices.push(format!(
            "`{name}` left out models that failed validation: {reasons}; {status}"
        ));
    }
    if models.is_empty() {
        notices.push(format!(
            "`{name}` lists no models; the credential stays, with no reviewer set."
        ));
    }
    let recommended = temp
        .get(name)
        .map_or(data.recommended, |found| found.recommended.clone());
    Ok(ReviewerModels {
        models,
        recommended,
        selected,
        saved,
        notices,
    })
}

/// Saves `id` as provider `name`'s reviewer, exactly as listed: no
/// discovery rerun, no second list check, so a stale Enter still lands.
/// Names the key on failure; the stored credential stays either way.
pub fn set_reviewer(home: &Path, name: &str, id: &str) -> Result<(), CliError> {
    let key = reviewer_key(name);
    reviewer_segments(name)?;
    replace_global(home, &key, Some(Value::String(id.to_owned())))
        .map(|_| ())
        .map_err(|source| CliError::ReviewerNotSaved {
            key: key.clone(),
            source,
        })
}

/// How long one terminal prompt wait blocks before rechecking the
/// cancellation latch: a SIGINT during blocked input lands at most this
/// late, without a helper thread left blocked on stdin.
const PROMPT_POLL: Duration = Duration::from_millis(50);

/// Standard input nonblocking until it drops, so the reviewer prompt can
/// wait for a line and still answer cancellation: each read either takes
/// a buffered or freshly typed line at once, reports EOF, or says it
/// would block, and the prompt polls the terminal between tries. The
/// saved flags come back on every way out.
struct NonblockingStdin {
    fd: OwnedFd,
    saved: OFlags,
}

impl NonblockingStdin {
    /// `fd` nonblocking until the guard drops: the terminal the prompt
    /// reads, or any fd a test drives, such as a PTY slave.
    fn open(fd: BorrowedFd<'_>) -> io::Result<Self> {
        let fd = fd.try_clone_to_owned()?;
        let saved = fcntl_getfl(&fd).map_err(io::Error::from)?;
        fcntl_setfl(&fd, saved.union(OFlags::NONBLOCK)).map_err(io::Error::from)?;
        Ok(Self { fd, saved })
    }
}

impl Drop for NonblockingStdin {
    fn drop(&mut self) {
        fcntl_setfl(&self.fd, self.saved).unwrap_or(());
    }
}

/// One poll slice inside [`wait_ready`]: short enough that the latch
/// recheck stays prompt on the process clock, long enough that a fake
/// clock reaches the budget in a few advances.
const POLL_SLICE: Duration = Duration::from_millis(5);

/// Waits for terminal input until [`PROMPT_POLL`] passes on `clock`: the
/// prompt's recheck point for the cancellation latch. Polls `fd` in short
/// slices without blocking, sleeping each slice on the login's injected
/// clock, so a test drives the wait with its fake clock instead of
/// reading the process one. Any event ends the wait early: input, a
/// hangup or an error all return to the latch check, and only a wait
/// failure of its own surfaces.
fn wait_ready(fd: &impl AsFd, clock: &Arc<dyn Clock>) -> io::Result<()> {
    let start = clock.now();
    loop {
        let mut waiting = [PollFd::new(fd, PollFlags::IN)];
        match poll(
            &mut waiting,
            Some(&Timespec::try_from(Duration::ZERO).unwrap_or_default()),
        ) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(e) => return Err(io::Error::from(e)),
        }
        let ready = waiting
            .first()
            .is_some_and(|polled| !polled.revents().is_empty());
        if ready || clock.now().saturating_duration_since(start) >= PROMPT_POLL {
            return Ok(());
        }
        clock.sleep(POLL_SLICE);
    }
}

/// One cancellable wait slice for a blocked terminal write: parks `clock`
/// until `until`, waiting on `term` for real while parked, so a test
/// drives the wait with its fake clock instead of reading the process one.
/// An `OUT` event ends the slice early; only a wait failure of its own
/// surfaces.
fn wait_writable(term: BorrowedFd<'_>, until: Instant, clock: &Arc<dyn Clock>) -> io::Result<()> {
    let mut outcome = Ok(());
    clock.wait_until(Some(until), &mut |bound| {
        let wait = bound.or(Some(POLL_SLICE));
        let spec = wait.map(|wait| Timespec {
            tv_sec: wait.as_secs().min(i64::MAX as u64).cast_signed(),
            tv_nsec: wait.subsec_nanos() as _,
        });
        let mut waiting = [PollFd::new(&term, PollFlags::OUT)];
        match poll(&mut waiting, spec.as_ref()) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(e) => outcome = Err(io::Error::from(e)),
        }
    });
    outcome
}

/// Writes `buf` to `err` and flushes, waiting through `WouldBlock` in
/// [`POLL_SLICE`] slices until the terminal takes every byte: partial
/// writes continue in byte order, and the latch is rechecked after every
/// slice, so cancellation lands within [`PROMPT_POLL`] even mid-write.
/// Returns true when cancellation interrupts the write, leaving partial
/// text behind; any other write error surfaces at once, exactly as the
/// blocking writes did.
fn write_all_wait(
    err: &mut dyn Write,
    term: BorrowedFd<'_>,
    buf: &[u8],
    stopped: &dyn Fn() -> bool,
    clock: &Arc<dyn Clock>,
) -> io::Result<bool> {
    let mut written = 0;
    while written < buf.len() {
        if stopped() {
            return Ok(true);
        }
        match err.write(buf.get(written..).unwrap_or_default()) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write the whole prompt",
                ));
            }
            Ok(n) => written += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                wait_writable(term, clock.now() + POLL_SLICE, clock)?;
            }
            Err(e) => return Err(e),
        }
    }
    loop {
        if stopped() {
            return Ok(true);
        }
        match err.flush() {
            Ok(()) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                wait_writable(term, clock.now() + POLL_SLICE, clock)?;
            }
            Err(e) => return Err(e),
        }
    }
}

/// What the terminal prompt answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pick {
    /// A listed ID, or the kept preselection on Enter.
    Chosen(String),
    /// EOF, cancellation, or an empty list: save nothing.
    Cancelled,
}

/// Asks for one of `choices` on the terminal: the numbered list with the
/// saved row marked, then one line per answer. An exact name wins over a
/// number, so a numeric model ID still chooses itself; a number out of
/// range, zero, an overflow, an unknown name and (with nothing preselected)
/// a blank line each print one line naming the problem and ask again,
/// until a listed choice, cancellation or EOF. `stopped` is the login's
/// cancellation scope, checked before every read. When `terminal` holds,
/// `input` is the process stdin, and the prompt reads it stoppably:
/// `signal-hook` installs `SA_RESTART`, so a plain blocking read would
/// keep waiting through a SIGINT without ever checking the latch. The
/// prompt instead reads stdin nonblocking and polls the terminal between
/// tries, on this thread alone: no helper stays blocked on stdin, and the
/// flags (like the echo, which stays on) are restored on every return.
/// Never fabricates or saves a model: choosing is the caller's, after the
/// store. When `terminal` holds, `term` is the descriptor made nonblocking
/// and polled for reads and writes; otherwise it is ignored.
#[allow(clippy::too_many_arguments, reason = "one per input the prompt reads")]
pub(crate) fn prompt_choice(
    name: &str,
    choices: &ReviewerModels,
    input: &mut dyn BufRead,
    err: &mut dyn Write,
    stopped: &dyn Fn() -> bool,
    terminal: bool,
    clock: &Arc<dyn Clock>,
    term: BorrowedFd<'_>,
) -> io::Result<Pick> {
    if choices.models.is_empty() {
        return Ok(Pick::Cancelled);
    }
    // The saved or package choice stays a row, recommended or not.
    let keep = choices.selected.as_deref();
    let mut list = ModelList::new(
        vec![choices.models.clone()],
        |id| choices.recommended.iter().any(|listed| listed == id),
        keep,
    );
    writeln!(err, "Reviewer for {name}:")?;
    let mark = if choices.saved {
        " (saved)"
    } else {
        " (default)"
    };
    write!(err, "{}", rows_text(&list, keep, mark))?;
    if let Some(keep) = choices.selected.as_deref()
        && !choices.models.iter().any(|model| model == keep)
    {
        writeln!(
            err,
            "{} reviewer `{keep}` is not listed; Enter keeps it.",
            if choices.saved { "Saved" } else { "Default" }
        )?;
    }
    // Nonblocking for the stoppable terminal read below; restored when
    // the prompt returns, however it returns. A pipe keeps blocking.
    let _nonblocking = terminal.then(|| NonblockingStdin::open(term)).transpose()?;
    loop {
        if stopped() {
            return Ok(Pick::Cancelled);
        }
        let cancelled = if terminal {
            write_all_wait(err, term, b"Reviewer, by number or name: ", stopped, clock)?
        } else {
            write!(err, "Reviewer, by number or name: ")?;
            err.flush()?;
            false
        };
        if cancelled {
            return Ok(Pick::Cancelled);
        }
        let mut line = String::new();
        if terminal {
            // Stoppable: a buffered or freshly typed line lands at once
            // and EOF ends the read, while a would-block waits on the
            // terminal until the latch or more input. A partial line
            // without its newline reads on: EOF follows it. The latch
            // is checked on every pass, including the waits: a `continue`
            // below must never skip it.
            loop {
                if stopped() {
                    return Ok(Pick::Cancelled);
                }
                let at_end = match input.read_line(&mut line) {
                    Ok(0) => true,
                    Ok(_) => line.ends_with('\n'),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        wait_ready(&term, clock)?;
                        continue;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                };
                if stopped() {
                    return Ok(Pick::Cancelled);
                }
                if at_end {
                    break;
                }
            }
            if line.is_empty() {
                return Ok(Pick::Cancelled);
            }
        } else if input.read_line(&mut line)? == 0 {
            return Ok(Pick::Cancelled);
        }
        if stopped() {
            return Ok(Pick::Cancelled);
        }
        let answer = line.trim();
        if answer.is_empty() {
            if let Some(keep) = choices.selected.as_deref() {
                return Ok(Pick::Chosen(keep.to_owned()));
            }
            let cancelled = if terminal {
                write_all_wait(
                    err,
                    term,
                    b"No reviewer is selected; choose a number or name.\n",
                    stopped,
                    clock,
                )?
            } else {
                writeln!(err, "No reviewer is selected; choose a number or name.")?;
                false
            };
            if cancelled {
                return Ok(Pick::Cancelled);
            }
            continue;
        }
        let retry = match list.answer(answer) {
            Answer::Picked(pick) => return Ok(Pick::Chosen(pick)),
            // `Other…` or typed text narrowed the rows: show them again.
            Answer::Listed => rows_text(&list, keep, mark),
            Answer::Unknown => {
                format!("`{answer}` is not a listed reviewer; choose a number or name.\n")
            }
        };
        let cancelled = if terminal {
            write_all_wait(err, term, retry.as_bytes(), stopped, clock)?
        } else {
            write!(err, "{retry}")?;
            false
        };
        if cancelled {
            return Ok(Pick::Cancelled);
        }
    }
}

/// The prompt's numbered rows, one per line, with `mark` on the
/// preselected one.
fn rows_text(list: &ModelList, selected: Option<&str>, mark: &str) -> String {
    list.rows()
        .enumerate()
        .map(|(index, row)| {
            let mark = if selected == Some(row) { mark } else { "" };
            format!("  {}) {row}{mark}\n", index + 1)
        })
        .collect()
}

#[cfg(test)]
#[path = "reviewer_tests.rs"]
mod tests;
