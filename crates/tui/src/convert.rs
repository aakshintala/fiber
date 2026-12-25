//! Converting a stored JPEG or WebP to PNG in the image child: one
//! worker runs `<fiber> image --png /dev/stdin` with the decoded file
//! bytes on stdin and answers with the PNG in base64 (`docs/tui.md`,
//! "Images").

use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, mpsc::Sender};
use std::time::Duration;

use contract::clock::Clock;
use support::clock::Parker;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::Input;
use crate::image::Convert;

/// The most standard-output bytes kept: past it the child is killed and
/// the image fails (`docs/tui.md`, "Images").
pub(crate) const OUTPUT_CAP: usize = 32 * 1024 * 1024;

/// The maximum time an image converter may read or drain its output.
pub(crate) const CONVERTER_READ_BOUND: Duration = Duration::from_secs(60);

/// The most standard-error bytes kept for the notice: past it the rest
/// is drained and dropped, so the child cannot block on a full pipe.
const STDERR_CAP: u64 = 16 * 1024;

/// The PNG signature a conversion must start with.
const PNG_SIGNATURE: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Runs the converter `argv` for `convert` on a worker thread, answering
/// once with [`Input::Converted`]: the PNG in base64, already encoded on
/// the worker, or why the image failed. Standard output past `cap` kills
/// the child and fails the image; only exit 0 with the PNG signature
/// converts, and the loop never waits on the child itself.
pub(crate) fn spawn(
    argv: &[OsString],
    convert: Convert,
    out: &Sender<Input>,
    cap: usize,
    bound: Duration,
    clock: &Arc<dyn Clock>,
) {
    let argv = argv.to_owned();
    let clock = Arc::clone(clock);
    let worker_out = out.clone();
    let fallback_out = out.clone();
    let generation = convert.generation;
    let id = convert.id;
    if let Err(error) = crate::sources::builder("tui-convert").spawn(move || {
        let result = run(&argv, &convert, cap, bound, &*clock);
        answer(&worker_out, convert.generation, convert.id, result);
    }) {
        answer(
            &fallback_out,
            generation,
            id,
            Err(format!("the converter could not start: {error}")),
        );
    }
}

/// Posts one conversion's outcome as `Input::Converted`: a closed loop
/// drops it (`docs/tui.md`, "Images").
fn answer(out: &Sender<Input>, generation: u64, id: u32, result: Result<String, String>) {
    drop(out.send(Input::Converted {
        generation,
        id,
        result,
    }));
}

