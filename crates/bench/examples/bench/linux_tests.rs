use std::collections::BTreeMap;

use serde_json::json;

use super::{
    Counts, CpuTicks, USER_HZ, comm, cpu_stat_ticks, hub_connected, idle_switches,
    private_dirty_kib, rss_split_kib, switches, threads_in, ticks_ms, unsettled, vm_hwm_kib,
};

const STATUS: &str = "Name:\tfiber\nState:\tS (sleeping)\nVmHWM:\t   10840 kB\nVmRSS:\t   10812 kB\nRssAnon:\t    4100 kB\nRssFile:\t    4800 kB\nThreads:\t5\nvoluntary_ctxt_switches:\t12\nnonvoluntary_ctxt_switches:\t3\n";
const SMAPS_ROLLUP: &str =
    "1-2 rw-p 00000000 00:00 0 [rollup]\nRss: 9000 kB\nPss: 5000 kB\nPrivate_Dirty: 324 kB\n";

#[test]
fn vm_hwm_is_read_in_kib() {
    assert_eq!(vm_hwm_kib(STATUS), Ok(10840));
}

#[test]
fn the_rss_split_is_anon_and_file_in_kib() {
    assert_eq!(rss_split_kib(STATUS), Ok((4100, 4800)));
}

#[test]
fn private_dirty_is_read_from_smaps_rollup_in_kib() {
    assert_eq!(private_dirty_kib(SMAPS_ROLLUP), Ok(324));
}

#[test]
fn missing_or_malformed_private_dirty_is_an_error() {
    assert!(
        private_dirty_kib("Rss: 9000 kB\\n")
            .unwrap_err()
            .contains("Private_Dirty")
    );
    let malformed = SMAPS_ROLLUP.replace("324 kB", "bad kB");
    assert!(private_dirty_kib(&malformed).is_err());
}

#[test]
fn a_status_without_the_split_errors_naming_the_missing_field() {
    let without_anon = STATUS.replace("RssAnon:\t    4100 kB\n", "");
    assert!(
        rss_split_kib(&without_anon)
            .unwrap_err()
            .contains("RssAnon"),
        "{without_anon:?}"
    );
    let without_file = STATUS.replace("RssFile:\t    4800 kB\n", "");
    assert!(
        rss_split_kib(&without_file)
            .unwrap_err()
            .contains("RssFile"),
        "{without_file:?}"
    );
}

#[test]
fn switches_are_the_voluntary_and_involuntary_counts() {
    assert_eq!(
        switches(STATUS),
        Ok(Counts {
            voluntary: 12,
            involuntary: 3,
            name: None,
            state: 'S',
        })
    );
}

#[test]
fn the_state_is_the_first_character_of_its_value() {
    for (value, state) in [("R (running)", 'R'), ("D (disk sleep)", 'D')] {
        let status = STATUS.replace("S (sleeping)", value);
        assert_eq!(switches(&status).map(|counts| counts.state), Ok(state));
    }
}

#[test]
fn a_missing_or_empty_state_is_an_error() {
    let without = STATUS.replace("State:\tS (sleeping)\n", "");
    assert!(switches(&without).unwrap_err().contains("State"));
    let empty = STATUS.replace("State:\tS (sleeping)\n", "State:\t\n");
    assert!(switches(&empty).unwrap_err().contains("State"));
}

#[test]
fn a_missing_field_is_an_error_not_zero() {
    let without = STATUS.replace("VmHWM:\t   10840 kB\n", "");
    assert!(vm_hwm_kib(&without).unwrap_err().contains("VmHWM"));
    let without = STATUS.replace("nonvoluntary_ctxt_switches:\t3\n", "");
    assert!(
        switches(&without)
            .unwrap_err()
            .contains("nonvoluntary_ctxt_switches")
    );
    let without = STATUS.replace("voluntary_ctxt_switches:\t12\n", "");
    assert!(
        switches(&without)
            .unwrap_err()
            .contains("voluntary_ctxt_switches")
    );
}

#[test]
fn a_field_that_is_not_a_number_is_an_error() {
    let bad = STATUS.replace("10840 kB", "lots kB");
    assert!(vm_hwm_kib(&bad).is_err());
}

#[test]
fn a_field_name_matches_whole_not_as_a_suffix() {
    // `voluntary_ctxt_switches` is a suffix of `nonvoluntary_ctxt_switches`.
    let only_non = "nonvoluntary_ctxt_switches:\t3\n";
    assert!(switches(only_non).is_err());
}

fn counts(voluntary: u64, involuntary: u64) -> Counts {
    Counts {
        voluntary,
        involuntary,
        name: None,
        state: 'S',
    }
}

