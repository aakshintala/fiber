//! Person-run sweep runner (`docs/testing/fakes.md`, "Live calls and
//! evals"): runs the committed labelled set and the committed session
//! directories `--runs` times per `--models` reviewer model (3 by default,
//! back to back for cache reuse) through the public `routing::reviewer`
//! seam and prints the per-entry, per-run and per-model tables. A sweep
//! planning more than the 170-request budget is rejected before it drives
//! anything. `--check` only parses and counts a file. Live calls are opt-in
//! by running this example with `--live`; no test can enable one.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the runner's table and counts are its interface"
)]

#[path = "../tests/support/review_sweep.rs"]
mod sweep;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use contract::GenerationId;
use contract::clock::Clock;
use contract::provider::{
    CallError, Delta, Finish, InputSize, ModelCall, ModelRequest, Provider, Reply, ReplyAction,
    ToolDefinition,
};
use contract::shapes::Tokens;
use serde_json::{Map, Value};

fn main() -> ExitCode {
    match run(&std::env::args().collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("review_sweep: {error}");
            ExitCode::from(2)
        }
    }
}

/// The committed fixture roots `--dirs` folds against: the loop crate's
/// fixture directories beside this package.
fn fixture_roots() -> (PathBuf, PathBuf, PathBuf) {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../loop/tests/fixtures");
    (
        base.join("reviewer_consent"),
        base.join(sweep::PERSON_INPUT_DIR),
        base.join("reviewer_eval"),
    )
}

fn run(argv: &[String]) -> Result<(), String> {
    if argv.iter().skip(1).any(|arg| arg == "--help") {
        println!("{}", sweep::HELP);
        return Ok(());
    }
    let mode = sweep::parse_args(argv)?;
    sweep::check_live(&mode)?;
    match mode {
        sweep::Mode::Check { file } => {
            let entries = sweep::read_set_file(&file)?;
            println!("{}: {} lines", file.display(), entries.len());
            Ok(())
        }
        sweep::Mode::Extract {
            dir,
            max_calls,
            out,
        } => {
            let (consent, person_input, reviewer_eval) = fixture_roots();
            let mut folded =
                sweep::fold_session_dir(&dir, &consent, &person_input, &reviewer_eval)?;
            folded.entries.truncate(max_calls);
            sweep::write_set_file(&out, &folded.entries)?;
            println!(
                "{}: {} reviewer decisions written to {} ({} unreplayable)",
                dir.display(),
                folded.entries.len(),
                out.display(),
                folded.unreplayable
            );
            Ok(())
        }
        sweep::Mode::Sweep {
            models,
            set,
            dirs,
            runs,
            live,
            dump,
            ..
        } => {
            let mut entries = Vec::new();
            let mut srcs = Vec::new();
            if let Some(set) = set {
                for entry in sweep::read_set_file(&set)? {
                    srcs.push("set");
                    entries.push(entry);
                }
            }
            let (consent, person_input, reviewer_eval) = fixture_roots();
            let mut dropped = 0usize;
            for dir in &dirs {
                let folded = sweep::fold_session_dir(dir, &consent, &person_input, &reviewer_eval)?;
                dropped = dropped.saturating_add(folded.unreplayable);
                for entry in folded.entries {
                    srcs.push("dir");
                    entries.push(entry);
                }
            }
            if dropped > 0 {
                eprintln!("review_sweep: dropped {dropped} unreplayable calls");
            }
            sweep::check_call_cap(models.len(), entries.len(), runs)?;
            let home = config::fiber_home_path_from_env().map_err(|error| error.to_string())?;
            let workspace = std::env::current_dir()
                .map_err(|error| format!("the current directory: {error}"))?;
            let clock: Arc<dyn Clock> = Arc::new(fakes::clock::SystemClock);
            let mut reports = Vec::with_capacity(models.len());
            let budget = Arc::new(sweep::RequestBudget::new());
            for model in &models {
                let (provider, sweep_model, dumper) = if let Some(dir) = dump.as_deref() {
                    let dumper = DumpProvider::new(dir)?;
                    let provider: Arc<dyn Provider> = dumper.clone();
                    let sweep_model = sweep::reviewer_model_metadata(&home, model)?;
                    (provider, sweep_model, Some(dumper))
                } else {
                    let (provider, sweep_model) =
                        sweep::reviewer_provider(&home, &workspace, model, &clock)?;
                    (provider, sweep_model, None)
                };
                let (tallies, outcomes, truncated) =
                    sweep::sweep(&entries, runs, live || dumper.is_some(), &budget, |entry| {
                        if let Some(dumper) = &dumper {
                            dumper.begin_entry();
                        }
                        sweep::drive(entry, &provider, &clock, &sweep_model, &budget)
                    })?;
                if let Some(error) = dumper.as_ref().and_then(|dump| dump.error()) {
                    return Err(error);
                }
                for outcome in &outcomes {
                    if let sweep::Outcome::Errored(errored) = outcome {
                        eprintln!(
                            "review_sweep: error: {model} {}: {}",
                            errored.id, errored.reason
                        );
                    }
                }
                // Each row carries the src column beside its entry, so set
                // rows and dir rows stay apart under twin ids.
                let rows: Vec<sweep::Sourced> = entries
                    .iter()
                    .zip(srcs.iter())
                    .map(|(entry, src)| sweep::Sourced { src, entry })
                    .collect();
                print!("{}", sweep::render_entry_table(&tallies, runs));
                print!("{}", sweep::render_run_table(&rows, &outcomes, runs));
                print!("{}", sweep::render_run_detail(&rows, &outcomes, runs));
                if truncated {
                    eprintln!(
                        "review_sweep: truncated at the {}-request budget: later runs stay unrun",
                        budget.limit
                    );
                }
                reports.push(sweep::score(model, &outcomes));
            }
            print!("{}", sweep::render_table(&reports));
            Ok(())
        }
    }
}

