#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use contract::{Seq, SessionId};
use serde_json::json;

use super::{Context, continuation_overrides, inherited_worktree, point_dir};

fn started(id: &str, workspace: &str, parent: Option<(&str, u64, &str)>) -> String {
    let mut payload = json!({
        "workspace": workspace,
        "variables": {"path": "", "names": [], "source": "inherited"}
    });
    if let Some((session, seq, project)) = parent {
        payload["forked_from"] = json!({"session_id": session, "seq": seq, "project": project});
    }
    event_line(id, 0, "session_started", payload)
}

#[test]
fn located_migrated_session_matches_recorded_project_and_refuses_another() {
    let home = fakes::TempDir::new("main-rewind-located-migrated");
    let identity = Path::new("/target/repository");
    let id = SessionId("s_parent".into());
    let sessions = log::sessions_dir(home.path(), identity);
    let dir = log::SessionDir::new(&sessions, &id);
    fs::create_dir_all(dir.path()).unwrap();
    fs::write(dir.events(), started(&id.0, "/target/repository", None)).unwrap();
    let context = Context {
        home: home.path().to_path_buf(),
        identity: identity.to_path_buf(),
        sessions,
        reads: std::sync::Arc::new(crate::switch::Reads::default()),
        _cancel: crate::switch::CancelOnDrop(std::sync::Arc::new(crate::switch::Reads::default())),
    };
    assert_eq!(
        super::located_session(&context, &id).unwrap().path(),
        dir.path()
    );
    fs::write(dir.events(), started(&id.0, "/wrong/repository", None)).unwrap();
    assert!(super::located_session(&context, &id).is_none());
}

fn test_sources(home: &Path) -> config::Sources {
    config::Sources {
        home: home.to_path_buf(),
        workspace: home.to_path_buf(),
        project: config::ProjectKey::new("rewind-overrides").unwrap(),
        overrides: Vec::new(),
    }
}

fn event_line(id: &str, seq: u64, kind: &str, payload: serde_json::Value) -> String {
    format!(
        "{}\n",
        json!({
            "kind": kind,
            "session_id": id,
            "seq": seq,
            "ts": seq,
            "schema_version": 1,
            "payload": payload
        })
    )
}

#[test]
fn a_terminal_fork_inherits_the_source_reviewer_mode_without_changing_delegate_mode() {
    let home = fakes::TempDir::new("main-rewind-reviewer-mode");
    let sessions = home.path().join("sessions");
    let original_id = SessionId("s_aaaaaaaaaaaaaaaa".into());
    let original = log::SessionDir::new(&sessions, &original_id);
    fs::create_dir_all(original.path()).unwrap();
    fs::write(
        original.events(),
        format!(
            "{}{}{}{}{}{}",
            started(&original_id.0, "/source", None),
            event_line(
                &original_id.0,
                1,
                "fiber_started",
                json!({"resumed": false}),
            ),
            event_line(&original_id.0, 2, "reviewer_disabled", json!({})),
            event_line(&original_id.0, 3, "preamble_built", json!({})),
            event_line(&original_id.0, 4, "turn_started", json!({})),
            event_line(&original_id.0, 5, "turn_started", json!({})),
        ),
    )
    .unwrap();

    // The continuation writes its disabled marker before the inherited
    // preamble, as the event contract requires.
    let rewind_mode = crate::resume::reviewer_mode_overrides(original.path(), Vec::new()).unwrap();
    assert_eq!(
        rewind_mode.last().map(String::as_str),
        Some("reviewer.enabled=false")
    );
    let rewind_id = SessionId("s_bbbbbbbbbbbbbbbb".into());
    let rewind_child = log::SessionDir::new(&sessions, &rewind_id);
    fs::create_dir_all(rewind_child.path()).unwrap();
    fs::write(
        rewind_child.events(),
        format!(
            "{}{}{}{}",
            started(&rewind_id.0, "/source", None),
            event_line(&rewind_id.0, 1, "fiber_started", json!({"resumed": false}),),
            event_line(&rewind_id.0, 2, "reviewer_disabled", json!({})),
            event_line(&rewind_id.0, 3, "preamble_built", json!({})),
        ),
    )
    .unwrap();

    let first_fork_mode =
        continuation_overrides(&rewind_child, None, Vec::new(), test_sources(home.path()))
            .unwrap()
            .0;
    assert_eq!(
        first_fork_mode.last().map(String::as_str),
        Some("reviewer.enabled=false"),
        "a fork of the rewind child inherits its disabled reviewer mode"
    );
    let fork_id = SessionId("s_cccccccccccccccc".into());
    let fork_child = log::SessionDir::new(&sessions, &fork_id);
    fs::create_dir_all(fork_child.path()).unwrap();
    fs::write(
        fork_child.events(),
        format!(
            "{}{}{}{}",
            started(&fork_id.0, "/source", None),
            event_line(&fork_id.0, 1, "fiber_started", json!({"resumed": false}),),
            event_line(&fork_id.0, 2, "reviewer_disabled", json!({})),
            event_line(&fork_id.0, 3, "preamble_built", json!({})),
        ),
    )
    .unwrap();

    let second_fork_mode =
        continuation_overrides(&fork_child, None, Vec::new(), test_sources(home.path()))
            .unwrap()
            .0;
    assert_eq!(
        second_fork_mode.last().map(String::as_str),
        Some("reviewer.enabled=false"),
        "a fork of that fork also inherits its disabled reviewer mode"
    );

    let parent = contract::events::Parent {
        session_id: SessionId("s_dddddddddddddddd".into()),
        delegate_id: contract::JobId("j_delegate".into()),
    };
    let delegated = continuation_overrides(
        &rewind_child,
        Some(&parent),
        vec!["reviewer.enabled=true".to_owned()],
        test_sources(home.path()),
    )
    .unwrap();
    assert_eq!(delegated.0, ["reviewer.enabled=true"]);
    assert!(delegated.1.is_empty());
}

