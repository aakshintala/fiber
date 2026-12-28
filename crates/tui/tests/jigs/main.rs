//! Integration tests for the TUI's runnable jigs.

mod draw_jig;
mod hover_jig;
#[allow(
    clippy::expect_used,
    reason = "shared jig helpers fail the test when a fixture cannot be built"
)]
#[path = "../support/jig.rs"]
mod jig;
mod paging_open;
