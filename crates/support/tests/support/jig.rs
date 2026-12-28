//! Shared built-jig discovery, freshness and first-exec warm-up.
use super::{MUST_SUCCEED_WITHIN, Watchdog, group_empties};
use rustix::process::Signal;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use support::deadline::Deadline;

const JIG_START_WITHIN: Duration = Duration::from_secs(50);

pub(crate) fn executable(name: &str) -> PathBuf {
    let executable = std::env::current_exe().expect("the test executable knows its path");
    let path = example_directory(&executable)
        .expect("Cargo test executable layout")
        .join(name);
    assert_jig_fresh(&path);
    warm_up(&path);
    path
}

// Keep this resolver aligned with `fakes::example_directory` in
// `crates/fakes/src/lib.rs` without adding a workspace dependency to support.
pub(crate) fn example_directory(executable: &Path) -> Option<PathBuf> {
    let executable_dir = executable.parent()?;
    match executable_dir.file_name()? {
        name if name == "deps" => Some(executable_dir.parent()?.join("examples")),
        name if name == "out" => {
            let hash_dir = executable_dir.parent()?;
            let package_or_build_dir = hash_dir.parent()?;
            let enclosing_dir = package_or_build_dir.parent()?;
            let build_dir = if enclosing_dir.file_name()? == "build" {
                enclosing_dir
            } else if package_or_build_dir.file_name()? == "build" {
                package_or_build_dir
            } else {
                return None;
            };
            Some(build_dir.parent()?.join("examples"))
        }
        _ => None,
    }
}

// debt: ceiling two jig-freshness implementations, one in each crate. Upgrade trigger: a third
// copy is needed; consolidate without restoring support's fakes dev edge.
/// Refuses a framing jig older than any source listed in its Cargo dep-info.
pub(crate) fn assert_jig_fresh(binary: &Path) {
    let Some(stale) = stale_evidence(binary) else {
        return;
    };
    panic!(
        "stale jig binary {}: {} is not older than the binary, missing, or unreadable; rebuild the examples with `cargo build --examples`",
        binary.display(),
        stale.display()
    );
}

// debt: ceiling two jig-freshness implementations, one in each crate. Upgrade trigger: a third
// copy is needed; consolidate without restoring support's fakes dev edge.
fn stale_evidence(binary: &Path) -> Option<PathBuf> {
    let mut dep_info_name = binary.file_name()?.to_owned();
    dep_info_name.push(".d");
    let dep_info = binary.with_file_name(dep_info_name);
    let text = match std::fs::read_to_string(&dep_info) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some(dep_info),
    };
    let dependencies = match dep_info_dependencies(&text) {
        Some(dependencies) => dependencies,
        None => return Some(dep_info),
    };
    let binary_mtime = std::fs::metadata(binary)
        .and_then(|metadata| metadata.modified())
        .ok()?;
    for dependency in dependencies {
        let dependency = PathBuf::from(dependency);
        if dependency
            .components()
            .any(|component| component.as_os_str() == ".git")
        {
            continue;
        }
        let stale = match std::fs::metadata(&dependency).and_then(|metadata| metadata.modified()) {
            Ok(modified) => modified >= binary_mtime,
            Err(_) => true,
        };
        if stale {
            return Some(dependency);
        }
    }
    None
}

// debt: ceiling two jig-freshness implementations, one in each crate. Upgrade trigger: a third
// copy is needed; consolidate without restoring support's fakes dev edge.
fn dep_info_dependencies(text: &str) -> Option<Vec<String>> {
    let rule = text
        .lines()
        .take_while(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let (target, dependencies) = rule.split_once(':')?;
    if target.trim().is_empty() {
        return None;
    }
    let dependencies = make_words(dependencies);
    if dependencies.is_empty() {
        return None;
    }
    Some(dependencies)
}

// debt: ceiling two jig-freshness implementations, one in each crate. Upgrade trigger: a third
// copy is needed; consolidate without restoring support's fakes dev edge.
fn make_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut escaped = false;
    for ch in input.chars() {
        if escaped {
            word.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch.is_whitespace() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        } else {
            word.push(ch);
        }
    }
    if escaped {
        word.push('\\');
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

fn warm_up(path: &Path) {
    let child = Command::new(path)
        .arg("--bogus")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("the jig starts for warm-up");
    let group = child.id();
    let watchdog = Watchdog::group(group);
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let _sent = done.send(child.wait_with_output());
    });
    let output = match Deadline::after(JIG_START_WITHIN) // ruling: #5455
        .recv(&finished)
    {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => panic!("collecting framing jig warm-up output: {error}"),
        Err(_) => {
            let _killed = support::group::signal(group, Signal::KILL);
            let reaped = Deadline::after(MUST_SUCCEED_WITHIN).recv(&finished).is_ok();
            panic!("the jig did not start within {JIG_START_WITHIN:?} (reaped: {reaped})");
        }
    };
    assert!(
        group_empties(group, Deadline::after(MUST_SUCCEED_WITHIN)),
        "the jig warm-up left its process group behind"
    );
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
    assert_eq!(output.status.code(), Some(2));
}
