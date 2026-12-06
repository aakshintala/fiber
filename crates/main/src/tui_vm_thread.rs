//! One TUI extension's Lua VM, confined to its worker thread.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use contract::clock::Clock;
use extensions::{
    CommandRejection, FocusRejection, KeyBinding, KeyForm, KeyRejection, LayoutRect, RenderOut,
    Span, TuiCommand, TuiVm,
};
use serde_json::Value;

/// Registration data copied from a VM before its worker starts taking calls.
#[derive(Debug, Clone)]
pub(crate) struct Registration {
    pub(crate) slots: BTreeMap<String, Duration>,
    pub(crate) click_timeouts: BTreeMap<String, Duration>,
    pub(crate) animate: BTreeMap<String, Duration>,
    pub(crate) key_bindings: Vec<KeyBinding>,
    pub(crate) key_timeouts: BTreeMap<String, Duration>,
    pub(crate) key_rejections: Vec<KeyRejection>,
    pub(crate) commands: Vec<TuiCommand>,
    pub(crate) command_timeouts: BTreeMap<String, Duration>,
    pub(crate) command_rejections: Vec<CommandRejection>,
    pub(crate) focus_timeout: Option<Duration>,
    pub(crate) focus_rejections: Vec<FocusRejection>,
}

impl Registration {
    fn read(vm: &TuiVm) -> Self {
        let slots = vm.slots();
        let animate = slots
            .keys()
            .filter_map(|slot| vm.animate(slot).map(|interval| (slot.clone(), interval)))
            .collect();
        let key_bindings = vm.key_bindings();
        let key_timeouts = key_bindings
            .iter()
            .filter_map(|binding| match &binding.form {
                KeyForm::Run { timeout } => Some((binding.raw.clone(), *timeout)),
                KeyForm::Action { .. } => None,
            })
            .collect();
        Self {
            slots,
            click_timeouts: vm.click_timeouts(),
            animate,
            key_bindings,
            key_timeouts,
            key_rejections: vm.key_rejections(),
            commands: vm.commands(),
            command_timeouts: vm.command_timeouts(),
            command_rejections: vm.command_rejections(),
            focus_timeout: vm.focus_timeout(),
            focus_rejections: vm.focus_rejections(),
        }
    }
}

/// A synchronous handle to one worker-owned VM. Dropping it disconnects the
/// request channel and detaches the worker; it never joins the VM thread.
pub(crate) struct VmThread {
    requests: Option<Sender<Request>>,
    worker: Option<JoinHandle<()>>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for VmThread {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("VmThread").finish()
    }
}

/// A timeout that the VM answered is distinct from a worker abandoned by the
/// terminal after it stopped answering.
#[derive(Debug)]
pub(crate) enum CallError {
    Vm(extensions::Error),
    Abandoned,
}

#[derive(Debug)]
pub(crate) enum SpawnError {
    Load(extensions::Error),
    Abandoned { extension: String },
}

struct Request {
    call: Call,
    timeout: Duration,
    reply: Sender<Message>,
}

enum Call {
    Render {
        slot: String,
        session_id: Option<String>,
        input: Value,
        width: u16,
    },
    Layout {
        session_id: Option<String>,
        input: Value,
        width: u16,
    },
    Animated {
        slot: String,
        session_id: Option<String>,
        input: Value,
        width: u16,
        frame: u64,
        now: u64,
    },
    Key {
        raw: String,
        session_id: String,
    },
    Click {
        slot: String,
        id: String,
        session_id: Option<String>,
    },
    Focus {
        session_id: Option<String>,
    },
    Command {
        name: String,
        session_id: Option<String>,
        args: String,
    },
}

enum Message {
    Started(Option<Instant>),
    NeedBuiltin(BuiltinRequest),
    Done(Result<Output, extensions::Error>),
}

enum LoadMessage {
    Started(Option<Instant>),
    Finished(Box<Result<Registration, extensions::Error>>),
}

enum BuiltinRequest {
    Lines {
        input: Value,
        width: u16,
        reply: Sender<Vec<Vec<Span>>>,
    },
    Layout {
        input: Value,
        width: u16,
        reply: Sender<Vec<(String, LayoutRect)>>,
    },
}

enum Output {
    Lines(Vec<Vec<Span>>),
    Layout(Vec<(String, LayoutRect)>),
    Animated(RenderOut),
    Boolean(bool),
    Unit,
}

type LayoutBuiltin<'a> = dyn Fn(&Value, u16) -> Vec<(String, LayoutRect)> + 'a;