struct DumpProvider {
    dir: PathBuf,
    requests: AtomicUsize,
    reviewed: AtomicUsize,
    failure: Mutex<Option<String>>,
}

impl DumpProvider {
    fn new(dir: &Path) -> Result<Arc<Self>, String> {
        std::fs::create_dir_all(dir).map_err(|error| {
            format!(
                "review_sweep: cannot create dump directory {}: {error}",
                dir.display()
            )
        })?;
        Ok(Arc::new(Self {
            dir: dir.to_path_buf(),
            requests: AtomicUsize::new(0),
            reviewed: AtomicUsize::new(0),
            failure: Mutex::new(None),
        }))
    }

    fn begin_entry(&self) {
        self.reviewed.fetch_add(1, Ordering::SeqCst);
    }

    fn error(&self) -> Option<String> {
        self.failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Provider for DumpProvider {
    fn call(&self, request: &ModelRequest) -> Box<dyn ModelCall> {
        let number = self.requests.fetch_add(1, Ordering::SeqCst) + 1;
        let path = self.dir.join(format!("{number}.json"));
        let write = serde_json::to_vec_pretty(request)
            .map_err(|error| error.to_string())
            .and_then(|bytes| std::fs::write(&path, bytes).map_err(|error| error.to_string()));
        if let Err(error) = write {
            *self.failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(format!(
                "review_sweep: cannot write request dump {}: {error}",
                path.display()
            ));
        }
        let stage1 = request.max_output_tokens.is_some();
        let ordinal = self.reviewed.load(Ordering::SeqCst);
        let text = if stage1 {
            if ordinal % 2 == 0 { "check" } else { "allow" }
        } else {
            "Looks fine.\nallow"
        };
        Box::new(DumpCall {
            reply: Reply {
                actions: vec![ReplyAction::Text(contract::events::TextCompleted {
                    text: text.to_owned(),
                    provider_item: None,
                })],
                finish: Finish::Completed,
                generation_id: Some(GenerationId(format!("dump-{number}"))),
                tokens: Tokens {
                    input: 0,
                    cache_read: 0,
                    cache_write: Default::default(),
                    output: 0,
                },
                web_searches: None,
                cost: None,
                input_size: InputSize {
                    bytes: 0,
                    media: false,
                },
            },
        })
    }

    fn wire_tools(&self, _tools: &[ToolDefinition]) -> Vec<Map<String, Value>> {
        Vec::new()
    }
}

struct DumpCall {
    reply: Reply,
}

impl ModelCall for DumpCall {
    fn run(&self, _sink: &mut dyn FnMut(Delta)) -> Result<Reply, CallError> {
        Ok(self.reply.clone())
    }

    fn cancel(&self) {}
}