#[test]
fn continuations_keep_source_and_explicit_overrides_and_delegates_do_not_copy_them() {
    let home = fakes::TempDir::new("main-rewind-starting-overrides");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_aaaaaaaaaaaaaaaa".into());
    let source = log::SessionDir::new(&sessions, &id);
    fs::create_dir_all(source.path()).unwrap();
    fs::write(
        source.events(),
        event_line(
            id.as_str(),
            0,
            "session_started",
            json!({
                "workspace": "/source",
                "variables": {"path": "", "names": [], "source": "inherited"},
                "overrides": ["compaction.tokens=200000"]
            }),
        ),
    )
    .unwrap();

    let inherited = continuation_overrides(
        &source,
        None,
        vec!["compaction.tokens=300000".to_owned()],
        test_sources(home.path()),
    )
    .unwrap()
    .0;
    assert_eq!(
        inherited.into_iter().collect::<BTreeSet<_>>(),
        [
            "compaction.tokens=200000".to_owned(),
            "compaction.tokens=300000".to_owned(),
            "reviewer.enabled=true".to_owned()
        ]
        .into_iter()
        .collect::<BTreeSet<_>>()
    );

    let parent = contract::events::Parent {
        session_id: SessionId("s_bbbbbbbbbbbbbbbb".into()),
        delegate_id: contract::JobId("j_delegate".into()),
    };
    assert_eq!(
        continuation_overrides(
            &source,
            Some(&parent),
            vec!["compaction.tokens=400000".to_owned()],
            test_sources(home.path()),
        )
        .unwrap()
        .0,
        ["compaction.tokens=400000"]
    );
}

#[test]
fn an_ignored_recorded_sandbox_key_refuses_continuation_overrides() {
    let home = fakes::TempDir::new("main-rewind-ignored-sandbox-override");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_aaaaaaaaaaaaaaaa".into());
    let source = log::SessionDir::new(&sessions, &id);
    fs::create_dir_all(source.path()).unwrap();
    fs::write(
        source.events(),
        event_line(
            id.as_str(),
            0,
            "session_started",
            json!({
                "workspace": home.path().display().to_string(),
                "variables": {"path": "", "names": [], "source": "inherited"},
                "overrides": ["sandbox.typo=continuation-private-value"]
            }),
        ),
    )
    .unwrap();
    let source_before = fs::read(source.events()).unwrap();
    let failure =
        continuation_overrides(&source, None, Vec::new(), test_sources(home.path())).unwrap_err();

    assert_eq!(failure.code, contract::ErrorCode::ConfigInvalid);
    assert!(failure.message.contains("sandbox.typo"));
    assert!(!failure.message.contains("continuation-private-value"));
    assert_eq!(fs::read(source.events()).unwrap(), source_before);
}