impl From<extensions::Error> for SpawnError {
    fn from(error: extensions::Error) -> Self {
        Self::Load(error)
    }
}

impl VmThread {
    /// Starts the worker, loads its VM there, and returns only copied
    /// registration data to the calling thread.
    pub(crate) fn spawn(
        name: &str,
        read_source: impl FnOnce() -> Result<String, extensions::Error> + Send + 'static,
        clock: Arc<dyn Clock>,
    ) -> Result<(Self, Registration), SpawnError> {
        let timeout = TuiVm::load_timeout();
        let deadline = clock.now().checked_add(timeout);
        let (requests_tx, requests_rx) = mpsc::channel();
        let (loaded_tx, loaded_rx) = mpsc::sync_channel(1);
        let worker_clock = Arc::clone(&clock);
        let extension = name.to_owned();
        let thread_name = format!("fiber-tui-vm-{extension}");
        let worker = thread::Builder::new()
            .name(thread_name)
            .spawn(move || run_vm(extension, read_source, worker_clock, requests_rx, loaded_tx))
            .map_err(|error| SpawnError::Load(extensions::Error::CaseDriver(error)))?;
        let registration = match wait_for_load(&loaded_rx, clock.as_ref(), timeout, deadline, name)
        {
            Ok(registration) => registration,
            Err(error) => {
                drop(requests_tx);
                drop(worker);
                return Err(error);
            }
        };
        Ok((
            Self {
                requests: Some(requests_tx),
                worker: Some(worker),
                clock,
            },
            registration,
        ))
    }

    /// The built-in renderer runs on the caller thread while the VM waits
    /// for its reply; it must not re-enter this handle.
    pub(crate) fn call(
        &mut self,
        timeout: Duration,
        slot: &str,
        session_id: Option<&str>,
        input: &Value,
        width: u16,
        builtin: &dyn Fn(&Value, u16) -> Vec<Vec<Span>>,
    ) -> Result<Vec<Vec<Span>>, CallError> {
        let output = self.request(
            Call::Render {
                slot: slot.to_owned(),
                session_id: session_id.map(str::to_owned),
                input: input.clone(),
                width,
            },
            timeout,
            |request| {
                if let BuiltinRequest::Lines {
                    input,
                    width,
                    reply,
                } = request
                {
                    drop(reply.send(builtin(&input, width)));
                }
            },
        )?;
        match output {
            Output::Lines(lines) => Ok(lines),
            Output::Layout(_) | Output::Animated(_) | Output::Boolean(_) | Output::Unit => {
                Err(unexpected_reply())
            }
        }
    }

    /// The built-in layout runs on the caller thread while the VM waits
    /// for its reply; it must not re-enter this handle.
    pub(crate) fn call_layout(
        &mut self,
        timeout: Duration,
        session_id: Option<&str>,
        input: &Value,
        width: u16,
        builtin: &LayoutBuiltin<'_>,
    ) -> Result<Vec<(String, LayoutRect)>, CallError> {
        let output = self.request(
            Call::Layout {
                session_id: session_id.map(str::to_owned),
                input: input.clone(),
                width,
            },
            timeout,
            |request| {
                if let BuiltinRequest::Layout {
                    input,
                    width,
                    reply,
                } = request
                {
                    drop(reply.send(builtin(&input, width)));
                }
            },
        )?;
        match output {
            Output::Layout(regions) => Ok(regions),
            Output::Lines(_) | Output::Animated(_) | Output::Boolean(_) | Output::Unit => {
                Err(unexpected_reply())
            }
        }
    }

