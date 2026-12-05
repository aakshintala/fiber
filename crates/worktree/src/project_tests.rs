//! Tests for project resolution through real `git` in temporary
//! directories.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use super::{GIT_PROBE_BOUND, project, resolve_project, resolve_project_with_clock};
use fakes::Deadline;
use fakes::children::Ready;
use fakes::git::git;
use support::clock::{Clock, Miss, Sleep};

/// A re-run child's own bound: it expires before the parent's shared wait.
const CHILD_BUDGET: Duration = fakes::MUST_SUCCEED_WITHIN;

/// The outer wait around a test that re-runs a child: at least twice the
/// parent's wait (`docs/testing.md`, "Waits and timeouts").
const RERUN_OUTER: Duration = Duration::from_secs(60);

/// Re-run bounds keep their margins: the parent wait is at least twice the
/// child's budget, and the outer wrapper is at least twice the parent wait.
const _: () = assert!(
    CHILD_BUDGET.as_secs() * 2 <= fakes::WHOLE_SUBSYSTEM_WITHIN.as_secs()
        && RERUN_OUTER.as_secs() >= 2 * fakes::WHOLE_SUBSYSTEM_WITHIN.as_secs()
);

#[test]
fn project_ignores_a_hostile_git_environment() {
    if std::env::var("FIBER_WORKTREE_PROJECT_ENV_CHILD").is_ok() {
        fakes::within(
            "the child's project checks",
            Deadline::after(CHILD_BUDGET),
            || {
                let repo = PathBuf::from(std::env::var("FIBER_WORKTREE_PROJECT_ENV_REPO").unwrap());
                let common = fs::canonicalize(repo.join(".git")).unwrap();
                assert_eq!(project(&repo), common);
                assert_eq!(project(&repo.join("docs")), common);
                let resolved = resolve_project(&repo);
                assert_eq!(resolved.path, common);
                assert!(resolved.in_repository);
            },
        );
        return;
    }
    fakes::within(
        "project_ignores_a_hostile_git_environment",
        Deadline::after(RERUN_OUTER),
        || {
            let temp = fakes::TempDir::new("worktree-project");
            let repo = temp.path().join("repo");
            fs::create_dir_all(repo.join("docs")).unwrap();
            git(&repo, &["init", "--quiet"]);
            // Ruling (review #5247): ticket #5187 — "Where the direct read
            // can't decide, such as a symlink, a pointer that is too long,
            // or a bare repository, fall back to today's `git rev-parse`."
            // A plain `.git` resolves directly and never consults the
            // environment, so the hostile fixture must be a symlinked
            // `.git` for this test to exercise the scrubbed fallback.
            let actual_git_dir = repo.join("git-metadata");
            fs::rename(repo.join(".git"), &actual_git_dir).unwrap();
            symlink("git-metadata", repo.join(".git")).unwrap();
            let other = temp.path().join("other");
            fs::create_dir_all(&other).unwrap();
            git(&other, &["init", "--quiet"]);
            let other_git = other.join(".git").to_str().unwrap().to_owned();
            let other_work = other.to_str().unwrap().to_owned();
            let other_index = other
                .join(".git")
                .join("index")
                .to_str()
                .unwrap()
                .to_owned();
            let name = module_path!().split_once("::").unwrap().1;
            let out = fakes::rerun_within(
                &format!("{name}::project_ignores_a_hostile_git_environment"),
                &[
                    ("GIT_DIR", other_git.as_str()),
                    ("GIT_WORK_TREE", other_work.as_str()),
                    ("GIT_COMMON_DIR", other_git.as_str()),
                    ("GIT_INDEX_FILE", other_index.as_str()),
                    ("FIBER_WORKTREE_PROJECT_ENV_CHILD", "1"),
                    ("FIBER_WORKTREE_PROJECT_ENV_REPO", repo.to_str().unwrap()),
                ],
                Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
            );
            assert!(
                out.status.success(),
                "project must see past the redirect:\n{}",
                String::from_utf8_lossy(&out.stdout)
            );
        },
    );
}

