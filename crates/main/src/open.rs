//! `fiber resume` and `fiber continue`: open a session in the terminal
//! (`docs/invocation.md`, "Commands and flags").

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use contract::SessionId;
use contract::shapes::Failure;

/// Whether the terminal refuses on `stdin_tty` and `stdout_tty`: without
/// a tty on both it is a usage error naming `fiber ask`, and nothing is
/// written to stdout.
pub(crate) fn tty_refusal(stdin_tty: bool, stdout_tty: bool) -> Option<&'static str> {
    if stdin_tty && stdout_tty {
        None
    } else {
        Some(
            "The terminal needs a tty; run `fiber ask \"<prompt>\"`. Run `fiber --help` for usage.",
        )
    }
}

/// Refuses without a tty on standard input and output, before anything is
/// read or started: `Some(2)` after printing the sentence on stderr.
#[allow(
    clippy::print_stderr,
    reason = "prints the usage sentence (docs/code-quality.md, \"Lints\")"
)]
pub(crate) fn needs_tty() -> Option<i32> {
    match tty_refusal(
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
    ) {
        None => None,
        Some(sentence) => {
            eprintln!("fiber: {sentence}");
            Some(2)
        }
    }
}

/// `fiber resume`: with an id, the session it names on one hub; with
/// none, home at that hub's session list. The tty is checked first, then
/// the hub, then the selector: an unknown hub or a missing token fails
/// before the terminal starts and starts no hub. A local target resolves
/// the selector in this project's log as before; a listed one resolves it
/// against the hub's `sessions` answer across every project. `credential`
/// is `--credential`'s label, carried on the opening subscribe so the
/// session starts or switches to it
/// (`docs/model-routing.md`, "Which credential a session uses").
pub(crate) fn resume(
    selector: Option<String>,
    credential: Option<String>,
    hub: Option<String>,
    process: &crate::startup::Process,
) -> i32 {
    if let Some(code) = needs_tty() {
        return code;
    }
    let target = match target(hub.as_deref(), Vec::new()) {
        Ok(target) => target,
        Err(e) => return crate::fail(e),
    };
    let Some(selector) = selector else {
        return crate::terminal(process, target, tui::OpenAt::List, None, Vec::new());
    };
    let home = match crate::startup::startup_home() {
        Ok(home) => home,
        Err(e) => return crate::fail(e),
    };
    let clock = process.clock.as_ref();
    let mut local = || {
        let workspace = crate::startup::startup_workspace()?;
        let project = worktree::project(&workspace);
        let in_project = in_project(&project, &worktree::project);
        resolve_project_sessions(&home, &project, &selector, &in_project)
    };
    let mut listed = |name: &str| {
        let mut connect = || crate::connect_hub(&home, &target, &process.exe, clock);
        ::cli::resolve_listed(&selector, name, &mut connect).map_err(Failure::from)
    };
    let id = match route(&target, &mut local, &mut listed) {
        Ok(id) => id,
        Err(e) => return crate::fail(e),
    };
    log::crash::attach(&id);
    crate::terminal(
        process,
        target,
        tui::OpenAt::Session(id, credential),
        None,
        Vec::new(),
    )
}

/// `fiber continue [--hub <name>]`: the session used most recently in
/// this project, or on a listed hub the session whose log was last
/// written across every project. The tty is checked first, then the hub:
/// an unknown hub fails before the terminal starts and starts no hub. A
/// local target resolves the selector in this project's log as before; a
/// listed one resolves it against the hub's `sessions` answer with
/// `active: true`. With no session it is a usage error naming `fiber`,
/// and the terminal never starts.
pub(crate) fn continue_latest(process: &crate::startup::Process, hub: Option<String>) -> i32 {
    if let Some(code) = needs_tty() {
        return code;
    }
    let target = match target(hub.as_deref(), Vec::new()) {
        Ok(target) => target,
        Err(e) => return crate::fail(e),
    };
    let home = match crate::startup::startup_home() {
        Ok(home) => home,
        Err(e) => return crate::fail(e),
    };
    let clock = process.clock.as_ref();
    let mut local = || {
        let workspace = crate::startup::startup_workspace()?;
        let project = worktree::project(&workspace);
        let in_project = in_project(&project, &worktree::project);
        select_latest_project(&home, &project, &in_project)
    };
    let mut listed = |name: &str| {
        let mut connect = || crate::connect_hub(&home, &target, &process.exe, clock);
        listed_latest(name, &mut connect)
    };
    let id = match route(&target, &mut local, &mut listed) {
        Ok(id) => id,
        Err(e) => return crate::fail(e),
    };
    log::crash::attach(&id);
    crate::terminal(
        process,
        target,
        tui::OpenAt::Session(id, None),
        None,
        Vec::new(),
    )
}

