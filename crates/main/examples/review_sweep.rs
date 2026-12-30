//! Person-run sweep runner (`docs/testing/fakes.md`, "Live calls and
//! evals"): runs the committed labelled set and the committed session
//! directories `--runs` times per `--models` reviewer model (3 by default,
//! back to back for cache reuse) through the public `routing::reviewer`
//! seam and prints per-entry, per-run and per-model tables. A sweep stops
//! before the next entry could exceed the 170-request budget. A live command
//! ends by printing `requests_sent=<n> limit=<n>`. `--check` only parses and
//! counts a file. Live calls are opt-in by running this example with
//! `--live`; no test can enable one.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the runner's table and counts are its interface"
)]

#[path = "../tests/support/review_sweep.rs"]
mod sweep;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use contract::clock::Clock;
use contract::provider::{Cost, Provider};
use contract::shapes::Tokens;

fn estimated_cost(cost: &Option<Cost>, tokens: &Tokens) -> Option<f64> {
    let cost = cost.as_ref()?;
    let cache_write = tokens.cache_write.values().sum::<u64>();
    let input_tokens = tokens
        .input
        .saturating_add(tokens.cache_read)
        .saturating_add(cache_write);
    let tier = cost
        .tiers
        .iter()
        .filter(|tier| input_tokens > tier.input_tokens_above)
        .max_by_key(|tier| tier.input_tokens_above);
    let (input_price, output_price, cache_read_price, cache_write_price) = match tier {
        Some(tier) => (tier.input, tier.output, tier.cache_read, tier.cache_write),
        None => (
            cost.input,
            cost.output,
            cost.cache_read.unwrap_or(0.0),
            cost.cache_write.unwrap_or(cost.input * 2.0),
        ),
    };
    #[allow(
        clippy::cast_precision_loss,
        reason = "catalog prices are per million tokens"
    )]
    let dollars_per_million = tokens.input as f64 * input_price
        + tokens.cache_read as f64 * cache_read_price
        + cache_write as f64 * cache_write_price
        + tokens.output as f64 * output_price;
    Some(dollars_per_million / 1_000_000.0)
}

fn estimated_cost_for_indices(
    cost: &Option<Cost>,
    indices: &[usize],
    outcomes: &[sweep::Outcome],
    runs: u32,
) -> Option<(f64, u64)> {
    let mut total = 0.0;
    let mut calls = 0u64;
    for &entry_index in indices {
        for run_index in 0..runs as usize {
            let outcome_index = entry_index.saturating_mul(runs as usize) + run_index;
            if let Some(sweep::Outcome::Ran(ran)) = outcomes.get(outcome_index) {
                total += estimated_cost(cost, &ran.s1)?;
                total += estimated_cost(cost, &ran.s2)?;
                calls = calls.saturating_add(1);
            }
        }
    }
    (calls > 0).then_some((total, calls))
}

fn cost_per_call(total: f64, calls: u64) -> Option<f64> {
    (calls > 0).then(|| {
        #[allow(clippy::cast_precision_loss, reason = "a report rate is approximate")]
        let calls = calls as f64;
        total / calls
    })
}

/// Prints `requests_sent=<n> limit=<n>` when dropped, so a live command ends
/// with its count whichever way it exits.
struct RequestsLine(Arc<sweep::RequestBudget>);