    /// The built-in renderer runs on the caller thread while the VM waits
    /// for its reply; it must not re-enter this handle.
    #[allow(
        clippy::too_many_arguments,
        reason = "the frame and wall time travel with one animated callback"
    )]
    pub(crate) fn call_animated(
        &mut self,
        timeout: Duration,
        slot: &str,
        session_id: Option<&str>,
        input: &Value,
        width: u16,
        frame: u64,
        now: u64,
        builtin: &dyn Fn(&Value, u16) -> Vec<Vec<Span>>,
    ) -> Result<RenderOut, CallError> {
        let output = self.request(
            Call::Animated {
                slot: slot.to_owned(),
                session_id: session_id.map(str::to_owned),
                input: input.clone(),
                width,
                frame,
                now,
            },
            timeout,
            |request| {
                if let BuiltinRequest::Lines {
                    input,
                    width,
                    reply,
                } = request
                {
                    drop(reply.send(builtin(&input, width)));
                }
            },
        )?;
        match output {
            Output::Animated(rendered) => Ok(rendered),
            Output::Lines(_) | Output::Layout(_) | Output::Boolean(_) | Output::Unit => {
                Err(unexpected_reply())
            }
        }
    }

    pub(crate) fn run_key(
        &mut self,
        timeout: Duration,
        raw: &str,
        session_id: &str,
    ) -> Result<bool, CallError> {
        let output = self.request(
            Call::Key {
                raw: raw.to_owned(),
                session_id: session_id.to_owned(),
            },
            timeout,
            drop_builtin,
        )?;
        match output {
            Output::Boolean(handled) => Ok(handled),
            Output::Lines(_) | Output::Layout(_) | Output::Animated(_) | Output::Unit => {
                Err(unexpected_reply())
            }
        }
    }

    pub(crate) fn run_click(
        &mut self,
        timeout: Duration,
        slot: &str,
        id: &str,
        session_id: Option<&str>,
    ) -> Result<bool, CallError> {
        let output = self.request(
            Call::Click {
                slot: slot.to_owned(),
                id: id.to_owned(),
                session_id: session_id.map(str::to_owned),
            },
            timeout,
            drop_builtin,
        )?;
        match output {
            Output::Boolean(handled) => Ok(handled),
            Output::Lines(_) | Output::Layout(_) | Output::Animated(_) | Output::Unit => {
                Err(unexpected_reply())
            }
        }
    }

    pub(crate) fn run_focus(
        &mut self,
        timeout: Duration,
        session_id: Option<&str>,
    ) -> Result<(), CallError> {
        let output = self.request(
            Call::Focus {
                session_id: session_id.map(str::to_owned),
            },
            timeout,
            drop_builtin,
        )?;
        match output {
            Output::Unit => Ok(()),
            Output::Lines(_) | Output::Layout(_) | Output::Animated(_) | Output::Boolean(_) => {
                Err(unexpected_reply())
            }
        }
    }

    pub(crate) fn run_command(
        &mut self,
        timeout: Duration,
        name: &str,
        session_id: Option<&str>,
        args: &str,
    ) -> Result<(), CallError> {
        let output = self.request(
            Call::Command {
                name: name.to_owned(),
                session_id: session_id.map(str::to_owned),
                args: args.to_owned(),
            },
            timeout,
            drop_builtin,
        )?;
        match output {
            Output::Unit => Ok(()),
            Output::Lines(_) | Output::Layout(_) | Output::Animated(_) | Output::Boolean(_) => {
                Err(unexpected_reply())
            }
        }
    }

    fn request(
        &mut self,
        call: Call,
        timeout: Duration,
        mut serve_builtin: impl FnMut(BuiltinRequest),
    ) -> Result<Output, CallError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        let request = Request {
            call,
            timeout,
            reply: reply_tx,
        };
        let sent = self
            .requests
            .as_ref()
            .is_some_and(|requests| requests.send(request).is_ok());
        if !sent {
            self.detach();
            return Err(CallError::Vm(extensions::Error::TuiOff));
        }

        let mut started = false;
        let mut deadline = None;
        loop {
            // A result already in the channel wins a simultaneous deadline
            // wake; otherwise the callback's deadline ends this wait.
            match reply_rx.try_recv() {
                Ok(message) => {
                    if let Some(done) =
                        self.receive(message, &mut started, &mut deadline, &mut serve_builtin)
                    {
                        return done;
                    }
                    continue;
                }
                Err(TryRecvError::Disconnected) => {
                    self.detach();
                    return Err(CallError::Vm(extensions::Error::TuiOff));
                }
                Err(TryRecvError::Empty) => {}
            }

            if started && let Some(at) = deadline {
                let remaining = at.saturating_duration_since(self.clock.now());
                if remaining.is_zero() {
                    return self.deadline_missed(&reply_rx);
                }
                #[allow(
                    clippy::disallowed_methods,
                    reason = "the terminal bounds its wait for one synchronous TUI VM reply by the injected call deadline"
                )]
                let received = reply_rx.recv_timeout(remaining);
                match received {
                    Ok(message) => {
                        if let Some(done) =
                            self.receive(message, &mut started, &mut deadline, &mut serve_builtin)
                        {
                            return done;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        return self.deadline_missed(&reply_rx);
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        self.detach();
                        return Err(CallError::Vm(extensions::Error::TuiOff));
                    }
                }
            } else {
                match reply_rx.recv() {
                    Ok(message) => {
                        if let Some(done) =
                            self.receive(message, &mut started, &mut deadline, &mut serve_builtin)
                        {
                            return done;
                        }
                    }
                    Err(_) => {
                        self.detach();
                        return Err(CallError::Vm(extensions::Error::TuiOff));
                    }
                }
            }
        }
    }

    fn receive(
        &mut self,
        message: Message,
        started: &mut bool,
        deadline: &mut Option<Instant>,
        serve_builtin: &mut impl FnMut(BuiltinRequest),
    ) -> Option<Result<Output, CallError>> {
        match message {
            Message::Started(at) => {
                *started = true;
                *deadline = at;
                None
            }
            Message::NeedBuiltin(request) => {
                serve_builtin(request);
                None
            }
            Message::Done(result) => Some(result.map_err(CallError::Vm)),
        }
    }

    fn deadline_missed(&mut self, replies: &Receiver<Message>) -> Result<Output, CallError> {
        // A result already queued when the deadline fires wins the wake.
        // Every other late message means the terminal must abandon the worker.
        if let Ok(Message::Done(result)) = replies.try_recv() {
            return result.map_err(CallError::Vm);
        }
        self.abandon();
        Err(CallError::Abandoned)
    }

    fn abandon(&mut self) {
        self.detach();
    }

    fn detach(&mut self) {
        self.requests.take();
        self.worker.take();
    }
}