fn named(voluntary: u64, involuntary: u64, name: &str) -> Counts {
    Counts {
        name: Some(name.to_owned()),
        ..counts(voluntary, involuntary)
    }
}

#[test]
fn a_thread_name_is_its_comm_line() {
    assert_eq!(comm("status\n"), Ok("status".to_owned()));
    assert_eq!(comm("tokio-runtime-w"), Ok("tokio-runtime-w".to_owned()));
    assert!(comm("\n").is_err());
    assert!(comm("").is_err());
    assert!(comm("a\nb\n").is_err());
}

#[test]
fn a_named_thread_carries_its_name_in_its_entry() {
    let before = BTreeMap::from([(4101, named(1, 0, "fiber")), (4102, counts(0, 0))]);
    let after = BTreeMap::from([(4101, named(2, 0, "fiber")), (4102, named(0, 0, "status"))]);
    let mut notes = Vec::new();
    assert_eq!(
        idle_switches(&before, &after, &mut notes),
        vec![
            json!({"tid": 4101, "voluntary": 1, "involuntary": 0, "name": "fiber"}),
            json!({"tid": 4102, "voluntary": 0, "involuntary": 0, "name": "status"}),
        ]
    );
    assert!(!super::has_thread_named(&before, "models.dev"));
    let with_refresh = BTreeMap::from([(4103, named(0, 0, "models.dev"))]);
    assert!(super::has_thread_named(&with_refresh, "models.dev"));
    assert!(!super::has_thread_named(&with_refresh, "other"));
    let after = BTreeMap::from([(4101, counts(1, 0)), (4102, counts(0, 0))]);
    assert_eq!(
        idle_switches(&before, &after, &mut notes),
        vec![
            json!({"tid": 4101, "voluntary": 0, "involuntary": 0, "name": "fiber"}),
            json!({"tid": 4102, "voluntary": 0, "involuntary": 0}),
        ]
    );
    assert!(notes.is_empty());
}

#[test]
fn exited_thread_note_uses_sampled_name() {
    let before = BTreeMap::from([(4102, named(1, 0, "status"))]);
    let mut notes = Vec::new();
    idle_switches(&before, &BTreeMap::new(), &mut notes);
    assert!(notes.contains(&"thread 4102 (status) exited during the idle window".to_owned()));
}

#[test]
fn idle_switches_are_the_per_thread_deltas() {
    let before = BTreeMap::from([(4101, counts(10, 2)), (4102, counts(5, 0))]);
    let after = BTreeMap::from([(4101, counts(10, 2)), (4102, counts(6, 1))]);
    let mut notes = Vec::new();
    let deltas = idle_switches(&before, &after, &mut notes);
    assert_eq!(
        deltas,
        vec![
            json!({"tid": 4101, "voluntary": 0, "involuntary": 0}),
            json!({"tid": 4102, "voluntary": 1, "involuntary": 1}),
        ]
    );
    assert!(notes.is_empty());
}

#[test]
fn a_thread_that_appears_or_vanishes_in_the_window_is_a_self_check_failure() {
    let before = BTreeMap::from([(4101, counts(1, 0)), (4102, counts(1, 0))]);
    let after = BTreeMap::from([(4101, counts(1, 0)), (4103, counts(0, 0))]);
    let mut notes = Vec::new();
    let deltas = idle_switches(&before, &after, &mut notes);
    assert_eq!(
        deltas,
        vec![json!({"tid": 4101, "voluntary": 0, "involuntary": 0})]
    );
    assert!(
        notes.contains(&"thread 4102 (name unavailable) exited during the idle window".to_owned())
    );
    assert!(notes.contains(&"thread 4103 started during the idle window".to_owned()));
}

#[test]
fn a_counter_that_goes_backwards_is_a_self_check_failure() {
    let before = BTreeMap::from([(4101, counts(5, 0))]);
    let after = BTreeMap::from([(4101, counts(4, 0))]);
    let mut notes = Vec::new();
    let deltas = idle_switches(&before, &after, &mut notes);
    assert!(deltas.is_empty());
    assert_eq!(
        notes,
        vec!["thread 4101's switch counters went backwards".to_owned()]
    );
}

#[test]
fn threads_skip_a_tid_whose_status_disappeared() {
    let root = fakes::TempDir::new("linux-threads-vanished");
    let task = root.path().join("task");
    let vanished = task.join("4101");
    let survivor = task.join("4102");
    std::fs::create_dir_all(&vanished).unwrap();
    std::fs::create_dir_all(&survivor).unwrap();
    std::fs::write(survivor.join("status"), STATUS).unwrap();
    std::fs::write(survivor.join("comm"), "survivor\n").unwrap();

    assert_eq!(
        threads_in(&task),
        Ok(BTreeMap::from([(
            4102,
            Counts {
                voluntary: 12,
                involuntary: 3,
                name: Some("survivor".to_owned()),
                state: 'S',
            },
        )]))
    );
}

