//! Count scheduling through its outgoing commands, without a hub or clock.

use super::*;

#[test]
fn first_page_asks_require_a_project_and_connection() {
    for (project, connected) in [("", true), ("p", false)] {
        let mut recent = Recent::default();
        let mut sessions = Sessions::default();
        let mut outbox = Outbox::default();
        assert!(
            recent
                .scoped_first(project, &mut sessions, connected, &mut outbox)
                .is_empty()
        );
        assert!(
            recent
                .archived_first(project, &mut sessions, connected, &mut outbox)
                .is_empty()
        );
    }
}

#[test]
fn direct_refresh_removes_only_its_own_queued_kind_and_project() {
    for archived in [false, true] {
        let mut recent = Recent::default();
        for project in ["p", "q"] {
            for kind in [false, true] {
                recent.queued.push_back((project.to_owned(), kind));
            }
        }
        let mut sessions = Sessions::default();
        let mut outbox = Outbox::default();
        let sent = if archived {
            recent.archived_first("p", &mut sessions, true, &mut outbox)
        } else {
            recent.scoped_first("p", &mut sessions, true, &mut outbox)
        };
        assert_eq!(sent.len(), 1);
        assert_eq!(
            recent.queued.into_iter().collect::<Vec<_>>(),
            vec![
                ("p".to_owned(), !archived),
                ("q".to_owned(), false),
                ("q".to_owned(), true)
            ]
        );
    }
}

#[test]
fn disconnect_discards_waiting_count_asks() {
    let mut app = App::new(None);
    app.home.recent.queued.push_back(("p".to_owned(), false));
    app.home.recent.queued.push_back(("p".to_owned(), true));
    app.recent_disconnected();
    assert!(app.home.recent.queued.is_empty());
}

#[test]
fn queued_counts_count_as_asked_for_both_kinds_and_wait_for_the_link() {
    let mut recent = Recent::default();
    let mut sessions = Sessions::default();
    let mut outbox = Outbox::default();
    let projects: Vec<String> = (0..10).map(|n| format!("p{n}")).collect();
    let before = BTreeSet::new();
    let first = recent.fan_out_scoped(&before, &projects, &mut sessions, None, true, &mut outbox);
    assert_eq!(first.len(), 4);
    assert!(
        recent
            .fan_out_archived(&before, &projects, &mut sessions, None, true, &mut outbox)
            .is_empty()
    );
    // Repeated discovery must count queued asks as already asked, even
    // before any total has arrived (`docs/tui.md`, "The session list").
    assert!(
        recent
            .fan_out_scoped(&before, &projects, &mut sessions, None, true, &mut outbox)
            .is_empty()
    );
    assert!(
        recent
            .fan_out_archived(&before, &projects, &mut sessions, None, true, &mut outbox)
            .is_empty()
    );
    for sent in &first {
        outbox.settled(&sent.id.0);
    }
    assert!(recent.drain_counts(false, &mut outbox).is_empty());
    let mut asks: Vec<Sent> = first;
    loop {
        let batch = recent.drain_counts(true, &mut outbox);
        if batch.is_empty() {
            break;
        }
        assert!(batch.len() <= 4);
        for sent in &batch {
            outbox.settled(&sent.id.0);
        }
        asks.extend(batch);
    }
    let mut unique = BTreeSet::new();
    for ask in asks {
        let line: Value = serde_json::from_str(&ask.line).unwrap();
        assert_eq!(line["command"], "recent");
        assert!(unique.insert((
            line["args"]["project"].as_str().unwrap().to_owned(),
            line["args"]["archived"].as_bool().unwrap_or(false)
        )));
    }
    assert_eq!(unique.len(), 20);
}
