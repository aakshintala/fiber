//! The model picker's install worker (`docs/tui.md`, "Swapped views"):
//! the loop starts it after the input that chose a not-installed row, and
//! its one answer arrives as `Input::Install` on the existing channel. The
//! install fetches and blocks, so it runs on its own thread; the loop
//! thread never calls it.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread;

use contract::ErrorCode;
use contract::clock::Clock;

use crate::Input;
use crate::configure::{Configure, ConfigureError};
use crate::model_picker::InstallStart;

/// Starts `start`'s install on a `tui-install` thread, posting its result.
pub(crate) fn start(start: InstallStart, clock: Arc<dyn Clock>, out: Sender<Input>) {
    start_with(start, clock, out, |builder, body| builder.spawn(body));
}

/// Starts as [`start`] does, with the thread spawn as a closure so tests
/// fail it. A thread that cannot be spawned posts the failure as the
/// result, so the row never stays installing.
pub(crate) fn start_with(
    start: InstallStart,
    clock: Arc<dyn Clock>,
    out: Sender<Input>,
    spawn: impl FnOnce(
        thread::Builder,
        Box<dyn FnOnce() + Send + 'static>,
    ) -> io::Result<thread::JoinHandle<()>>,
) {
    let InstallStart {
        provider,
        workspace,
        seam,
    } = start;
    spawn_and_report(
        spawn,
        "install",
        out,
        {
            let provider = provider.clone();
            move || seam.install_provider(&workspace, &provider, clock)
        },
        move |result| Input::Install { provider, result },
    );
}

/// Runs `work` on a `tui-install` thread and posts its result as `input`.
/// A thread that cannot be spawned posts the failure as the result, naming
/// `what` did not start.
fn spawn_and_report<T: 'static>(
    spawn: impl FnOnce(
        thread::Builder,
        Box<dyn FnOnce() + Send + 'static>,
    ) -> io::Result<thread::JoinHandle<()>>,
    what: &str,
    out: Sender<Input>,
    work: impl FnOnce() -> Result<T, ConfigureError> + Send + 'static,
    input: impl FnOnce(Result<T, ConfigureError>) -> Input + Clone + Send + 'static,
) {
    let thread_out = out.clone();
    let thread_input = input.clone();
    let spawned = spawn(
        crate::sources::builder("tui-install"),
        Box::new(move || {
            drop(thread_out.send(thread_input(work())));
        }),
    );
    if let Err(source) = spawned {
        drop(out.send(input(Err(ConfigureError {
            code: ErrorCode::IoFailed,
            message: format!("terminal: could not start the {what}: {source}"),
        }))));
    }
}

/// The hooks install offer's names query: the refused start's
/// workspace with the exact ordered per-run overrides. Runs on its own
/// thread; the answer arrives as `Input::HooksOfferNames`.
pub(crate) struct HooksQuery {
    /// The offer waiting on the names.
    pub ticket: u64,
    /// The workspace the refused start named.
    pub workspace: PathBuf,
    /// The refused start's ordered overrides, repeated keys kept.
    pub overrides: Vec<String>,
    /// The seam the query runs through.
    pub seam: Arc<dyn Configure>,
}

/// The hooks install offer's install: the existing global
/// `install_hooks` plan and commit, never `--project`. Runs on its own
/// thread; the answer arrives as `Input::HooksInstalled`.
pub(crate) struct HooksInstall {
    /// The offer waiting on the install.
    pub ticket: u64,
    /// The seam the install runs through.
    pub seam: Arc<dyn Configure>,
}

/// The hooks offer's one background job: its names query, or its
/// install once Enter commits it.
pub(crate) enum HooksJob {
    /// The refused start's blocking-hooks query.
    Query(HooksQuery),
    /// The committed global hooks install.
    Install(HooksInstall),
}

/// Starts the offer's `job` on a `tui-install` thread, posting its
/// result.
pub(crate) fn start_hooks(job: HooksJob, clock: Arc<dyn Clock>, out: Sender<Input>) {
    start_hooks_with(job, clock, out, |builder, body| builder.spawn(body));
}

/// Starts as [`start_hooks`] does, with the thread spawn as a closure
/// so tests fail it. A thread that cannot be spawned posts the failure
/// as the result, so the offer never waits with no answer.
pub(crate) fn start_hooks_with(
    job: HooksJob,
    clock: Arc<dyn Clock>,
    out: Sender<Input>,
    spawn: impl FnOnce(
        thread::Builder,
        Box<dyn FnOnce() + Send + 'static>,
    ) -> io::Result<thread::JoinHandle<()>>,
) {
    match job {
        HooksJob::Query(HooksQuery {
            ticket,
            workspace,
            overrides,
            seam,
        }) => spawn_and_report(
            spawn,
            "names query",
            out,
            move || seam.blocking_hooks(&workspace, &overrides),
            move |result| Input::HooksOfferNames { ticket, result },
        ),
        HooksJob::Install(HooksInstall { ticket, seam }) => spawn_and_report(
            spawn,
            "install",
            out,
            move || seam.install_hooks(clock),
            move |result| Input::HooksInstalled { ticket, result },
        ),
    }
}

#[cfg(test)]
#[path = "install_worker_tests.rs"]
mod tests;