#[test]
fn threads_treat_only_not_found_and_esrch_status_errors_as_vanished() {
    for (os_error, vanished) in [
        (2, true),
        (rustix::io::Errno::SRCH.raw_os_error(), true),
        (4, false),
    ] {
        let error = std::io::Error::from_raw_os_error(os_error);
        assert_eq!(
            super::thread_vanished(&error),
            vanished,
            "os error {os_error}"
        );
    }
}

#[test]
fn threads_skip_a_tid_whose_status_vanishes_with_esrch_and_idle_check_reports_it() {
    let root = fakes::TempDir::new("linux-threads-esrch");
    let task = root.path().join("task");
    let vanished = task.join("4101");
    let survivor = task.join("4102");
    std::fs::create_dir_all(&vanished).unwrap();
    std::fs::create_dir_all(&survivor).unwrap();
    std::fs::write(survivor.join("status"), STATUS).unwrap();
    std::fs::write(survivor.join("comm"), "survivor\n").unwrap();
    let vanished_status = vanished.join("status");

    let after = super::threads_in_with(&task, |path| {
        if path == vanished_status.as_path() {
            let error = std::io::Error::from_raw_os_error(rustix::io::Errno::SRCH.raw_os_error());
            assert_eq!(
                error.raw_os_error(),
                Some(rustix::io::Errno::SRCH.raw_os_error())
            );
            Err(error)
        } else {
            std::fs::read_to_string(path)
        }
    })
    .unwrap();
    assert_eq!(after.keys().copied().collect::<Vec<_>>(), vec![4102]);

    let before = BTreeMap::from([
        (4101, named(0, 0, "fiber-workspace")),
        (4102, named(12, 3, "survivor")),
    ]);
    let mut notes = Vec::new();
    idle_switches(&before, &after, &mut notes);
    assert_eq!(
        notes,
        vec!["thread 4101 (fiber-workspace) exited during the idle window"]
    );

    let denied = super::threads_in_with(&task, |path| {
        if path == vanished_status.as_path() {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "permission denied",
            ))
        } else {
            std::fs::read_to_string(path)
        }
    });
    assert!(denied.unwrap_err().contains("permission denied"));

    let survivor_status = survivor.join("status");
    let malformed = super::threads_in_with(&task, |path| {
        if path == survivor_status.as_path() {
            Ok("State: S (sleeping)\n".to_owned())
        } else {
            std::fs::read_to_string(path)
        }
    });
    assert!(malformed.is_err());
}

#[test]
fn threads_error_when_no_tid_has_a_readable_status() {
    let root = fakes::TempDir::new("linux-threads-no-survivor");
    let vanished = root.path().join("vanished");
    std::fs::create_dir_all(vanished.join("4101")).unwrap();
    let vanished_error = threads_in(&vanished).unwrap_err();
    assert!(
        vanished_error.contains("no readable thread statuses"),
        "{vanished_error}"
    );

    let empty = root.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let empty_error = threads_in(&empty).unwrap_err();
    assert!(
        empty_error.contains("no readable thread statuses"),
        "{empty_error}"
    );
}

#[test]
fn threads_keep_task_directory_and_status_errors_fatal() {
    let root = fakes::TempDir::new("linux-threads-errors");
    let missing = root.path().join("missing");
    assert!(threads_in(&missing).unwrap_err().contains("reading"));

    let non_file = root.path().join("non-file");
    std::fs::create_dir_all(non_file.join("4101/status")).unwrap();
    assert!(threads_in(&non_file).is_err());

    let malformed = root.path().join("malformed");
    std::fs::create_dir_all(malformed.join("4102")).unwrap();
    std::fs::write(malformed.join("4102/status"), "State: S (sleeping)\n").unwrap();
    assert!(threads_in(&malformed).is_err());
}

const NET_UNIX: &str = "Num       RefCount Protocol Flags    Type St Inode Path\n\
0000000000000000: 00000002 00000000 00010000 0001 01 2001 /tmp/fb-1/h/run/hub\n\
0000000000000000: 00000003 00000000 00000000 0001 03 2002\n\
0000000000000000: 00000002 00000000 00000000 0001 03 2003 /tmp/fb-1/h/run/hubx\n";

#[test]
fn the_hub_is_connected_once_a_connected_socket_carries_its_path() {
    let path = std::path::Path::new("/tmp/fb-1/h/run/hub");
    // Listening only: state 01.
    assert!(!hub_connected(NET_UNIX, path));
    let accepted = format!(
        "{NET_UNIX}0000000000000000: 00000003 00000000 00000000 0001 03 2004 /tmp/fb-1/h/run/hub\n"
    );
    assert!(hub_connected(&accepted, path));
}