impl Drop for VmThread {
    fn drop(&mut self) {
        self.detach();
    }
}

fn drop_builtin(_request: BuiltinRequest) {}

fn unexpected_reply() -> CallError {
    CallError::Vm(extensions::Error::TuiRegistration(
        "the TUI VM thread returned an unexpected result".to_owned(),
    ))
}

fn wait_for_load(
    loaded: &Receiver<LoadMessage>,
    clock: &dyn Clock,
    timeout: Duration,
    mut deadline: Option<Instant>,
    extension: &str,
) -> Result<Registration, SpawnError> {
    loop {
        match loaded.try_recv() {
            Ok(message) => {
                if let Some(result) = apply_load_message(message, &mut deadline) {
                    return result;
                }
                continue;
            }
            Err(TryRecvError::Disconnected) => {
                return Err(SpawnError::Load(extensions::Error::TuiRegistration(
                    "the TUI VM thread exited during load".to_owned(),
                )));
            }
            Err(TryRecvError::Empty) => {}
        }

        let remaining = deadline
            .map(|at| at.saturating_duration_since(clock.now()))
            .unwrap_or(timeout);
        if remaining.is_zero() {
            return Err(SpawnError::Abandoned {
                extension: extension.to_owned(),
            });
        }
        #[allow(
            clippy::disallowed_methods,
            reason = "the terminal bounds its synchronous TUI VM load wait by the injected loading deadline"
        )]
        let received = loaded.recv_timeout(remaining);
        match received {
            Ok(message) => {
                if let Some(result) = apply_load_message(message, &mut deadline) {
                    return result;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => match loaded.try_recv() {
                Ok(message) => {
                    if let Some(result) = apply_load_message(message, &mut deadline) {
                        return result;
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    return Err(SpawnError::Load(extensions::Error::TuiRegistration(
                        "the TUI VM thread exited during load".to_owned(),
                    )));
                }
                Err(TryRecvError::Empty) => {
                    return Err(SpawnError::Abandoned {
                        extension: extension.to_owned(),
                    });
                }
            },
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(SpawnError::Load(extensions::Error::TuiRegistration(
                    "the TUI VM thread exited during load".to_owned(),
                )));
            }
        }
    }
}

fn apply_load_message(
    message: LoadMessage,
    deadline: &mut Option<Instant>,
) -> Option<Result<Registration, SpawnError>> {
    match message {
        LoadMessage::Started(worker_deadline) => {
            *deadline = match (*deadline, worker_deadline) {
                (Some(caller), Some(worker)) => Some(caller.min(worker)),
                (Some(caller), None) => Some(caller),
                (None, Some(worker)) => Some(worker),
                (None, None) => None,
            };
            None
        }
        LoadMessage::Finished(result) => match *result {
            Ok(registration) => Some(Ok(registration)),
            Err(error) => Some(Err(SpawnError::Load(error))),
        },
    }
}

