//! Doors integration tests, sharing the hub fixture once.

#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "shared test helpers fail the test when a fixture cannot be built"
)]
#[path = "../support/mod.rs"]
mod support;

mod attach;
mod attended;
mod connect_args;
mod connect_jig;
mod doors;
mod hub;
mod levels;
mod sessions;
mod socket;
mod steer;
mod tools_rate;
mod watch;
