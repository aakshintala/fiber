//! Contract-dependent fakes for tests and jigs (`docs/testing/fakes.md`,
//! "Fakes"): scripted providers, recorders and domain stand-ins. Re-exports
//! the contract-free helpers from `fakes` with their original type identity.
//! Product crates use this package only as a test dependency; no release
//! binary contains it (`docs/architecture.md`, "The call rules").

mod blocking;
mod command_host;
mod compaction;
pub mod emit;
pub mod event_kinds;
pub mod jobs;
mod locks;
pub mod models_dev_catalog;
mod rules;
mod scripted_provider;
mod skills;
mod tool_io;

pub use blocking::BlockingProvider;
pub use command_host::CommandHost;
pub use compaction::no_note;
pub use emit::{EventLog, Recorder};
pub use fakes::*;
pub use jobs::StubJobs;
pub use locks::{FakeLock, NoLock};
pub use rules::{NoRules, RecordingRules};
pub use scripted_provider::RequestMark as ScriptedRequestMark;
pub use scripted_provider::{
    Scripted, ScriptedProvider, call_usage, reply, unnamed_usage, wire_tools,
};
pub use skills::NoSkills;
pub use tool_io::{text_of, tool_args};

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
