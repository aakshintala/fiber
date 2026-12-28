//! Integration tests for provider.

#[path = "../support/harness.rs"]
mod harness;
#[path = "../support/large.rs"]
mod large;
#[path = "../support/probes.rs"]
mod probes;
#[path = "../support/wire_tools.rs"]
mod wire_tools;

mod anthropic;
mod bedrock;
mod bedrock_converse;
mod common_behaviour;
mod completions;
mod decode_jig;
mod diagnostics;
mod gemini;
mod login_advice;
mod no_tools;
mod probe_jig;
mod record_jig;
mod redact;
mod responses;
mod signed;
mod stall;
mod unfinished;
mod vertex;