fn run_vm(
    name: String,
    read_source: impl FnOnce() -> Result<String, extensions::Error>,
    clock: Arc<dyn Clock>,
    requests: Receiver<Request>,
    loaded: mpsc::SyncSender<LoadMessage>,
) {
    let load_deadline = clock.now().checked_add(TuiVm::load_timeout());
    if loaded.send(LoadMessage::Started(load_deadline)).is_err() {
        return;
    }
    let mut vm = match TuiVm::load_with_source(&name, read_source, Arc::clone(&clock)) {
        Ok(vm) => vm,
        Err(error) => {
            drop(loaded.send(LoadMessage::Finished(Box::new(Err(error)))));
            return;
        }
    };
    let registration = Registration::read(&vm);
    if loaded
        .send(LoadMessage::Finished(Box::new(Ok(registration))))
        .is_err()
    {
        return;
    }
    while let Ok(request) = requests.recv() {
        let deadline = clock.now().checked_add(request.timeout);
        if request.reply.send(Message::Started(deadline)).is_err() {
            continue;
        }
        let result = run_call(&mut vm, request.call, &request.reply);
        drop(request.reply.send(Message::Done(result)));
    }
    // `vm` drops here, on the thread that created it. The handle is always
    // detached; reload, exit and abandon never wait for this drop.
}

fn run_call(
    vm: &mut TuiVm,
    call: Call,
    reply: &Sender<Message>,
) -> Result<Output, extensions::Error> {
    match call {
        Call::Render {
            slot,
            session_id,
            input,
            width,
        } => vm
            .call(
                &slot,
                session_id.as_deref(),
                &input,
                width,
                &|input, width| request_lines(reply, input, width),
            )
            .map(Output::Lines),
        Call::Layout {
            session_id,
            input,
            width,
        } => vm
            .call_layout(session_id.as_deref(), &input, width, &|input, width| {
                request_layout(reply, input, width)
            })
            .map(Output::Layout),
        Call::Animated {
            slot,
            session_id,
            input,
            width,
            frame,
            now,
        } => vm
            .call_animated(
                &slot,
                session_id.as_deref(),
                &input,
                width,
                frame,
                now,
                &|input, width| request_lines(reply, input, width),
            )
            .map(Output::Animated),
        Call::Key { raw, session_id } => vm.run_key(&raw, &session_id).map(Output::Boolean),
        Call::Click {
            slot,
            id,
            session_id,
        } => vm
            .run_click(&slot, &id, session_id.as_deref())
            .map(Output::Boolean),
        Call::Focus { session_id } => vm.run_focus(session_id.as_deref()).map(|()| Output::Unit),
        Call::Command {
            name,
            session_id,
            args,
        } => vm
            .run_command(&name, session_id.as_deref(), &args)
            .map(|()| Output::Unit),
    }
}

fn request_lines(reply: &Sender<Message>, input: &Value, width: u16) -> Vec<Vec<Span>> {
    let (builtin_tx, builtin_rx) = mpsc::channel();
    let request = BuiltinRequest::Lines {
        input: input.clone(),
        width,
        reply: builtin_tx,
    };
    if reply.send(Message::NeedBuiltin(request)).is_err() {
        return Vec::new();
    }
    builtin_rx.recv().unwrap_or_default()
}

fn request_layout(reply: &Sender<Message>, input: &Value, width: u16) -> Vec<(String, LayoutRect)> {
    let (builtin_tx, builtin_rx) = mpsc::channel();
    let request = BuiltinRequest::Layout {
        input: input.clone(),
        width,
        reply: builtin_tx,
    };
    if reply.send(Message::NeedBuiltin(request)).is_err() {
        return Vec::new();
    }
    builtin_rx.recv().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answered_vm_timeout_at_the_deadline_remains_typed() {
        let (reply, replies) = mpsc::channel();
        assert!(
            reply
                .send(Message::Done(Err(extensions::Error::TuiTimeout)))
                .is_ok()
        );
        let mut vm = VmThread {
            requests: None,
            worker: None,
            clock: Arc::new(support::clock::System),
        };

        assert!(matches!(
            vm.deadline_missed(&replies),
            Err(CallError::Vm(extensions::Error::TuiTimeout))
        ));
    }

    #[test]
    fn a_queued_result_at_the_deadline_wins() {
        let (reply, replies) = mpsc::channel();
        assert!(reply.send(Message::Done(Ok(Output::Unit))).is_ok());
        let mut vm = VmThread {
            requests: None,
            worker: None,
            clock: Arc::new(support::clock::System),
        };

        assert!(matches!(vm.deadline_missed(&replies), Ok(Output::Unit)));
    }
}