#[test]
fn discovery_runs_git_with_the_scrubbed_environment() {
    if std::env::var("FIBER_WORKTREE_SCRUB_CHILD").is_ok() {
        fakes::within(
            "the child's scrub checks",
            Deadline::after(CHILD_BUDGET),
            || {
                let repo = PathBuf::from(std::env::var("FIBER_WORKTREE_SCRUB_REPO").unwrap());
                let resolved = resolve_project(&repo);
                let common = fs::canonicalize(&repo).unwrap();
                assert_eq!(resolved.path, common);
                assert!(resolved.in_repository);
            },
        );
        return;
    }
    fakes::within(
        "discovery_runs_git_with_the_scrubbed_environment",
        Deadline::after(RERUN_OUTER),
        || {
            let temp = fakes::TempDir::new("worktree-project");
            let repo = temp.path().join("repo");
            fs::create_dir_all(&repo).unwrap();
            // Ruling (review #5247): ticket #5187 — "a bare repository ...
            // fall back to today's `git rev-parse`." A plain repository
            // resolves directly and spawns no `git`, so the stub would log
            // nothing; the bare fixture forces the fallback whose scrubbed
            // environment the stub pins.
            git(&repo, &["init", "--bare", "--quiet"]);
            let decoy = temp.path().join("decoy");
            fs::create_dir_all(&decoy).unwrap();
            git(&decoy, &["init", "--quiet"]);
            // An executable `git` that logs every discovery invocation's
            // argv and watched environment, then runs the real git: the
            // log pins the scrub set discovery invoked it with.
            let bin = temp.path().join("stub-bin");
            fs::create_dir_all(&bin).unwrap();
            fs::write(
                bin.join("git"),
                r#"#!/bin/sh
{
printf 'argv:'
for arg in "$@"; do printf ' %s' "$arg"; done
printf '\n'
for name in GIT_OPTIONAL_LOCKS GIT_TERMINAL_PROMPT GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE; do
 eval "present=\${$name+x}"
 if [ -n "$present" ]; then eval "printf '%s=%s\n' \"$name\" \"\$$name\""; fi
done
} >> "$FIBER_WORKTREE_SCRUB_LOG"
# The stub directory is first on PATH, so dropping it reaches the real git.
PATH=${PATH#*:} exec git "$@"
"#,
            )
            .unwrap();
            let stub = bin.join("git");
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
            let log = temp.path().join("git.log");
            let path = format!(
                "{}:{}",
                bin.to_str().unwrap(),
                std::env::var("PATH").unwrap_or_default()
            );
            let repo_str = repo.to_str().unwrap().to_owned();
            let log_str = log.to_str().unwrap().to_owned();
            let decoy_git_str = decoy.join(".git").to_str().unwrap().to_owned();
            let decoy_str = decoy.to_str().unwrap().to_owned();
            let name = module_path!().split_once("::").unwrap().1;
            let out = fakes::rerun_prepared(
                &format!("{name}::discovery_runs_git_with_the_scrubbed_environment"),
                &[
                    ("FIBER_WORKTREE_SCRUB_CHILD", "1"),
                    ("FIBER_WORKTREE_SCRUB_REPO", repo_str.as_str()),
                    ("FIBER_WORKTREE_SCRUB_LOG", log_str.as_str()),
                    ("PATH", path.as_str()),
                    ("GIT_DIR", decoy_git_str.as_str()),
                    ("GIT_WORK_TREE", decoy_str.as_str()),
                    ("GIT_OPTIONAL_LOCKS", "9"),
                    ("GIT_TERMINAL_PROMPT", "ask"),
                ],
                Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
                |_| {},
            );
            assert!(
                out.status.success(),
                "discovery must judge the workspace repository:\n{}",
                String::from_utf8_lossy(&out.stdout)
            );
            let logged = fs::read_to_string(&log).unwrap();
            let lines: Vec<&str> = logged.lines().collect();
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("-c core.fsmonitor=false")),
                "discovery runs git with fsmonitor off:\n{logged}"
            );
            assert!(
                lines.contains(&"GIT_OPTIONAL_LOCKS=0"),
                "discovery pins the lock guard:\n{logged}"
            );
            assert!(
                lines.contains(&"GIT_TERMINAL_PROMPT=0"),
                "discovery pins the prompt guard:\n{logged}"
            );
            for name in [
                "GIT_DIR",
                "GIT_WORK_TREE",
                "GIT_COMMON_DIR",
                "GIT_INDEX_FILE",
            ] {
                assert!(
                    !lines.iter().any(|line| line.starts_with(name)),
                    "discovery removes {name}:\n{logged}"
                );
            }
        },
    );
}

