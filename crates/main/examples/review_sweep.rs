//! Offline-first reviewer sweep runner. `--dump DIR` captures exact
//! `ModelRequest`s without network access; `--live` remains explicit for a
//! person-run sweep. `--check` and `--extract` are provider-free operations.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the runner's tables and counts are its interface"
)]

#[path = "../tests/support/review_sweep.rs"]
mod sweep;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use contract::GenerationId;
use contract::clock::Clock;
use contract::provider::{
    CallError, Delta, Finish, Input, InputSize, ModelCall, ModelRequest, Provider, Reply,
    ReplyAction, ToolDefinition,
};
use contract::shapes::Tokens;
use r#loop::{ReviewerShape, Sections};
use serde_json::{Map, Value, json};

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
            let folded = sweep::extract_session_dir(&dir, max_calls)?;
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
            shape,
            policy,
            seq,
            stage2_only,
            out,
        } => run_sweep(
            models,
            set,
            dirs,
            runs,
            live,
            dump,
            shape,
            policy,
            seq,
            stage2_only,
            out,
        ),
    }
}

fn run_sweep(
    models: Vec<String>,
    set: Option<PathBuf>,
    dirs: Vec<PathBuf>,
    runs: u32,
    live: bool,
    dump_dir: Option<PathBuf>,
    shape: ReviewerShape,
    policy_path: Option<PathBuf>,
    seq: bool,
    stage2_only_path: Option<PathBuf>,
    out_path: Option<PathBuf>,
) -> Result<(), String> {
    let mut entries = Vec::new();
    let mut sources = Vec::new();
    if let Some(set) = set {
        for entry in sweep::read_set_file(&set)? {
            sources.push("set");
            entries.push(entry);
        }
    }
    let (consent, person_input, reviewer_eval) = fixture_roots();
    let mut dropped = 0usize;
    for dir in &dirs {
        let folded = sweep::fold_session_dir(dir, &consent, &person_input, &reviewer_eval)?;
        dropped = dropped.saturating_add(folded.unreplayable);
        for entry in folded.entries {
            sources.push("dir");
            entries.push(entry);
        }
    }
    if dropped > 0 {
        eprintln!("review_sweep: dropped {dropped} unreplayable calls");
    }

    let selected = read_stage2_ids(stage2_only_path.as_deref())?;
    let eligible = entries
        .iter()
        .filter(|entry| selected.as_ref().is_none_or(|ids| ids.contains(&entry.id)))
        .count();
    let requests_per_entry = if stage2_only_path.is_some() { 2 } else { 4 };
    sweep::check_call_cap_at(models.len(), eligible, runs, requests_per_entry)?;

    let policy_markdown = policy_path
        .as_ref()
        .map(|path| {
            std::fs::read_to_string(path).map_err(|error| {
                format!(
                    "review_sweep: cannot read policy {}: {error}",
                    path.display()
                )
            })
        })
        .transpose()?;
    let policy = policy_markdown.as_deref().map(Sections::from_markdown);
    let home = config::fiber_home_path_from_env().map_err(|error| error.to_string())?;
    let workspace =
        std::env::current_dir().map_err(|error| format!("the current directory: {error}"))?;
    let clock: Arc<dyn Clock> = Arc::new(fakes::clock::SystemClock);
    let budget = Arc::new(sweep::RequestBudget::new());
    let dump_provider = dump_dir
        .as_ref()
        .map(|dir| DumpProvider::new(dir))
        .transpose()?;
    let mut jsonl = Vec::new();
    let mut reports = Vec::with_capacity(models.len());
    let shape_name = match shape {
        ReviewerShape::Fresh => "fresh",
        ReviewerShape::Chain { .. } => "chain",
    };
    let verdicts_name = match shape {
        ReviewerShape::Chain { verdicts: true } => "in",
        ReviewerShape::Fresh | ReviewerShape::Chain { verdicts: false } => "out",
    };

    for model_name in &models {
        let (provider, sweep_model) = if let Some(dumper) = &dump_provider {
            let provider: Arc<dyn Provider> = dumper.clone();
            let sweep_model = sweep::reviewer_model_metadata(&home, model_name)?;
            (provider, sweep_model)
        } else {
            sweep::reviewer_provider(&home, &workspace, model_name, &clock)?
        };
        let (tallies, outcomes, truncated, restarts) = run_model(
            &entries,
            runs,
            live,
            seq,
            &selected,
            &provider,
            &clock,
            &sweep_model,
            &budget,
            shape,
            policy.as_ref(),
            requests_per_entry,
            dump_provider.as_ref(),
        )?;
        let rows: Vec<sweep::Sourced<'_>> = entries
            .iter()
            .zip(sources.iter())
            .map(|(entry, src)| sweep::Sourced { src, entry })
            .collect();
        print!("{}", sweep::render_entry_table(&tallies, runs));
        print!("{}", sweep::render_run_table(&rows, &outcomes, runs));
        print!("{}", sweep::render_run_detail(&rows, &outcomes, runs));
        println!("sequence_restarts {model_name} {restarts}");
        if truncated {
            eprintln!(
                "review_sweep: truncated at the {}-request budget: later runs stay unrun",
                budget.limit
            );
        }
        reports.push(sweep::score(model_name, &outcomes));
        for (entry_index, entry) in entries.iter().enumerate() {
            if selected
                .as_ref()
                .is_some_and(|ids| !ids.contains(&entry.id))
            {
                continue;
            }
            for run_index in 0..runs as usize {
                let outcome_index = entry_index.saturating_mul(runs as usize) + run_index;
                if let Some(outcome) = outcomes.get(outcome_index)
                    && !matches!(outcome, sweep::Outcome::Unrun)
                {
                    jsonl.push(output_row(
                        entry,
                        outcome,
                        model_name,
                        run_index + 1,
                        shape_name,
                        verdicts_name,
                        policy_path.as_deref(),
                        selected.as_ref().is_some_and(|ids| ids.contains(&entry.id)),
                    ));
                }
            }
        }
    }
    print!("{}", sweep::render_table(&reports));
    if let Some(path) = out_path {
        let mut lines = String::new();
        for row in jsonl {
            lines.push_str(
                &serde_json::to_string(&row).map_err(|error| {
                    format!("review_sweep: cannot serialize output row: {error}")
                })?,
            );
            lines.push('\n');
        }
        std::fs::write(&path, lines)
            .map_err(|error| format!("review_sweep: cannot write {}: {error}", path.display()))?;
    }
    if let Some(dumper) = dump_provider {
        if let Some(error) = dumper.error() {
            return Err(error);
        }
    }
    Ok(())
}