fn in_state(state: char, counts: Counts) -> Counts {
    Counts { state, ..counts }
}

#[test]
fn equal_sleeping_readings_are_settled() {
    let reading = BTreeMap::from([(4101, named(3, 1, "fiber")), (4102, counts(0, 0))]);
    assert!(unsettled(&reading, &reading.clone()).is_empty());
}

#[test]
fn each_unsettled_thread_gets_one_entry() {
    let first = BTreeMap::from([(4101, named(3, 1, "fiber"))]);
    let cases = [
        (
            BTreeMap::from([(4101, in_state('R', named(3, 1, "fiber")))]),
            "4101 (fiber) is R",
        ),
        (
            BTreeMap::from([(4101, named(4, 1, "fiber"))]),
            "4101 (fiber) switched",
        ),
        (
            BTreeMap::from([(4101, named(3, 2, "fiber"))]),
            "4101 (fiber) switched",
        ),
    ];
    for (second, entry) in cases {
        assert_eq!(unsettled(&first, &second), vec![entry.to_owned()]);
    }
    let unnamed = BTreeMap::from([(4102, counts(0, 0))]);
    let disk = BTreeMap::from([(4102, in_state('D', counts(0, 0)))]);
    assert_eq!(unsettled(&unnamed, &disk), vec!["4102 is D".to_owned()]);
    assert_eq!(
        unsettled(&first, &BTreeMap::new()),
        vec!["4101 exited".to_owned()]
    );
    assert_eq!(
        unsettled(&BTreeMap::new(), &first),
        vec!["4101 started".to_owned()]
    );
}

#[test]
fn unsettled_entries_come_in_tid_order() {
    let first = BTreeMap::from([
        (4101, named(1, 0, "fiber")),
        (4102, counts(0, 0)),
        (4104, named(5, 5, "tui-hub")),
        (4105, named(2, 0, "tui-input")),
    ]);
    let second = BTreeMap::from([
        (4101, in_state('R', named(1, 0, "fiber"))),
        (4103, counts(0, 0)),
        (4104, named(5, 6, "tui-hub")),
        (4105, named(2, 0, "tui-input")),
    ]);
    assert_eq!(
        unsettled(&first, &second),
        vec![
            "4101 (fiber) is R".to_owned(),
            "4102 exited".to_owned(),
            "4103 started".to_owned(),
            "4104 (tui-hub) switched".to_owned(),
        ]
    );
}

/// A `/proc/<pid>/stat` line: the command name holds a space and a
/// parenthesis, and the tick fields follow eleven fields past it.
const STAT: &str = "4101 (fiber (old)) R 4100 4101 4101 0 -1 4194304 1234 0 0 0 100 25 5 1 0 20 0 1 0 55 123456 789 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 1 0 0 0 0 0";

#[test]
fn cpu_ticks_are_fields_fourteen_through_seventeen() {
    assert_eq!(
        cpu_stat_ticks(STAT),
        Ok(CpuTicks {
            utime: 100,
            stime: 25,
            cutime: 5,
            cstime: 1,
        })
    );
}

#[test]
fn a_stat_line_without_a_command_name_has_no_ticks() {
    let err = cpu_stat_ticks("4101 R 1 2 3").unwrap_err();
    assert!(err.contains("no CPU tick fields"), "{err}");
}

#[test]
fn a_stat_line_with_too_few_fields_has_no_ticks() {
    let err = cpu_stat_ticks("4101 (fiber) R 1 2").unwrap_err();
    assert!(err.contains("no CPU tick fields"), "{err}");
}

#[test]
fn a_stat_line_with_a_non_number_tick_has_no_ticks() {
    let bad = STAT.replace(" 100 25 5 1 ", " 100 many 5 1 ");
    let err = cpu_stat_ticks(&bad).unwrap_err();
    assert!(err.contains("no CPU tick fields"), "{err}");
}

#[test]
fn cpu_tick_totals_saturate_instead_of_wrapping() {
    let ticks = CpuTicks {
        utime: u64::MAX,
        stime: 1,
        cutime: 0,
        cstime: 0,
    };
    assert_eq!(ticks.total(), u64::MAX);
    assert_eq!(ticks_ms(u64::MAX), u64::MAX / USER_HZ);
}

#[test]
fn tick_totals_read_in_milliseconds_through_user_hz() {
    assert_eq!(USER_HZ, 100);
    assert_eq!(ticks_ms(0), 0);
    assert_eq!(ticks_ms(1), 10);
    assert_eq!(ticks_ms(250), 2500);
}
