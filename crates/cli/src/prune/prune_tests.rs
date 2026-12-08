#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::sync::Arc;

use contract::rules::{Rule, RuleDecision, Rules};

use super::*;

#[test]
fn scoped_prune_excludes_a_session_under_a_colliding_project_key() {
    let home = fakes::TempDir::new("cli-prune-colliding-projects");
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let identity = fs::canonicalize(workspace).unwrap();
    let key = config::ProjectKey::for_project(&identity).as_str().to_owned();
    let other = format!("{key}-other");
    let in_id = "s_aaaaaaaaaaaaaaaa";
    let out_id = "s_bbbbbbbbbbbbbbbb";
    let in_dir = log::session_dir(home.path(), &key, &contract::SessionId::parse(in_id).expect("valid session ID"));
    let out_dir = log::session_dir(home.path(), &other, &contract::SessionId::parse(out_id).expect("valid session ID"));
    for (dir, id) in [(&in_dir, in_id), (&out_dir, out_id)] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("events.jsonl"), format!("{{\"kind\":\"session_started\",\"session_id\":\"{id}\",\"ts\":1,\"schema_version\":1,\"payload\":{{\"workspace\":{}}}}}\n", serde_json::to_string(&identity.to_string_lossy()).unwrap())).unwrap();
    }
    let all = [
        log::Started {
            id: contract::SessionId::parse(in_id).expect("valid session ID"),
            dir: in_dir.clone(),
            workspace: Some(identity.to_string_lossy().into_owned()),
            worktree: None,
            forked_from: None,
        },
        log::Started {
            id: contract::SessionId::parse(out_id).expect("valid session ID"),
            dir: out_dir,
            workspace: Some(identity.to_string_lossy().into_owned()),
            worktree: None,
            forked_from: None,
        },
    ];
    let selected = super::sessions::select_scoped(
        home.path(),
        &all,
        super::Scope::Project(workspace),
        Some(std::time::Duration::ZERO),
        false,
        std::time::SystemTime::now(),
    );
    let ids: Vec<_> = selected
        .deletes
        .iter()
        .map(|delete| delete.id.as_str())
        .collect();
    assert_eq!(ids, [in_id]);
}

#[test]
fn prune_then_launch_migrates_rules_only_to_the_claiming_identity() {
    let home = fakes::TempDir::new("cli-prune-project-migration");
    let root = home.path().join("workspaces");
    let first = root.join("a-b");
    let second = root.join("a/b");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    let first_identity = fs::canonicalize(&first).unwrap();
    let second_identity = fs::canonicalize(&second).unwrap();
    let legacy = support::project_key::legacy_project_slug(&first_identity);
    let legacy_rules = home.path().join("projects").join(&legacy).join("rules");
    fs::create_dir_all(legacy_rules.parent().unwrap()).unwrap();
    let rule = Rule {
        decision: RuleDecision::Allow,
        tool: "shell".to_owned(),
        prefix: "trusted".to_owned(),
        added: None,
        session_id: None,
    };
    fs::write(
        &legacy_rules,
        format!("{}\n", serde_json::to_string(&rule).unwrap()),
    )
    .unwrap();

    // Prune ensures the running identity's layout before project selection;
    // the next launch observes the same migrated project state.
    config::ensure_project_layout(home.path(), &first_identity).unwrap();
    config::ensure_project_layout(home.path(), &second_identity).unwrap();
    let first_rules = config::RulesFiles::new(
        home.path().to_path_buf(),
        config::ProjectKey::for_project(&first_identity),
        Arc::new(fakes::clock::FakeClock::new()),
    );
    let second_rules = config::RulesFiles::new(
        home.path().to_path_buf(),
        config::ProjectKey::for_project(&second_identity),
        Arc::new(fakes::clock::FakeClock::new()),
    );

    assert_eq!(first_rules.read().unwrap().project, [rule]);
    assert!(second_rules.read().unwrap().project.is_empty());
}