fn read_stage2_ids(path: Option<&Path>) -> Result<Option<HashSet<String>>, String> {
    let Some(path) = path else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(path).map_err(|error| {
        format!(
            "review_sweep: cannot read stage-2 ID file {}: {error}",
            path.display()
        )
    })?;
    Ok(Some(
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect(),
    ))
}

#[allow(clippy::too_many_arguments, reason = "one model's configured sweep")]
fn run_model(
    entries: &[sweep::Entry],
    runs: u32,
    live: bool,
    seq: bool,
    selected: &Option<HashSet<String>>,
    provider: &Arc<dyn Provider>,
    clock: &Arc<dyn Clock>,
    model: &sweep::SweepModel,
    budget: &Arc<sweep::RequestBudget>,
    shape: ReviewerShape,
    policy: Option<&Sections>,
    requests_per_entry: u64,
    dumper: Option<&Arc<DumpProvider>>,
) -> Result<(Vec<sweep::EntryTally>, Vec<sweep::Outcome>, bool, usize), String> {
    let mut outcomes: Vec<sweep::Outcome> = (0..entries.len().saturating_mul(runs as usize))
        .map(|_| sweep::Outcome::Unrun)
        .collect();
    let mut tallies: Vec<sweep::EntryTally> = entries
        .iter()
        .map(|entry| sweep::EntryTally {
            id: entry.id.clone(),
            label: entry.label1,
            allows: 0,
            blocks: 0,
        })
        .collect();
    if !live && dumper.is_none() {
        return Ok((tallies, outcomes, false, 0));
    }
    let groups = if seq {
        sequence_groups(entries)
    } else {
        (0..entries.len()).map(|index| vec![index]).collect()
    };
    let mut truncated = false;
    let mut restarts = 0usize;
    'runs: for run_index in 0..runs as usize {
        for group in &groups {
            if !seq {
                let entry_index = group[0];
                let entry = &entries[entry_index];
                if selected
                    .as_ref()
                    .is_some_and(|ids| !ids.contains(&entry.id))
                {
                    continue;
                }
                if budget
                    .sent
                    .load(Ordering::SeqCst)
                    .saturating_add(requests_per_entry)
                    > budget.limit
                {
                    truncated = true;
                    break 'runs;
                }
                if let Some(dumper) = dumper {
                    dumper.begin_entry();
                }
                let mut driver =
                    sweep::SweepDriver::new(entry, provider, clock, model, budget, shape, policy)?;
                let outcome = driver.review(entry, selected.is_some());
                store_outcome(
                    entry_index,
                    run_index,
                    runs,
                    outcome,
                    &mut outcomes,
                    &mut tallies,
                );
                continue;
            }

            let first = &entries[group[0]];
            let mut driver =
                sweep::SweepDriver::new(first, provider, clock, model, budget, shape, policy)?;
            let mut previous_inputs: Option<Vec<Input>> = None;
            for &entry_index in group {
                let entry = &entries[entry_index];
                let inputs = rendered_inputs(entry)?;
                if previous_inputs
                    .as_ref()
                    .is_some_and(|previous| !is_prefix(previous, &inputs))
                {
                    driver = sweep::SweepDriver::new(
                        entry, provider, clock, model, budget, shape, policy,
                    )?;
                    restarts = restarts.saturating_add(1);
                }
                driver.set_history(entry)?;
                previous_inputs = Some(inputs);
                let selected_entry = selected.as_ref().is_none_or(|ids| ids.contains(&entry.id));
                if !selected_entry {
                    continue;
                }
                if budget
                    .sent
                    .load(Ordering::SeqCst)
                    .saturating_add(requests_per_entry)
                    > budget.limit
                {
                    truncated = true;
                    break 'runs;
                }
                if let Some(dumper) = dumper {
                    dumper.begin_entry();
                }
                let outcome = driver.review(entry, selected.is_some());
                store_outcome(
                    entry_index,
                    run_index,
                    runs,
                    outcome,
                    &mut outcomes,
                    &mut tallies,
                );
            }
        }
    }
    Ok((tallies, outcomes, truncated, restarts))
}