#[test]
fn continuations_do_not_restore_tracked_source_overrides() {
    let home = fakes::TempDir::new("main-rewind-tracked-start-overrides");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_aaaaaaaaaaaaaaaa".into());
    let source = log::SessionDir::new(&sessions, &id);
    fs::create_dir_all(source.path()).unwrap();
    fs::write(
        source.events(),
        event_line(
            id.as_str(),
            0,
            "session_started",
            json!({
                "workspace": "/source",
                "variables": {"path": "", "names": [], "source": "inherited"},
                "overrides": [
                    "model=acme/old",
                    "thinking=high",
                    "providers.acme.credential=old",
                    "reviewer.enabled=true",
                    "compaction.tokens=200000"
                ]
            }),
        ),
    )
    .unwrap();

    assert_eq!(
        continuation_overrides(
            &source,
            None,
            vec![
                "compaction.tokens=300000".to_owned(),
                "reviewer.enabled=false".to_owned(),
            ],
            test_sources(home.path()),
        )
        .unwrap()
        .0,
        [
            "compaction.tokens=200000",
            "compaction.tokens=300000",
            "reviewer.enabled=false",
            "reviewer.enabled=true",
        ]
    );
}

#[test]
fn point_dir_keeps_the_physical_parent_directory_after_a_project_move() {
    let home = fakes::TempDir::new("main-rewind-migrated-parent");
    let source = Path::new("/source/repository");
    let target = Path::new("/target/repository");
    let source_key = log::project_key(source);
    let target_key = log::project_key(target);
    let parent = SessionId("s_parent".into());
    let child = SessionId("s_child".into());
    let parent_dir = log::session_dir(home.path(), &source_key, &parent);
    fs::create_dir_all(&parent_dir).unwrap();
    fs::write(
        parent_dir.join("events.jsonl"),
        started(&parent.0, "/source/repository", None),
    )
    .unwrap();
    let child_dir = log::session_dir(home.path(), &target_key, &child);
    fs::create_dir_all(&child_dir).unwrap();
    fs::write(
        child_dir.join("events.jsonl"),
        started(
            &child.0,
            "/target/repository",
            Some((&parent.0, 0, &source_key)),
        ),
    )
    .unwrap();

    let context = Context {
        home: home.path().to_path_buf(),
        identity: target.to_path_buf(),
        sessions: log::sessions_dir(home.path(), target),
        reads: std::sync::Arc::new(crate::switch::Reads::default()),
        _cancel: crate::switch::CancelOnDrop(std::sync::Arc::new(crate::switch::Reads::default())),
    };
    let point = contract::shapes::Point {
        session_id: parent,
        seq: Seq(0),
        project: Some(source_key),
    };
    assert_eq!(
        point_dir(child_dir.as_path(), &context.sessions, &point),
        parent_dir
    );
}

#[test]
fn a_continuation_inherits_the_worktree_only_when_it_runs_in_it() {
    let root = fakes::TempDir::new("main-rewind-inherited-worktree");
    let real = root.path().canonicalize().unwrap();
    let path = real.join("wt");
    fs::create_dir_all(path.join("src")).unwrap();
    fs::create_dir_all(real.join("other")).unwrap();
    std::os::unix::fs::symlink(&path, real.join("link")).unwrap();
    let recorded = |path: &Path| contract::shapes::Worktree {
        path: path.to_string_lossy().into_owned(),
        branch: "b".to_owned(),
        repository: None,
    };
    let inherits = |path: &Path, workspace: &Path| {
        inherited_worktree(Some(recorded(path)), workspace).is_some()
    };

    assert!(inherits(&path, &path));
    assert!(inherits(&path, &path.join("src")));
    assert!(inherits(&real.join("link"), &path));
    assert!(!inherits(&path, &real.join("other")));
    assert!(!inherits(&real.join("gone"), &real.join("other")));
}
