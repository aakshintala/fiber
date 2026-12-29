//! Exact shared refusal sentences for the hub and doors.

#![allow(
    clippy::panic,
    reason = "test assertions report the unexpected refusal sentence"
)]

use super::{
    Attribution, FromSessionAttribution, FromSessionRefusal, RefusalTarget, SessionRequest,
    from_session_message, from_session_refusal, unreadable_target_message,
};
use crate::SessionId;
use support::peer::{EffectiveUid, Pid, ProcessRead, ReadError};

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

/// The target 100 under keeper 90, under process 80, under PID 1.
struct KeptTarget;

impl ProcessRead for KeptTarget {
    fn current_euid(&self) -> Result<EffectiveUid, ReadError> {
        Ok(EffectiveUid(501))
    }

    fn euid(&self, _pid: Pid) -> Result<EffectiveUid, ReadError> {
        Ok(EffectiveUid(501))
    }

    fn parent(&self, pid: Pid) -> Result<Pid, ReadError> {
        Ok(Pid(match pid.0 {
            100 => 90,
            90 => 80,
            1 => 0,
            _ => 1,
        }))
    }

    fn argv(&self, pid: Pid) -> Result<Vec<Vec<u8>>, ReadError> {
        let exe: &[u8] = if pid.0 == 90 { b"fiber-keeper" } else { b"sh" };
        Ok(vec![exe.to_vec()])
    }
}

#[test]
fn an_incomplete_walk_is_refused_even_when_the_lifeline_names_the_peer() {
    let attribution = Attribution::Incomplete {
        peer_pid: Some(Pid(50)),
        pid: Some(Pid(40)),
        peer_error: None,
        walk: None,
    };
    let lifeline = || Some(50);
    let refused = from_session_refusal(
        SessionRequest {
            attribution: &attribution,
            approval_reply: false,
            command: Some("steer"),
            session: &target(),
            target: Some(RefusalTarget {
                pid: Pid(100),
                boundary: None,
            }),
            handover_caller: false,
            lifeline: Some(&lifeline),
        },
        &KeptTarget,
        &support::clock::System,
    );
    assert_eq!(
        refused.as_deref(),
        Some(
            "The process walk from this connection is incomplete at unreadable pid `40`, so `steer` is refused."
        )
    );
}
