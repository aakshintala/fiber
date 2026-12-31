use std::collections::HashMap;
use std::io::Read as _;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn stop_child(id: String, mut child: Child) -> contract::keeper::HostError {
    let kill = child.kill();
    let wait = child.wait();
    let io = match (kill, wait) {
        (Ok(()), Ok(_)) => "stdout was not piped".to_owned(),
        (Err(kill), Ok(_)) => format!("stdout was not piped; child kill failed: {kill}"),
        (Ok(()), Err(wait)) => format!("stdout was not piped; child wait failed: {wait}"),
        (Err(kill), Err(wait)) => {
            format!("stdout was not piped; child kill failed: {kill}; wait failed: {wait}")
        }
    };
    contract::keeper::HostError { id, io }
}

/// A process-backed command host for tests that need real child processes.
pub struct CommandHost {
    pgids: Mutex<HashMap<String, u32>>,
    stdin: Mutex<HashMap<String, std::process::ChildStdin>>,
    actions: Option<Arc<Mutex<Vec<&'static str>>>>,
    fail_adopt: Option<Arc<AtomicBool>>,
    piped_stdin: bool,
    wait_before_return: bool,
}

impl CommandHost {
    /// Creates a host with null stdin and no action recording.
    pub fn new() -> Self {
        Self {
            pgids: Mutex::new(HashMap::new()),
            stdin: Mutex::new(HashMap::new()),
            actions: None,
            fail_adopt: None,
            piped_stdin: false,
            wait_before_return: false,
        }
    }

    /// Records lifecycle operations in the supplied shared list.
    pub fn with_actions(mut self, actions: Arc<Mutex<Vec<&'static str>>>) -> Self {
        self.actions = Some(actions);
        self
    }

    /// Makes `adopt` fail when the supplied flag is set.
    pub fn with_fail_adopt(mut self, fail: Arc<AtomicBool>) -> Self {
        self.fail_adopt = Some(fail);
        self
    }

    /// Keeps child stdin piped so stop can close it, matching the jobs rig.
    pub fn with_piped_stdin(mut self) -> Self {
        self.piped_stdin = true;
        self
    }

    /// Waits for the child to exit and be reaped before returning from `start`.
    pub fn with_wait_before_return(mut self) -> Self {
        self.wait_before_return = true;
        self
    }

    fn record(&self, action: &'static str) {
        if let Some(actions) = &self.actions {
            lock(actions).push(action);
        }
    }
}

impl Default for CommandHost {
    fn default() -> Self {
        Self::new()
    }
}