/// The session `continue --hub <name>` opens: the hub's latest entry
/// across every project, or the usage error naming `fiber` when the
/// answer names no eligible entry.
fn listed_latest(
    name: &str,
    connect: &mut dyn FnMut() -> Result<doors::hub::Hub, doors::Error>,
) -> Result<SessionId, Failure> {
    match ::cli::latest_listed(connect) {
        Ok(Some(id)) => Ok(id),
        Ok(None) => Err(doors::failure(
            contract::ErrorCode::Usage,
            format!(
                "No session on hub `{name}` to continue; run `fiber` to start one. Run `fiber --help` for usage."
            ),
        )),
        Err(error) => Err(Failure::from(error)),
    }
}

/// `fiber` with no arguments on one hub: the tty, then the target, then
/// the terminal. A listed target opens home on that hub; without a flag
/// or a default the local hub opens the launch directory as before.
pub(crate) fn home(
    process: &crate::startup::Process,
    hub: Option<String>,
    model: Option<String>,
    overrides: Vec<String>,
) -> i32 {
    if let Some(code) = needs_tty() {
        return code;
    }
    let target = match target(
        hub.as_deref(),
        crate::per_run(model.clone(), overrides.clone()),
    ) {
        Ok(target) => target,
        Err(e) => return crate::fail(e),
    };
    crate::terminal(process, target, tui::OpenAt::Home, model, overrides)
}

/// The per-run layer entries that select a hub: one whose dotted key's
/// first segment is `hub` or `hubs` exactly, so `hub.default` and
/// `hubs."box".address` ride while `hubbub`, `hub_x` and `a.hub` stay
/// with the terminal run. A key the path parser refuses rides nowhere,
/// and an entry with no `=` names no key.
pub(crate) fn hub_entries(layer: Vec<String>) -> Vec<String> {
    layer
        .into_iter()
        .filter(|entry| {
            entry
                .split_once('=')
                .and_then(|(key, _)| config::path::parse(key))
                .is_some_and(|segments| {
                    matches!(segments.first().map(String::as_str), Some("hub" | "hubs"))
                })
        })
        .collect()
}

/// The hub one client command talks to: `--hub` wins, else the
/// `hub.default` the run's layer carries, else the local hub. The layer
/// is the run's own, so `-c hub.default=box` reads like `--hub box` for
/// one run, while an unrelated bad `-c` never reaches the terminal's
/// own load.
pub(crate) fn target(
    named: Option<&str>,
    layer: Vec<String>,
) -> Result<doors::hub::Target, Failure> {
    let (home, workspace) = crate::startup::startup()?;
    target_in(&home, &workspace, named, layer)
}

/// `target` with its directories passed in, so tests run without process
/// state: Fiber home's files and the launch directory's repository file
/// load as the process would read them.
fn target_in(
    home: &Path,
    workspace: &Path,
    named: Option<&str>,
    layer: Vec<String>,
) -> Result<doors::hub::Target, Failure> {
    let project = config::ProjectKey::new(log::project_key(&worktree::project(workspace)))
        .map_err(|e| crate::failed(e.code(), e))?;
    let config = config::Config::load(config::Sources {
        home: home.to_path_buf(),
        workspace: workspace.to_path_buf(),
        project,
        overrides: hub_entries(layer),
    })
    .map_err(|e| crate::failed(e.code(), e))?;
    doors::hub::target(&config, home, named).map_err(|e| crate::failed(e.code(), e))
}

/// Picks the session `resume` opens: the project's own log for a local
/// target, the hub's `sessions` answer for a listed one. Only the taken
/// side runs, so a listed hub never reads the local log and a local
/// resume never connects.
pub(crate) fn route(
    target: &doors::hub::Target,
    local: &mut dyn FnMut() -> Result<SessionId, Failure>,
    listed: &mut dyn FnMut(&str) -> Result<SessionId, Failure>,
) -> Result<SessionId, Failure> {
    match target {
        doors::hub::Target::Local => local(),
        doors::hub::Target::Listed { name, .. } => listed(name),
    }
}