/// The canonical path git reports as a repository's shared directory.
fn git_common_dir(path: &std::path::Path) -> PathBuf {
    let out = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .unwrap();
    if out.status.success() {
        PathBuf::from(String::from_utf8_lossy(&out.stdout).trim())
            .canonicalize()
            .unwrap()
    } else {
        fs::canonicalize(path).unwrap()
    }
}

#[test]
fn a_missing_launch_inside_a_repository_keeps_its_own_identity() {
    let repo = fakes::git::repo("worktree-project-missing-launch");
    let missing = repo.path().join("not-created");
    let resolved = resolve_project(&missing);
    assert_eq!(resolved.path, missing);
    assert!(!resolved.in_repository);
}

#[test]
fn project_matches_git_for_a_plain_repository() {
    let repo = fakes::git::repo("worktree-project-plain");
    assert_eq!(
        resolve_project(repo.path()).path,
        git_common_dir(repo.path())
    );
}

#[test]
fn project_matches_git_for_a_linked_worktree() {
    let repo = fakes::git::repo("worktree-project-linked");
    let linked = repo.path().join("linked");
    git(
        repo.path(),
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "linked",
            linked.to_str().unwrap(),
        ],
    );
    assert_eq!(resolve_project(&linked).path, git_common_dir(&linked));
}

#[test]
fn project_matches_git_for_a_submodule() {
    let submodule = fakes::git::repo("worktree-project-submodule-source");
    let superproject = fakes::git::repo("worktree-project-superproject");
    let path = superproject.path().join("modules/sub");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    git(
        superproject.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            submodule.path().to_str().unwrap(),
            "modules/sub",
        ],
    );
    assert_eq!(resolve_project(&path).path, git_common_dir(&path));
}

#[test]
fn project_matches_git_outside_a_repository() {
    let temp = fakes::TempDir::new("worktree-project-outside");
    let path = temp.path().join("plain");
    fs::create_dir_all(&path).unwrap();
    assert_eq!(resolve_project(&path).path, git_common_dir(&path));
}