impl contract::keeper::CommandHost for CommandHost {
    fn start(
        &self,
        spec: contract::keeper::Spawn,
        events: std::sync::mpsc::SyncSender<contract::keeper::HostEvent>,
    ) -> Result<contract::keeper::Started, contract::keeper::HostError> {
        use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
        let id = spec.id.clone();
        self.record("start");
        let mut command = Command::new(spec.program);
        command.args(spec.args).current_dir(spec.cwd).envs(spec.env);
        command
            .stdin(if self.piped_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped());
        command.process_group(0);
        let mut child = command
            .spawn()
            .map_err(|error| contract::keeper::HostError {
                id: id.clone(),
                io: error.to_string(),
            })?;
        let pgid = child.id();
        let Some(start_time) = support::group::start_time(pgid) else {
            return Err(stop_child(id, child));
        };
        lock(&self.pgids).insert(id.clone(), pgid);
        if let Some(stdin) = child.stdin.take() {
            lock(&self.stdin).insert(id.clone(), stdin);
        }
        let Some(mut stdout) = child.stdout.take() else {
            let error = stop_child(id.clone(), child);
            lock(&self.pgids).remove(&id);
            lock(&self.stdin).remove(&id);
            return Err(error);
        };
        let out_events = events.clone();
        let reader = std::thread::spawn(move || {
            let mut bytes = [0u8; 8192];
            loop {
                match stdout.read(&mut bytes) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        let Some(output) = bytes.get(..count) else {
                            break;
                        };
                        if out_events
                            .send(contract::keeper::HostEvent::Output {
                                stream: contract::keeper::Stream::Out,
                                bytes: output.to_vec(),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });
        if self.wait_before_return {
            let status = child.wait().map_err(|error| contract::keeper::HostError {
                id: id.clone(),
                io: error.to_string(),
            })?;
            if reader.join().is_err() {
                return Err(contract::keeper::HostError {
                    id,
                    io: "stdout reader panicked".into(),
                });
            }
            if let Some(actions) = self.actions.clone() {
                lock(&actions).push("exit");
            }
            events
                .send(contract::keeper::HostEvent::Exit(contract::keeper::Exit {
                    code: status.code(),
                    signal: status.signal(),
                    timed_out: false,
                    output_cap: false,
                    stopped: false,
                    output_write_failure: None,
                }))
                .map_err(|_| contract::keeper::HostError {
                    id: id.clone(),
                    io: "exit receiver closed".into(),
                })?;
        } else {
            let actions = self.actions.clone();
            std::thread::spawn(move || {
                if let Ok(status) = child.wait() {
                    if reader.join().is_err() {
                        return;
                    }
                    if let Some(actions) = actions {
                        lock(&actions).push("exit");
                    }
                    let _sent =
                        events.send(contract::keeper::HostEvent::Exit(contract::keeper::Exit {
                            code: status.code(),
                            signal: status.signal(),
                            timed_out: false,
                            output_cap: false,
                            stopped: false,
                            output_write_failure: None,
                        }));
                }
            });
        }
        Ok(contract::keeper::Started { pgid, start_time })
    }

    fn stop(&self, id: &str) -> bool {
        self.record("stop");
        let Some(pgid) = lock(&self.pgids).get(id).copied() else {
            return false;
        };
        lock(&self.stdin).remove(id);
        support::group::signal(pgid, rustix::process::Signal::TERM).is_ok()
    }

    fn write(&self, id: &str, _text: &str) -> Result<(), contract::keeper::HostError> {
        Err(contract::keeper::HostError {
            id: id.into(),
            io: "test host has no terminal".into(),
        })
    }

    fn adopt(
        &self,
        id: &str,
        _job_id: &contract::JobId,
        _output_path: &std::path::Path,
        _errors_path: Option<&std::path::Path>,
        _lines: bool,
    ) -> Result<(), contract::keeper::HostError> {
        self.record("adopt");
        if self
            .fail_adopt
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            Err(contract::keeper::HostError {
                id: id.into(),
                io: "adopt failed".into(),
            })
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contract::keeper::CommandHost as _;

    #[test]
    fn adopt_can_be_configured_to_fail() {
        let host = CommandHost::new().with_fail_adopt(Arc::new(AtomicBool::new(true)));
        let error = host
            .adopt(
                "c_command_host",
                &contract::JobId("j_command_host".into()),
                std::path::Path::new("output"),
                None,
                false,
            )
            .unwrap_err();

        assert_eq!(error.id, "c_command_host");
        assert_eq!(error.io, "adopt failed");
    }

    #[test]
    fn write_without_a_terminal_returns_an_error() {
        let host = CommandHost::new();
        let error = host.write("c_command_host", "input").unwrap_err();

        assert_eq!(error.id, "c_command_host");
        assert_eq!(error.io, "test host has no terminal");
    }

    #[test]
    fn configured_wait_reaps_child_before_start_returns() {
        let actions = Arc::new(Mutex::new(Vec::new()));
        let host = CommandHost::new()
            .with_actions(Arc::clone(&actions))
            .with_wait_before_return();
        let (events_tx, events_rx) = std::sync::mpsc::sync_channel(1);
        host.start(
            contract::keeper::Spawn {
                id: "c_wait_before_return".into(),
                program: "/usr/bin/true".into(),
                args: Vec::new(),
                cwd: std::env::current_dir().unwrap(),
                env: Vec::new(),
                stdin: contract::keeper::HostStdin::Null,
                timeout_ms: None,
                output_cap: 0,
                sandbox: None,
            },
            events_tx,
        )
        .unwrap();

        assert_eq!(*actions.lock().unwrap(), ["start", "exit"]);
        assert!(matches!(
            events_rx.try_recv().unwrap(),
            contract::keeper::HostEvent::Exit(_)
        ));
    }

    #[test]
    fn child_output_and_lifecycle_actions_keep_the_host_order() {
        let actions = Arc::new(Mutex::new(Vec::new()));
        let host = CommandHost::new()
            .with_actions(Arc::clone(&actions))
            .with_piped_stdin();
        let (events_tx, events_rx) = std::sync::mpsc::sync_channel(4);
        let id = "c_command_host".to_owned();
        let started = host
            .start(
                contract::keeper::Spawn {
                    id: id.clone(),
                    program: "/bin/sh".into(),
                    args: vec!["-c".into(), "printf ready; exec sleep 60".into()],
                    cwd: std::env::current_dir().unwrap(),
                    env: Vec::new(),
                    stdin: contract::keeper::HostStdin::Null,
                    timeout_ms: None,
                    output_cap: 0,
                    sandbox: None,
                },
                events_tx,
            )
            .unwrap();
        let watchdog = fakes::Watchdog::group(started.pgid);
        host.adopt(
            &id,
            &contract::JobId("j_command_host".into()),
            std::path::Path::new("/tmp/command-host-output"),
            None,
            false,
        )
        .unwrap();

        let deadline = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN);
        let output = match deadline
            .recv(&events_rx)
            .expect("the child emits its output")
        {
            contract::keeper::HostEvent::Output { stream, bytes } => {
                assert_eq!(stream, contract::keeper::Stream::Out);
                bytes
            }
            contract::keeper::HostEvent::Exit(_) => panic!("output precedes child exit"),
        };
        assert_eq!(output, b"ready");
        assert!(host.stop(&id));
        let deadline = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN);
        assert!(matches!(
            deadline
                .recv(&events_rx)
                .expect("the child reports its end"),
            contract::keeper::HostEvent::Exit(_)
        ));
        watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));

        // The fake preserves the replaced host's action order (`docs/testing/fakes.md`, "Fakes").
        assert_eq!(*actions.lock().unwrap(), ["start", "adopt", "stop", "exit"]);
    }
}
