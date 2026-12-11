//! Exact shared refusal sentences for the hub and doors.

#![allow(
    clippy::panic,
    reason = "test assertions report the unexpected refusal sentence"
)]

use super::{
    FromSessionAttribution, FromSessionRefusal, from_session_message, unreadable_target_message,
};
use crate::SessionId;
use support::peer::Pid;

const TARGET: &str = "s_fedcba9876543210";

fn target() -> SessionId {
    SessionId(TARGET.to_owned())
}

#[test]
fn local_refusals_match_the_shared_sentences() {
    let target = target();
    assert_eq!(
        from_session_message(
            FromSessionAttribution::Local,
            FromSessionRefusal::Approval { target: &target },
        ),
        format!(
            "Only a person answers an approval. This connection comes from inside a session, so `reply` to session `{TARGET}` is refused."
        )
    );
    assert_eq!(
        from_session_message(
            FromSessionAttribution::Local,
            FromSessionRefusal::SessionCommand {
                command: "steer",
                target: &target,
            },
        ),
        format!("A connection from inside a session cannot send `steer` to session `{TARGET}`.")
    );
    assert_eq!(
        from_session_message(
            FromSessionAttribution::Local,
            FromSessionRefusal::PairingCode
        ),
        "A connection from inside a session cannot ask for a pairing code."
    );
}

#[test]
fn incomplete_walk_refusals_name_the_unreadable_pid_and_command() {
    let target = target();
    assert_eq!(
        from_session_message(
            FromSessionAttribution::IncompleteWalk { pid: Pid(731) },
            FromSessionRefusal::Approval { target: &target },
        ),
        "The process walk from this connection is incomplete at unreadable pid `731`, so `reply` is refused."
    );
    assert_eq!(
        from_session_message(
            FromSessionAttribution::IncompleteWalk { pid: Pid(731) },
            FromSessionRefusal::PairingCode,
        ),
        "The process walk from this connection is incomplete at unreadable pid `731`, so `pairing_code` is refused."
    );
}

#[test]
fn unidentified_refusals_include_the_peer_error_or_its_fallback() {
    let target = target();
    assert_eq!(
        from_session_message(
            FromSessionAttribution::Unidentified {
                peer_error: Some("credential denied"),
            },
            FromSessionRefusal::Approval { target: &target },
        ),
        "This connection's process could not be identified (credential denied), so `reply` is refused."
    );
    assert_eq!(
        from_session_message(
            FromSessionAttribution::Unidentified { peer_error: None },
            FromSessionRefusal::SessionCommand {
                command: "sandbox",
                target: &target,
            },
        ),
        "This connection's process could not be identified (unknown error), so `sandbox` is refused."
    );
}

#[test]
fn unreadable_target_refusal_names_the_target_and_command() {
    assert_eq!(
        unreadable_target_message(&target(), "steer"),
        format!("Session `{TARGET}`'s process could not be read, so `steer` is refused.")
    );
}