#[test]
fn a_git_probe_returns_fallback_when_an_outside_process_holds_stdout() {
    const CHILD: &str = "FIBER_WORKTREE_PIPE_HOLDER_CHILD";
    const REPO: &str = "FIBER_WORKTREE_PIPE_HOLDER_REPO";
    const READY: &str = "FIBER_WORKTREE_PIPE_HOLDER_READY";
    const TOKEN: &str = "FIBER_WORKTREE_PIPE_HOLDER_TOKEN";
    if std::env::var(CHILD).is_ok() {
        let repo = PathBuf::from(std::env::var(REPO).unwrap());
        let ready_path = PathBuf::from(std::env::var(READY).unwrap());
        let token = std::env::var(TOKEN).unwrap();
        let ready = Ready::at(&ready_path, &|| fakes::MUST_SUCCEED_WITHIN);
        let expected = fs::canonicalize(&repo).unwrap();
        let pre = fakes::Watchdog::matching(&token);
        let (done, finished) = std::sync::mpsc::channel();
        let resolver = std::thread::spawn(move || {
            done.send(resolve_project(&repo)).unwrap_or(());
        });
        let git_group = ready.wait(Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
        let outside_group = ready.wait(Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
        let git_watchdog = fakes::Watchdog::group(git_group);
        let outside_watchdog = fakes::Watchdog::group(outside_group);
        let resolved = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&finished, "the git probe before holder cleanup");

        match fakes::kill_group(outside_group, "KILL") {
            Ok(_) | Err(_) => {}
        }
        assert!(
            fakes::group_empties(outside_group, Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
            "the escaping stdout holder is gone"
        );
        match fakes::kill_group(git_group, "KILL") {
            Ok(_) | Err(_) => {}
        }
        assert!(
            fakes::group_empties(git_group, Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
            "the fake git group is gone"
        );
        assert_eq!(resolved.path, expected);
        assert!(!resolved.in_repository);
        fakes::within(
            "the resolver thread",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || {
                resolver.join().unwrap();
            },
        );
        outside_watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
        git_watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
        pre.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
        return;
    }

    fakes::within(
        "a_git_probe_returns_fallback_when_an_outside_process_holds_stdout",
        Deadline::after(RERUN_OUTER), // ruling: #5187
        || {
            let temp = fakes::TempDir::new("worktree-project-pipe-holder");
            let repo = temp.path().join("repo");
            fs::create_dir_all(repo.join("git-metadata")).unwrap();
            symlink("git-metadata", repo.join(".git")).unwrap();
            let bin = temp.path().join("bin");
            fs::create_dir_all(&bin).unwrap();
            let ready = temp.path().join("ready.fifo");
            fakes::fifo(&ready);
            let token = temp.path().join("outside-git-stdout-holder");
            let stub = bin.join("git");
            fs::write(
                &stub,
                "#!/bin/sh\necho $$ > \"$FIBER_WORKTREE_PIPE_HOLDER_READY\"\nperl -e 'setpgrp(0,0); open my $f, \">\", $ARGV[0] or die $!; print {$f} \"$$\\n\"; close $f; sleep 600' \"$FIBER_WORKTREE_PIPE_HOLDER_READY\" \"$FIBER_WORKTREE_PIPE_HOLDER_TOKEN\" &\nexit 1\n",
            )
            .unwrap();
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
            let path = format!(
                "{}:{}",
                bin.to_str().unwrap(),
                std::env::var("PATH").unwrap_or_default()
            );
            let repo_text = repo.to_str().unwrap();
            let ready_text = ready.to_str().unwrap();
            let token_text = token.to_str().unwrap();
            let name = module_path!().split_once("::").unwrap().1;
            let out = fakes::rerun_prepared(
                &format!(
                    "{name}::a_git_probe_returns_fallback_when_an_outside_process_holds_stdout"
                ),
                &[
                    (CHILD, "1"),
                    (REPO, repo_text),
                    (READY, ready_text),
                    (TOKEN, token_text),
                    ("PATH", path.as_str()),
                ],
                Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
                |_| {},
            );
            assert!(
                out.status.success(),
                "the probe must return the fallback:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        },
    );
}

#[test]
fn a_git_probe_that_never_exits_falls_back_to_the_launch_directory() {
    const CHILD: &str = "FIBER_WORKTREE_NEVER_EXITING_GIT_CHILD";
    const REPO: &str = "FIBER_WORKTREE_NEVER_EXITING_GIT_REPO";
    const READY: &str = "FIBER_WORKTREE_NEVER_EXITING_GIT_READY";

    if std::env::var(CHILD).is_ok() {
        let repo = PathBuf::from(std::env::var(REPO).unwrap());
        let ready_path = PathBuf::from(std::env::var(READY).unwrap());
        let ready = Ready::at(&ready_path, &|| fakes::MUST_SUCCEED_WITHIN);
        let expected = fs::canonicalize(&repo).unwrap();
        let clock = fakes::clock::FakeClock::with_sleep(Sleep::Waits);
        let clock_started = clock.now();
        let resolver_clock = Arc::clone(&clock);
        let (done, finished) = mpsc::channel();
        let resolver = thread::spawn(move || {
            drop(done.send(resolve_project_with_clock(&repo, resolver_clock.as_ref())));
        });
        let probe = ready.wait(Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
        let watchdog = fakes::Watchdog::group(probe);
        let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
        let mut first_poll = true;
        let resolved = loop {
            match finished.try_recv() {
                Ok(resolved) => break resolved,
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("the resolver disconnected before the fake probe deadline")
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            let interval = if first_poll {
                first_poll = false;
                Duration::from_millis(1)
            } else {
                Duration::from_millis(10)
            };
            let elapsed = clock.now().saturating_duration_since(clock_started);
            let poll = interval.min(GIT_PROBE_BOUND.saturating_sub(elapsed));
            if poll.is_zero() {
                assert!(
                    !deadline.left().is_zero(),
                    "the resolver missed the fake probe deadline"
                );
                thread::yield_now();
                continue;
            }
            let pause = poll.min(deadline.left());
            assert!(
                !pause.is_zero(),
                "the resolver missed the fake probe deadline"
            );
            let expected = clock.now() + poll;
            match clock.try_advance_when_parked(Some(expected), None, poll, pause) {
                Ok(_) | Err(Miss::NoPark) => {}
                Err(miss) => panic!("the probe parked unexpectedly: {miss}"),
            }
        };
        assert_eq!(
            clock.now().saturating_duration_since(clock_started),
            GIT_PROBE_BOUND,
            "the git probe returned at its injected-clock bound"
        );
        assert!(fakes::group_empties(
            probe,
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        ));
        fakes::within(
            "the resolver thread",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || resolver.join().unwrap(),
        );
        watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
        assert_eq!(resolved.path, expected);
        assert!(!resolved.in_repository);
        return;
    }

    fakes::within(
        "a_git_probe_that_never_exits_falls_back_to_the_launch_directory",
        Deadline::after(RERUN_OUTER), // ruling: #5187
        || {
            let temp = fakes::TempDir::new("worktree-project-never-exiting-git");
            let repo = temp.path().join("repo");
            fs::create_dir_all(repo.join("git-metadata")).unwrap();
            symlink("git-metadata", repo.join(".git")).unwrap();
            let bin = temp.path().join("bin");
            fs::create_dir_all(&bin).unwrap();
            let ready = temp.path().join("ready.fifo");
            fakes::fifo(&ready);
            let stub = bin.join("git");
            fs::write(
                &stub,
                "#!/bin/sh\nprintf '%s\\n' \"$$\" > \"$FIBER_WORKTREE_NEVER_EXITING_GIT_READY\"\nexec sleep 600\n",
            )
            .unwrap();
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
            let path = format!(
                "{}:{}",
                bin.to_str().unwrap(),
                std::env::var("PATH").unwrap_or_default()
            );
            let name = module_path!().split_once("::").unwrap().1;
            let out = fakes::rerun_prepared(
                &format!("{name}::a_git_probe_that_never_exits_falls_back_to_the_launch_directory"),
                &[
                    (CHILD, "1"),
                    (REPO, repo.to_str().unwrap()),
                    (READY, ready.to_str().unwrap()),
                    (
                        "FIBER_WORKTREE_NEVER_EXITING_GIT_READY",
                        ready.to_str().unwrap(),
                    ),
                    ("PATH", path.as_str()),
                ],
                Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
                |_| {},
            );
            assert!(
                out.status.success(),
                "the never-exiting probe must return the fallback:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        },
    );
}

#[test]
fn an_empty_git_directory_falls_back_to_the_launch_directory() {
    // A `.git` directory without the bare markers is not a repository git
    // accepts, so the fallback decides: the launch directory itself with
    // no repository, exactly as `rev-parse` reports.
    let temp = fakes::TempDir::new("worktree-project-empty-git");
    let path = temp.path().join("repo");
    fs::create_dir_all(path.join(".git")).unwrap();
    let resolved = resolve_project(&path);
    assert_eq!(resolved.path, git_common_dir(&path));
    assert_eq!(resolved.path, fs::canonicalize(&path).unwrap());
    assert!(!resolved.in_repository);
}

/// Re-run a test with a logging `git` stub first on `PATH` and assert that
/// direct project discovery does not invoke it. Fixture construction happens
/// only in the parent so the child's stub cannot intercept setup git commands.
fn assert_no_git_spawn(
    test: &'static str,
    child_marker: &'static str,
    build: impl FnOnce(&fakes::TempDir) -> (PathBuf, PathBuf) + Send + 'static,
) {
    let marker = child_marker.to_owned();
    fakes::within(
        "the no-spawn re-run",
        Deadline::after(RERUN_OUTER), // ruling: #5187
        move || {
            let launch_var = format!("{marker}_LAUNCH");
            let expected_var = format!("{marker}_EXPECTED");
            let log_var = format!("{marker}_LOG");
            if std::env::var(&marker).is_ok() {
                let launch = PathBuf::from(std::env::var(&launch_var).unwrap());
                let expected = PathBuf::from(std::env::var(&expected_var).unwrap());
                let log = PathBuf::from(std::env::var(&log_var).unwrap());
                assert_eq!(resolve_project(&launch).path, expected);
                assert!(fs::read_to_string(log).unwrap_or_default().is_empty());
                return;
            }
            let temp = fakes::TempDir::new("worktree-project-no-spawn");
            let (launch, expected) = build(&temp);
            let bin = temp.path().join("bin");
            fs::create_dir_all(&bin).unwrap();
            let log = temp.path().join("git.log");
            fs::write(
                bin.join("git"),
                r#"#!/bin/sh
printf 'called\\n' >> "$FIBER_PROJECT_GIT_LOG"
PATH=${PATH#*:} exec git "$@"
"#,
            )
            .unwrap();
            fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
            let path = format!(
                "{}:{}",
                bin.to_str().unwrap(),
                std::env::var("PATH").unwrap_or_default()
            );
            let launch_text = launch.to_str().unwrap();
            let expected_text = expected.to_str().unwrap();
            let log_text = log.to_str().unwrap();
            let test_name = format!("{}::{test}", module_path!().split_once("::").unwrap().1);
            let out = fakes::rerun_prepared(
                &test_name,
                &[
                    (&marker, "1"),
                    (&launch_var, launch_text),
                    (&expected_var, expected_text),
                    (&log_var, log_text),
                    ("FIBER_PROJECT_GIT_LOG", log_text),
                    ("PATH", path.as_str()),
                ],
                Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN), // ruling: #5187
                |_| {},
            );
            assert!(
                out.status.success(),
                "no-spawn child failed:\\nstdout: {}\\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        },
    );
}

/// Create and commit the repository shared by the no-spawn fixtures.
fn committed_repo(path: &std::path::Path) {
    fs::create_dir_all(path).unwrap();
    git(path, &["init", "--quiet"]);
    fs::write(path.join("file.txt"), "x").unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "--quiet", "-m", "first"]);
}

#[test]
fn plain_repository_project_resolution_does_not_spawn_git() {
    assert_no_git_spawn(
        "plain_repository_project_resolution_does_not_spawn_git",
        "FIBER_WORKTREE_NO_SPAWN_PLAIN",
        |temp| {
            let repo = temp.path().join("repo");
            committed_repo(&repo);
            let expected = git_common_dir(&repo);
            (repo, expected)
        },
    );
}

#[test]
fn linked_worktree_project_resolution_does_not_spawn_git() {
    assert_no_git_spawn(
        "linked_worktree_project_resolution_does_not_spawn_git",
        "FIBER_WORKTREE_NO_SPAWN_LINKED",
        |temp| {
            let repo = temp.path().join("repo");
            committed_repo(&repo);
            let linked = temp.path().join("linked");
            git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "-b",
                    "linked",
                    linked.to_str().unwrap(),
                ],
            );
            let expected = git_common_dir(&linked);
            (linked, expected)
        },
    );
}

#[test]
fn the_project_is_gits_shared_directory_or_the_launch_directory() {
    let temp = fakes::TempDir::new("worktree-project");
    let plain = temp.path().join("plain");
    fs::create_dir_all(&plain).unwrap();
    assert_eq!(project(&plain), fs::canonicalize(&plain).unwrap());

    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("docs")).unwrap();
    let init = Command::new("git")
        .arg("init")
        .arg("-q")
        .arg(&repo)
        .status();
    assert!(init.unwrap().success());
    let common = fs::canonicalize(repo.join(".git")).unwrap();
    assert_eq!(project(&repo), common);
    assert_eq!(project(&repo.join("docs")), common);
}

#[test]
fn a_project_reports_whether_git_found_a_repository() {
    let temp = fakes::TempDir::new("worktree-project");
    let git = |args: &[&str], dir: &std::path::Path| {
        let init = Command::new("git").args(args).arg(dir).status();
        assert!(init.unwrap().success());
    };
    let plain = temp.path().join("plain");
    fs::create_dir_all(&plain).unwrap();
    assert!(!resolve_project(&plain).in_repository);
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("docs")).unwrap();
    git(&["init", "-q"], &repo);
    assert!(resolve_project(&repo).in_repository);
    assert!(resolve_project(&repo.join("docs")).in_repository);
    assert!(resolve_project(&repo.join(".git")).in_repository);
    let bare = temp.path().join("bare.git");
    git(&["init", "-q", "--bare"], &bare);
    assert!(resolve_project(&bare).in_repository);
}