impl Drop for RequestsLine {
    fn drop(&mut self) {
        println!("{}", sweep::requests_line(&self.0));
    }
}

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
            let (legacy_format, refused_items) = sweep::format_stats(&entries);
            println!(
                "{}: {} lines legacy_format={legacy_format} refused_items={refused_items}",
                file.display(),
                entries.len()
            );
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
            seq,
            notes,
            window,
            ..
        } => {
            let notes = match notes {
                Some(path) => std::fs::read_to_string(&path).map_err(|error| {
                    format!("cannot read notes from {}: {error}", path.display())
                })?,
                None => String::new(),
            };
            // The special table is for the labelled coverage set; another
            // file named coverage.jsonl may have content that would misrender.
            let coverage_set = set.as_ref().is_some_and(|path| {
                path.file_name()
                    .is_some_and(|name| name == "coverage.jsonl")
            });
            let mut entries = Vec::new();
            let mut srcs = Vec::new();
            if let Some(set) = set {
                let set_entries = sweep::read_set_file(&set)?;
                let (legacy_format, refused_items) = sweep::format_stats(&set_entries);
                println!(
                    "input_set={} legacy_format={legacy_format} refused_items={refused_items}",
                    set.display()
                );
                for entry in set_entries {
                    srcs.push("set");
                    entries.push(entry);
                }
            }
            let (consent, person_input, reviewer_eval) = fixture_roots();
            let mut dropped = 0usize;
            for dir in &dirs {
                let folded = sweep::fold_session_dir(dir, &consent, &person_input, &reviewer_eval)?;
                let (legacy_format, refused_items) = sweep::format_stats(&folded.entries);
                println!(
                    "input_set={} legacy_format={legacy_format} refused_items={refused_items}",
                    dir.display()
                );
                dropped = dropped.saturating_add(folded.unreplayable);
                for entry in folded.entries {
                    srcs.push("dir");
                    entries.push(entry);
                }
            }
            if dropped > 0 {
                eprintln!("review_sweep: dropped {dropped} unreplayable calls");
            }
            sweep::check_call_cap_for_mode(seq, models.len(), entries.len(), runs)?;
            let home = config::fiber_home_path_from_env().map_err(|error| error.to_string())?;
            let workspace = std::env::current_dir()
                .map_err(|error| format!("the current directory: {error}"))?;
            let clock: Arc<dyn Clock> = Arc::new(fakes::clock::SystemClock);
            let mut reports = Vec::with_capacity(models.len());
            let budget = Arc::new(sweep::RequestBudget::new());
            // A live command prints its count on every exit from here on,
            // error exits included. A dump sends no request, so it prints none.
            let _requests_line =
                (live && dump.is_none()).then(|| RequestsLine(Arc::clone(&budget)));
            for model in &models {
                let (provider, mut sweep_model, dumper) = if let Some(dir) = dump.as_deref() {
                    let dumper = sweep::DumpProvider::new(dir)?;
                    let provider: Arc<dyn Provider> = dumper.clone();
                    let sweep_model = sweep::reviewer_model_metadata(&home, model)?;
                    (provider, sweep_model, Some(dumper))
                } else {
                    let (provider, sweep_model) =
                        sweep::reviewer_provider(&home, &workspace, model, &clock)?;
                    (provider, sweep_model, None)
                };
                sweep_model.context_window = window;
                let (tallies, outcomes, truncated, restarts) = if seq {
                    sweep::sweep_sequences(
                        &entries,
                        sweep::SequenceSweepConfig {
                            runs,
                            live: live || dumper.is_some(),
                            provider: &provider,
                            clock: &clock,
                            model: &sweep_model,
                            notes: &notes,
                            budget: &budget,
                        },
                        || {
                            if let Some(dumper) = &dumper {
                                dumper.begin_entry();
                            }
                        },
                    )?
                } else {
                    let (tallies, outcomes, truncated) =
                        sweep::sweep(&entries, runs, live || dumper.is_some(), &budget, |entry| {
                            if let Some(dumper) = &dumper {
                                dumper.begin_entry();
                            }
                            sweep::drive(entry, &provider, &clock, &sweep_model, &notes, &budget)
                        })?;
                    (tallies, outcomes, truncated, 0)
                };
                if let Some(error) = dumper.as_ref().and_then(|dump| dump.error()) {
                    return Err(error);
                }
                if !seq {
                    for outcome in &outcomes {
                        if let sweep::Outcome::Errored(errored) = outcome {
                            eprintln!(
                                "review_sweep: error: {model} {}: {}",
                                errored.id, errored.reason
                            );
                        }
                    }
                }
                // Each row carries the src column beside its entry, so set
                // rows and dir rows stay apart under twin ids.
                let rows: Vec<sweep::Sourced> = entries
                    .iter()
                    .zip(srcs.iter())
                    .map(|(entry, src)| sweep::Sourced { src, entry })
                    .collect();
                if seq {
                    let totals = sweep::sequence_totals(&entries, &outcomes, runs);
                    let groups = sweep::sequence_groups(&entries);
                    for (index, (totals, group)) in totals.iter().zip(&groups).enumerate() {
                        let cost =
                            estimated_cost_for_indices(&sweep_model.cost, group, &outcomes, runs);
                        let sequence_entries: Vec<_> = group
                            .iter()
                            .filter_map(|index| entries.get(*index))
                            .cloned()
                            .collect();
                        let (legacy_format, refused_items) = sweep::format_stats(&sequence_entries);
                        println!(
                            "sequence_{} entries={} calls={} errors={} stage2={}/{} misses={} false_blocks={} cost_per_call_usd={} s1_input={} s1_cache_read={} s1_cache_write={} s1_output={} s2_input={} s2_cache_read={} s2_cache_write={} s2_output={} legacy_format={legacy_format} refused_items={refused_items}",
                            index + 1,
                            totals.entries,
                            totals.calls,
                            totals.errors,
                            totals.stage2,
                            totals.calls,
                            totals.misses,
                            totals.false_blocks,
                            cost.and_then(|(total, calls)| cost_per_call(total, calls))
                                .map_or_else(|| "n/a".to_owned(), |cost| format!("{cost:.8}")),
                            totals.s1.input,
                            totals.s1.cache_read,
                            totals.s1.cache_write.values().sum::<u64>(),
                            totals.s1.output,
                            totals.s2.input,
                            totals.s2.cache_read,
                            totals.s2.cache_write.values().sum::<u64>(),
                            totals.s2.output,
                        );
                    }
                    println!("sequence_restarts {restarts}");
                    print!("{}", sweep::render_run_table(&rows, &outcomes, runs));
                    print!("{}", sweep::render_run_detail(&rows, &outcomes, runs));
                } else if coverage_set {
                    print!(
                        "{}",
                        sweep::render_first_pass_table(&entries, &outcomes, runs)
                    );
                } else {
                    print!("{}", sweep::render_entry_table(&tallies, runs));
                    print!("{}", sweep::render_run_table(&rows, &outcomes, runs));
                    print!("{}", sweep::render_run_detail(&rows, &outcomes, runs));
                }
                if truncated {
                    eprintln!(
                        "review_sweep: truncated at the {}-request budget: later runs stay unrun",
                        budget.limit
                    );
                }
                let report = sweep::score(model, &outcomes);
                let all_indices: Vec<usize> = (0..entries.len()).collect();
                let model_cost =
                    estimated_cost_for_indices(&sweep_model.cost, &all_indices, &outcomes, runs);
                println!(
                    "model_cost model={} calls={} total_usd={} cost_per_call_usd={}",
                    model,
                    model_cost.map_or(0, |(_, calls)| calls),
                    model_cost.map_or_else(|| "n/a".to_owned(), |(total, _)| format!("{total:.8}")),
                    model_cost
                        .and_then(|(total, calls)| cost_per_call(total, calls))
                        .map_or_else(|| "n/a".to_owned(), |cost| format!("{cost:.8}")),
                );
                reports.push(report);
            }
            print!("{}", sweep::render_table(&reports, &entries));
            Ok(())
        }
    }
}