/// Converts `convert`'s bytes through the child at `argv`.
fn run(
    argv: &[OsString],
    convert: &Convert,
    cap: usize,
    bound: Duration,
    clock: &dyn Clock,
) -> Result<String, String> {
    let bytes = STANDARD
        .decode(&convert.data)
        .map_err(|error| format!("the image is not base64: {error}"))?;
    let Some((program, rest)) = argv.split_first() else {
        return Err("no program converts images".to_owned());
    };
    let mut child = support::spawn::spawn(
        Command::new(program)
            .args(rest)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .map_err(|error| format!("the converter could not start: {error}"))?;
    let (stdin, stdout, stderr) =
        match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
            (Some(stdin), Some(stdout), Some(stderr)) => (stdin, stdout, stderr),
            _ => {
                stop_group(&mut child);
                return Err("the converter kept its stdio".to_owned());
            }
        };
    let deadline = clock.now() + bound;
    std::thread::scope(|scope| {
        let mut stdin_task = Some(scope.spawn(move || {
            // A broken pipe means the child died or refused early: its
            // exit and stderr say why.
            let mut stdin = stdin;
            drop(stdin.write_all(&bytes).and_then(|()| stdin.flush()));
        }));
        let mut stdout_task = Some(scope.spawn(move || {
            let mut stdout = stdout;
            let mut out = Vec::new();
            let limit = u64::try_from(cap.saturating_add(1)).unwrap_or(u64::MAX);
            (&mut stdout).take(limit).read_to_end(&mut out).map(|_| out)
        }));
        let mut stderr_task = Some(scope.spawn(move || {
            let mut stderr = stderr;
            // The retained stderr is capped, and the rest is drained and
            // dropped, so the child cannot block on a full pipe.
            let mut retained = Vec::new();
            let read = (&mut stderr)
                .take(STDERR_CAP)
                .read_to_end(&mut retained)
                .and_then(|_| std::io::copy(&mut stderr, &mut std::io::sink()).map(|_| ()));
            (retained, read)
        }));
        let mut out = None;
        let mut retained = None;
        let mut status = None;
        let mut failure = None;
        let parker = Parker::new();
        loop {
            if stdout_task.as_ref().is_some_and(|task| task.is_finished()) {
                let task = match stdout_task.take() {
                    Some(task) => task,
                    None => {
                        failure = Some("the converter could not be read".to_owned());
                        break;
                    }
                };
                match task.join() {
                    Ok(Ok(bytes)) if bytes.len() <= cap => out = Some(bytes),
                    Ok(Ok(_)) => {
                        failure = Some(format!("the converted image is over {cap} bytes"));
                    }
                    Ok(Err(_)) | Err(_) => {
                        failure = Some("the converter could not be read".to_owned());
                    }
                }
            }
            if stderr_task.as_ref().is_some_and(|task| task.is_finished()) {
                let task = match stderr_task.take() {
                    Some(task) => task,
                    None => {
                        failure = Some("the converter could not be read".to_owned());
                        break;
                    }
                };
                match task.join() {
                    Ok((bytes, Ok(()))) => retained = Some(bytes),
                    Ok((_, Err(_))) | Err(_) => {
                        failure = Some("the converter could not be read".to_owned());
                    }
                }
            }
            if stdin_task.as_ref().is_some_and(|task| task.is_finished()) {
                let task = match stdin_task.take() {
                    Some(task) => task,
                    None => {
                        failure = Some("the converter could not be read".to_owned());
                        break;
                    }
                };
                if task.join().is_err() {
                    failure = Some("the converter could not be read".to_owned());
                }
            }
            if failure.is_some() {
                break;
            }
            if status.is_none() {
                match child.try_wait() {
                    Ok(Some(done)) => status = Some(done),
                    Ok(None) => {}
                    Err(_) => {
                        failure = Some("image conversion failed".to_owned());
                        break;
                    }
                }
            }
            if status.is_some() && out.is_some() && retained.is_some() && stdin_task.is_none() {
                break;
            }
            if clock.now() >= deadline {
                failure = Some("the converter could not be read".to_owned());
                break;
            }
            parker.park_polled(clock, Some(deadline), Some(Duration::from_millis(10)), 0);
        }
        if failure.is_some() {
            stop_group(&mut child);
        }
        if let Some(task) = stdout_task.take() {
            drop(task.join());
        }
        if let Some(task) = stderr_task.take() {
            drop(task.join());
        }
        if let Some(task) = stdin_task.take()
            && task.join().is_err()
            && failure.is_none()
        {
            failure = Some("the converter could not be read".to_owned());
        }
        if let Some(failure) = failure {
            return Err(failure);
        }
        let Some(status) = status else {
            return Err("image conversion failed".to_owned());
        };
        let Some(out) = out else {
            return Err("the converter could not be read".to_owned());
        };
        let Some(retained) = retained else {
            return Err("the converter could not be read".to_owned());
        };
        if !status.success() {
            let reason = String::from_utf8_lossy(&retained);
            let reason = reason.trim_end();
            if reason.is_empty() {
                return Err("image conversion failed".to_owned());
            }
            return Err(reason.to_owned());
        }
        if !out.starts_with(PNG_SIGNATURE) {
            return Err("the conversion was not a PNG image".to_owned());
        }
        Ok(STANDARD.encode(&out))
    })
}

/// Kills and reaps the converter's process group, including descendants that
/// may still hold one of its pipes open.
fn stop_group(child: &mut Child) {
    match support::group::signal(child.id(), rustix::process::Signal::KILL) {
        Ok(()) | Err(_) => {}
    }
    match child.kill() {
        Ok(()) | Err(_) => {}
    }
    match child.wait() {
        Ok(_) | Err(_) => {}
    }
}

#[cfg(test)]
#[path = "convert_tests.rs"]
pub(crate) mod tests;
