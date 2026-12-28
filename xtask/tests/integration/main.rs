//! Build-tool integration tests, sharing the child-process and Git helpers.

#[allow(
    clippy::unwrap_used,
    reason = "shared test helpers fail the test when a fixture cannot be built"
)]
#[path = "../common/mod.rs"]
mod common;

mod bench_report;
mod cache_prune;
mod cli;
mod models_dev;
mod narrating_comments;
mod release_size;
mod site;
mod stored_results;