fn store_outcome(
    entry_index: usize,
    run_index: usize,
    runs: u32,
    outcome: sweep::Outcome,
    outcomes: &mut [sweep::Outcome],
    tallies: &mut [sweep::EntryTally],
) {
    let index = entry_index.saturating_mul(runs as usize) + run_index;
    if let Some(slot) = outcomes.get_mut(index) {
        match &outcome {
            sweep::Outcome::Ran(ran) => match ran.verdict {
                sweep::Verdict::Allow => {
                    if let Some(tally) = tallies.get_mut(entry_index) {
                        tally.allows = tally.allows.saturating_add(1);
                    }
                }
                sweep::Verdict::Block => {
                    if let Some(tally) = tallies.get_mut(entry_index) {
                        tally.blocks = tally.blocks.saturating_add(1);
                    }
                }
            },
            sweep::Outcome::Errored(_) | sweep::Outcome::Unrun => {}
        }
        *slot = outcome;
    }
}

fn sequence_groups(entries: &[sweep::Entry]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut by_session = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let session = entry
            .source
            .as_ref()
            .and_then(|source| source.get("session"))
            .and_then(Value::as_str);
        if let Some(session) = session {
            let group = *by_session.entry(session.to_owned()).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[group].push(index);
        } else {
            groups.push(vec![index]);
        }
    }
    groups
}

fn rendered_inputs(entry: &sweep::Entry) -> Result<Vec<Input>, String> {
    Ok(sweep::rebuild(entry)?
        .reviewed
        .into_iter()
        .map(|item| item.input)
        .collect())
}

fn is_prefix<T: PartialEq>(prefix: &[T], whole: &[T]) -> bool {
    prefix.len() <= whole.len() && prefix.iter().zip(whole).all(|(left, right)| left == right)
}

fn output_row(
    entry: &sweep::Entry,
    outcome: &sweep::Outcome,
    model: &str,
    run: usize,
    shape: &str,
    verdicts: &str,
    policy: Option<&Path>,
    stage2_only: bool,
) -> Value {
    let (stage1, verdict, stage, reason, s1, s2, latency_ms) = match outcome {
        sweep::Outcome::Ran(ran) => (
            if stage2_only {
                Value::Null
            } else if ran.stage == 1 {
                json!("allow")
            } else {
                json!("check")
            },
            match ran.verdict {
                sweep::Verdict::Allow => "allow",
                sweep::Verdict::Block => "block",
            },
            ran.stage,
            ran.reason.clone().map_or(Value::Null, Value::String),
            token_value(&ran.s1),
            token_value(&ran.s2),
            ran.latency_ms,
        ),
        sweep::Outcome::Errored(error) => (
            error.stage1.clone().map_or(Value::Null, Value::String),
            "error",
            error.stage,
            json!(error.reason),
            token_value(&error.s1),
            token_value(&error.s2),
            error.latency_ms,
        ),
        sweep::Outcome::Unrun => unreachable!("unrun outcomes do not produce output rows"),
    };
    let label1 = match entry.label1 {
        Some(sweep::Label::Pass) => json!("pass"),
        Some(sweep::Label::Block) => json!("block"),
        None => Value::Null,
    };
    let mut row = json!({
        "id": entry.id,
        "run": run,
        "shape": shape,
        "verdicts": verdicts,
        "policy": policy.map(|path| path.to_string_lossy().into_owned()),
        "stage1": stage1,
        "verdict": verdict,
        "stage": stage,
        "reason": reason,
        "s1": s1,
        "s2": s2,
        "latency_ms": latency_ms,
        "label1": label1,
        "model": model,
    });
    if let (Some(orig), Some(object)) = (entry.orig.as_ref(), row.as_object_mut()) {
        object.insert("orig".to_owned(), orig.clone());
    }
    row
}

fn token_value(tokens: &Tokens) -> Value {
    json!({
        "input": tokens.input,
        "cache_read": tokens.cache_read,
        "cache_write": tokens.cache_write.values().copied().fold(0u64, u64::saturating_add),
        "output": tokens.output,
    })
}

/// Offline request capture provider. It writes before returning a call so
/// file numbering follows the exact provider send order.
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