/// One configuration notice as the terminal prints it on a listed hub:
/// the client's file owns no session startup notice, so each of the
/// client's own notices prints once to stderr before the terminal takes
/// the screen.
pub(crate) fn notice_lines(notices: &[contract::events::Notice]) -> Vec<String> {
    notices
        .iter()
        .map(|notice| format!("fiber: {}", notice.message))
        .collect()
}

/// The timestamp one session sorts by: its last line's timestamp, else its
/// opening timestamp, paired with the id.
fn session_ts(sessions: &Path, id: SessionId) -> Option<(u64, SessionId)> {
    let dir = log::SessionDir::new(sessions, &id);
    log::activity_ts(dir.path()).map(|ts| (ts, id))
}

/// The session `continue` opens in `sessions`: the most recent one, or a
/// usage error naming `fiber` when there is none.
fn select_latest_project(
    home: &Path,
    project: &Path,
    in_project: &dyn Fn(&str) -> bool,
) -> Result<SessionId, Failure> {
    let [legacy, keyed] = log::candidate_sessions_dirs(home, project);
    let latest = log::most_recent(&legacy, in_project).and_then(|id| session_ts(&legacy, id));
    let keyed_latest = log::most_recent(&keyed, &|_| true).and_then(|id| session_ts(&keyed, id));
    let latest = latest.into_iter().chain(keyed_latest).max();
    match latest {
        Some((_, id)) => Ok(id),
        None => Err(doors::failure(
            contract::ErrorCode::Usage,
            "No session in this project to continue; run `fiber` to start one. Run `fiber --help` for usage.",
        )),
    }
}

/// Resolves a selector in the running identity's legacy and keyed
/// directories, in that order, without scanning unrelated projects.
pub(crate) fn resolve_project_sessions(
    home: &Path,
    project: &Path,
    selector: &str,
    in_project: &dyn Fn(&str) -> bool,
) -> Result<SessionId, Failure> {
    find_project_sessions(home, project, selector, in_project).map_err(|error| {
        let error = log::explain_missing(home, project, selector, in_project, error);
        crate::failed(error.code(), error)
    })
}

/// [`resolve_project_sessions`] with the log's own error, for a caller
/// that acts on a delegate.
pub(crate) fn find_project_sessions(
    home: &Path,
    project: &Path,
    selector: &str,
    in_project: &dyn Fn(&str) -> bool,
) -> Result<SessionId, log::Error> {
    let [legacy, keyed] = log::candidate_sessions_dirs(home, project);
    let mut delegate = None;
    let mut names = BTreeSet::new();
    for result in [
        log::resolve(&legacy, selector, in_project),
        log::resolve(&keyed, selector, &|_| true),
    ] {
        match result {
            Ok(id) => {
                names.insert(id.0);
            }
            Err(log::Error::Ambiguous { matches, .. }) => names.extend(matches),
            Err(error @ log::Error::Delegate { .. }) => delegate = Some(error),
            Err(_) => {}
        }
    }
    if names.contains(selector) {
        return Ok(SessionId(selector.to_owned()));
    }
    let names: Vec<String> = names.into_iter().collect();
    match names.as_slice() {
        [id] => Ok(SessionId(id.clone())),
        [] => Err(delegate.unwrap_or_else(|| log::Error::SelectorNotFound(selector.to_owned()))),
        _ => Err(log::Error::Ambiguous {
            selector: selector.to_owned(),
            matches: names,
        }),
    }
}

/// The project test `resolve` and `most_recent` take for `project`, and
/// the launch-project check in `resume` reuses: the identity of each
/// workspace, through `identity`. Each distinct workspace runs it once,
/// so a project of many sessions in one workspace runs one `git`.
pub(crate) fn in_project<'a>(
    project: &'a Path,
    identity: &'a dyn Fn(&Path) -> PathBuf,
) -> impl Fn(&str) -> bool + 'a {
    let seen: RefCell<HashMap<String, bool>> = RefCell::new(HashMap::new());
    move |workspace: &str| {
        if let Some(accepted) = seen.borrow().get(workspace) {
            return *accepted;
        }
        let path = Path::new(workspace);
        let accepted = path
            .ancestors()
            .any(|ancestor| identity(ancestor) == project);
        seen.borrow_mut().insert(workspace.to_owned(), accepted);
        accepted
    }
}

#[cfg(test)]
#[path = "open_tests.rs"]
mod tests;
