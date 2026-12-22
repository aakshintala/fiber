//! `Variables::of` (`docs/invocation.md`, "A session's environment").

use std::ffi::OsString;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

use super::{InputItem, Moved, Point, Rewound, SessionStarted, Variables, VariablesSource};
use crate::{Seq, SessionId};

#[test]
fn rewind_input_round_trips() {
    let value = serde_json::json!({"type": "rewind", "command_id": "c_1"});
    let item: InputItem = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(item).unwrap(), value);
}

#[test]
fn rewound_summary_round_trips() {
    let value = serde_json::json!({"new_session_id": "s_new", "seq": 7, "summary": "s"});
    let item: Rewound = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(item).unwrap(), value);
}

#[test]
fn rewound_without_summary_has_no_summary_key() {
    let value = serde_json::json!({"new_session_id": "s_new", "seq": 7});
    let item: Rewound = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(item).unwrap(), value);
}

#[test]
fn moved_round_trips() {
    let value =
        serde_json::json!({"new_session_id": "s_new", "seq": 7, "workspace": "/work/other"});
    let item: Moved = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(item.new_session_id, SessionId("s_new".into()));
    assert_eq!(item.seq, Seq(7));
    assert_eq!(item.workspace, "/work/other");
    assert_eq!(serde_json::to_value(item).unwrap(), value);
}

#[test]
fn moved_requires_all_three_fields_with_their_types() {
    for value in [
        serde_json::json!({"seq": 7, "workspace": "/w"}),
        serde_json::json!({"new_session_id": "s", "workspace": "/w"}),
        serde_json::json!({"new_session_id": "s", "seq": 7}),
        serde_json::json!({"new_session_id": 7, "seq": 7, "workspace": "/w"}),
        serde_json::json!({"new_session_id": "s", "seq": "7", "workspace": "/w"}),
        serde_json::json!({"new_session_id": "s", "seq": 7, "workspace": 7}),
    ] {
        assert!(
            serde_json::from_value::<Moved>(value.clone()).is_err(),
            "{value}"
        );
    }
}

#[test]
fn point_without_project_writes_no_project_key() {
    let value = serde_json::json!({"session_id": "s", "seq": 3});
    let point: Point = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(point.project, None);
    assert_eq!(serde_json::to_value(point).unwrap(), value);
}

#[test]
fn point_with_project_round_trips() {
    let value = serde_json::json!({"session_id": "s", "seq": 3, "project": "-work-old"});
    let point: Point = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(point.project.as_deref(), Some("-work-old"));
    assert_eq!(serde_json::to_value(point).unwrap(), value);
}

#[test]
fn path_is_taken_out_and_other_names_sorted() {
    let vars = vec![
        (OsString::from("SHELL"), OsString::from("/bin/zsh")),
        (OsString::from("PATH"), OsString::from("/opt/bin:/usr/bin")),
        (OsString::from("HOME"), OsString::from("/Users/me")),
    ];
    assert_eq!(
        Variables::of(vars, VariablesSource::LoginShell),
        Variables {
            path: "/opt/bin:/usr/bin".to_owned(),
            names: vec!["HOME".to_owned(), "SHELL".to_owned()],
            source: VariablesSource::LoginShell,
        }
    );
}

#[test]
fn missing_path_is_empty() {
    let vars = vec![(OsString::from("HOME"), OsString::from("/Users/me"))];
    let got = Variables::of(vars, VariablesSource::Inherited);
    assert_eq!(got.path, "");
    assert_eq!(got.names, vec!["HOME".to_owned()]);
    assert_eq!(got.source, VariablesSource::Inherited);
}

#[test]
fn inherited_source_is_carried() {
    let vars: Vec<(OsString, OsString)> = vec![];
    let got = Variables::of(vars, VariablesSource::Inherited);
    assert_eq!(got.path, "");
    assert!(got.names.is_empty());
    assert_eq!(got.source, VariablesSource::Inherited);
}

#[test]
fn login_shell_source_is_carried() {
    let vars: Vec<(OsString, OsString)> = vec![];
    let got = Variables::of(vars, VariablesSource::LoginShell);
    assert_eq!(got.source, VariablesSource::LoginShell);
}

#[test]
#[cfg(unix)]
fn non_utf8_path_value_is_lossy() {
    let vars = vec![(OsString::from("PATH"), OsString::from_vec(vec![0xff, 0xfe]))];
    let got = Variables::of(vars, VariablesSource::Inherited);
    assert_eq!(got.path, String::from_utf8_lossy(&[0xff, 0xfe]));
    assert!(got.names.is_empty());
}

#[test]
#[cfg(target_os = "linux")]
fn non_utf8_name_is_named_lossily() {
    use std::os::unix::ffi::OsStringExt;
    let vars = vec![(OsString::from_vec(vec![0xff]), OsString::from("x"))];
    let got = Variables::of(vars, VariablesSource::Inherited);
    assert_eq!(got.path, "");
    assert_eq!(
        got.names,
        vec![String::from_utf8_lossy(&[0xff]).into_owned()]
    );
}

#[test]
fn session_started_constructor_keeps_workspace_and_variables_and_defaults_metadata() {
    let variables = Variables {
        path: String::from("/bin"),
        names: vec![String::from("HOME"), String::from("SHELL")],
        source: VariablesSource::LoginShell,
    };
    let started = SessionStarted::new(String::from("/work"), variables.clone());

    assert_eq!(started.workspace, "/work");
    assert_eq!(started.variables, variables);
    assert_eq!(started.parent, None);
    assert_eq!(started.forked_from, None);
    assert_eq!(started.rewind, None);
    assert_eq!(started.worktree, None);
    assert!(started.overrides.is_empty());
    assert!(!started.supervised);
}

#[test]
fn session_started_overrides_round_trip_in_order() {
    let value = serde_json::json!({
        "workspace": "/work",
        "variables": {"path": "/bin", "names": [], "source": "inherited"},
        "overrides": ["compaction.tokens=150000", "sandbox.allow_write=[\"/tmp\"]"]
    });
    let started: SessionStarted = serde_json::from_value(value).unwrap();
    assert_eq!(
        started.overrides,
        ["compaction.tokens=150000", "sandbox.allow_write=[\"/tmp\"]"]
    );

    let serialized = serde_json::to_value(started).unwrap();
    assert_eq!(
        serialized["overrides"],
        serde_json::json!(["compaction.tokens=150000", "sandbox.allow_write=[\"/tmp\"]"])
    );
}

#[test]
fn session_started_env_defaults_when_absent() {
    let value = serde_json::json!({
        "workspace": "/work",
        "variables": {"path": "/bin", "names": [], "source": "inherited"}
    });
    let started: SessionStarted = serde_json::from_value(value).unwrap();
    assert!(started.env.is_empty());
    assert!(started.overrides.is_empty());

    let mut started = started;
    started.env = vec!["RUST_TEST_THREADS=4".to_owned(), "TOKEN=a=b".to_owned()];
    let serialized = serde_json::to_value(started).unwrap();
    assert_eq!(
        serialized["env"],
        serde_json::json!(["RUST_TEST_THREADS=4", "TOKEN=a=b"])
    );
}
