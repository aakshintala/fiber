//! [`super::keeper`]'s tests that pass a keeper's limit on a moved clock.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::time::Duration;

use serde_json::{Value, json};
use support::moved_clock::MovedClock;
use support::{KillGroup, complete_lines, session_dir, spawn_watched};

use super::keeper::*;

#[test]
fn a_second_crash_leaves_one_keeper_the_log_and_the_third_resume_orphans_the_other() {
    let mut two = two_keepers_on(Some(|root| MovedClock::new(root)));
    let setup = &two.fixture.setup;
    let id = two.fixture.id.clone();
    let dir = session_dir(setup, &id);
    // The resumed serving socket reports the scripted turn's completion
    // before the snapshot used to bound the takeover.
    two.serving
        .until("the serving scripted turn to end", |line| {
            line["kind"] == "turn_completed"
        });
    // Take the snapshot while the serving process is still alive: the only
    // post-snapshot `keeper_bound` can then come from the takeover after crash.
    // Waiting below for that marker proves the append completed before reading
    // the takeover tail.
    let crashed_log = fs::read(dir.join("events.jsonl")).unwrap();
    let takeover = two.fixture.clock.as_ref().unwrap().mark("keeper.takeover");
    two.serving.crash();
    // Two keepers race for the lock and either may win. The label names the
    // winner once it holds the lock, and the socket accepts once it serves.
    let holder = dir.clone();
    fakes::wait_until(
        "a keeper to take the lock",
        setup.deadline.start_wait(),
        move || log::lock_label(&holder).is_some_and(|label| label.starts_with("keeper ")),
    );
    let winner: u32 = log::lock_label(&dir)
        .unwrap()
        .strip_prefix("keeper ")
        .unwrap()
        .parse()
        .unwrap();
    assert!([two.old_keeper, two.new_keeper].contains(&winner));
    let socket = setup.session_socket(&id);
    fakes::wait_until(
        "the winning keeper's socket to accept",
        setup.deadline.start_wait(),
        move || std::os::unix::net::UnixStream::connect(&socket).is_ok(),
    );
    let (loser, won, lost) = if winner == two.old_keeper {
        (two.new_keeper, &two.crashed.job, &two.second)
    } else {
        (two.old_keeper, &two.second, &two.crashed.job)
    };
    let (won_group, lost_group, won_gate) = if winner == two.old_keeper {
        (
            two.crashed.job_group,
            two.second_group,
            two.fixture.gate.clone(),
        )
    } else {
        (
            two.second_group,
            two.crashed.job_group,
            two.second_gate.clone(),
        )
    };
    // The loser waits for the lock the winner holds: move the clock past its
    // takeover limit rather than sit it out.
    let clock = two.fixture.clock.as_ref().unwrap();
    let parked = clock.wait_parked_by(takeover, loser, setup.deadline);
    clock.advance(&[&parked], Duration::from_secs(5));
    // The loser stops tool calls only, writes nothing and leaves.
    fakes::wait_until("the losing keeper to exit", setup.deadline.start_wait(), {
        move || !alive(loser)
    });
    assert!(alive(winner));
    // A test waits for the signal that proves the operation it needs: a
    // socket accepting a connection only proves the acceptor runs, which
    // races the bound append, so wait for the bound record past the bytes
    // the log held at the crash instead.
    let crashed_len = crashed_log.len();
    fakes::wait_until(
        "the winner to append its bound record",
        setup.deadline.start_wait(),
        {
            let dir = dir.clone();
            move || {
                fs::read(dir.join("events.jsonl"))
                    .map(|bytes| {
                        bytes.get(crashed_len..).is_some_and(|tail| {
                            String::from_utf8_lossy(tail).contains("keeper_bound")
                        })
                    })
                    .unwrap_or(false)
            }
        },
    );
    // The winner's takeover appends only its two marker records: no job
    // ended, so no ending was written. The wait above holds until the bound
    // record lands past the crash, so the tail below is the whole takeover.
    let after = fs::read(dir.join("events.jsonl")).unwrap();
    let Some(new) = after.strip_prefix(crashed_log.as_slice()) else {
        panic!("the takeover appends to the log, never rewrites it");
    };
    let new_lines = complete_lines(std::str::from_utf8(new).expect("takeover records are UTF-8"));
    let kinds: Vec<&str> = new_lines
        .iter()
        .filter_map(|line| line.get("kind").and_then(Value::as_str))
        .collect();
    // `docs/events.md`, "Jobs" and `docs/tools.md`, "The keeper" promise
    // the takeover markers: a crash takeover writes `keeper_started`,
    // then `keeper_bound`.
    assert_eq!(
        kinds,
        ["keeper_started", "keeper_bound"],
        "the winner appends only its takeover markers: no job ended"
    );
    // Its job runs on, with no keeper left to account for it.
    assert!(fakes::group_alive(lost_group));
    assert!(fakes::group_alive(won_group));

    // The third resume takes the winner's job and orphans the loser's.
    // A script of text only: the notices wake the model, which starts nothing.
    script(
        setup,
        "quiet.json",
        json!([{"text":"Noted."},{"text":"Noted."},{"text":"Noted."},{"text":"Noted."}]),
    );
    let third = serve_resume(setup, &id, &["--model", "scripted/quiet.json"]);
    let holder = dir.clone();
    let pid = third.pid().to_string();
    fakes::wait_until(
        "the third process to hold the lock",
        setup.deadline.start_wait(),
        move || log::lock_label(&holder).as_deref() == Some(pid.as_str()),
    );
    let settled = dir.clone();
    fakes::wait_until(
        "the loser's job to be settled",
        setup.deadline.start_wait(),
        move || {
            fs::read_to_string(settled.join("events.jsonl"))
                .is_ok_and(|text| text.contains(r#""code":"orphaned""#))
        },
    );
    let lines = log_lines(setup, &id);
    let ends = completions(&lines);
    assert_eq!(ends.len(), 1, "only the loser's job is settled: {ends:?}");
    assert_eq!(ends[0]["payload"]["job_id"], lost.as_str());
    assert_eq!(ends[0]["payload"]["error"]["code"], "orphaned");
    // The winner's job is the session's again, running.
    assert!(fakes::group_alive(won_group));
    release(&won_gate, setup.deadline);
    third.until("the winner's job to end", |line| {
        line["kind"] == "job_completed" && line["payload"]["job_id"] == won.as_str()
    });
    fakes::wait_until(
        "the winning keeper to exit",
        setup.deadline.start_wait(),
        move || !alive(winner),
    );
    let lines = log_lines(setup, &id);
    let ends = completions(&lines);
    assert_eq!(ends.len(), 2, "{ends:?}");
    let ended: Vec<_> = ends
        .iter()
        .map(|end| {
            (
                end["payload"]["job_id"].as_str().unwrap(),
                &end["payload"]["status"],
            )
        })
        .collect();
    assert!(
        ended.contains(&(lost.as_str(), &json!("failed"))),
        "{ended:?}"
    );
    assert!(
        ended.contains(&(won.as_str(), &json!("completed"))),
        "{ended:?}"
    );
    third.close();
    two.reap();
}

#[test]
fn keeper_bound_timeout_resume_delivers_keeper_timeout() {
    let BoundFixture {
        setup,
        id: id_owned,
        keeper_pattern,
        keeper_watchdog,
        marker,
        job_watchdog,
        ready,
        gate: _,
        clock: _,
    } = bound_fixture();
    let clock = MovedClock::new(setup.root.path());
    let id = id_owned.as_str();
    // Shorten the keeper's post-crash bound for this test alone: the hook is
    // per-command environment, so nothing leaks into other tests. The keeper
    // inherits it because the session spawn sets only `FIBER_HOME`.
    let mut ask = setup.fiber_debug_build(&[
        "ask",
        "--resume",
        id,
        "--model",
        "scripted/job.json",
        "start the job",
    ]);
    ask.current_dir(setup.workspace());
    ask.env("FIBER_KEEPER_BOUND_MS", "5000");
    let (key, value) = clock.env();
    ask.env(key, value);
    let (mut child, session_watchdog) = spawn_watched(&mut ask);
    let group = child.id();
    let guard = KillGroup(group);
    let lines = stdout(&mut child);
    let started = event(&lines, "job_started", setup.deadline);
    let job = started["payload"]["job_id"].as_str().unwrap().to_owned();
    event(&lines, "tool_call_started", setup.deadline);
    let ready_pids = ready.wait(setup.deadline.start_wait());
    assert!(!ready_pids.is_empty(), "the held job reports its pid");
    let job_group = ready_pids[0];
    let bound = clock.mark("keeper.bound");
    fakes::kill_group(group, "KILL").unwrap();
    assert!(!reap(child, setup.deadline).success());
    assert!(fakes::group_empties(group, setup.deadline.start_wait()));
    std::mem::forget(guard);
    session_watchdog.stand_down(setup.deadline.cleanup_phase());

    // The keeper waits for its bound: move the clock past it.
    let parked = clock.wait_parked(bound, setup.deadline);
    clock.advance(&[&parked], Duration::from_secs(5));

    // No wait on the keeper's socket here: with this bound the keeper may
    // have expired and unlinked it before a poll runs. The keeper's own
    // record below shows it took the log.
    let dir = session_dir(&setup, id);
    fakes::wait_until(
        "keeper-timeout job_completed to appear",
        setup.deadline.start_wait(),
        {
            let dir = dir.clone();
            move || {
                fs::read(dir.join("events.jsonl"))
                    .map(|bytes| String::from_utf8_lossy(&bytes).contains("keeper_timeout"))
                    .unwrap_or(false)
            }
        },
    );
    let lines = complete_lines(&fs::read_to_string(dir.join("events.jsonl")).unwrap());
    let ends: Vec<_> = lines
        .iter()
        .filter(|line| line["kind"] == "job_completed")
        .collect();
    assert_eq!(ends.len(), 1, "the bound writes one ending: {lines:?}");
    let end = &ends[0]["payload"];
    assert_eq!(end["job_id"], job);
    assert_eq!(end["status"], "failed");
    assert_eq!(end["error"]["code"], "keeper_timeout");
    for field in ["output_tail", "notice", "changed_by"] {
        assert!(
            end.get(field).is_none(),
            "keeper must not set {field}: {end}"
        );
    }
    assert!(
        fakes::group_empties(job_group, setup.deadline.start_wait()),
        "the timed-out job's process group is gone"
    );
    assert!(
        fakes::matching_exits(&keeper_pattern, setup.deadline.start_wait()),
        "no keeper process remains after the timeout exit"
    );
    script(&setup, "done.json", json!([{"text":"Recovered."}]));
    let resumed = run(
        &setup,
        &["ask", "--resume", id, "--model", "scripted/done.json", "go"],
    );
    assert!(
        resumed.status.success(),
        "resume after the timeout exit succeeds, it is not refused as Held: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let resumed_lines =
        complete_lines(&String::from_utf8(resumed.stdout.clone()).unwrap_or_default());
    assert!(
        !resumed_lines
            .iter()
            .any(|line| line["payload"]["error"]["code"] == "session_held"),
        "the post-bound resume is not refused as Held"
    );
    let lines = complete_lines(&fs::read_to_string(dir.join("events.jsonl")).unwrap());
    let ends: Vec<_> = lines
        .iter()
        .filter(|line| line["kind"] == "job_completed")
        .collect();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0]["payload"]["job_id"], job);
    assert_eq!(ends[0]["payload"]["status"], "failed");
    assert_eq!(ends[0]["payload"]["error"]["code"], "keeper_timeout");
    let ended_at = lines
        .iter()
        .position(|line| line["kind"] == "job_completed")
        .unwrap();
    let resumed_at = lines
        .iter()
        .rposition(|line| line["kind"] == "fiber_started")
        .unwrap();
    assert!(
        ended_at < resumed_at,
        "docs/tools.md, \"The keeper\": keeper appends the job's end while the session is gone"
    );
    assert!(fakes::matching_exits(&marker, setup.deadline.start_wait()));
    keeper_watchdog.stand_down(setup.deadline.cleanup_phase());
    job_watchdog.stand_down(setup.deadline.cleanup_phase());
}
