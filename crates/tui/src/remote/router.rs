//! Routes connection answers before they enter the loop's bounded queue.

use contract::HubEventKind;
use contract::commands::hub::{HubCommand, HubCommandLine};
use contract::{CommandId, HubLine};
use std::collections::HashMap;
use std::fmt;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::Value;
use support::clock::{Clock, Parker, Wake};

const LOOP_ASK_TIMEOUT: Duration = Duration::from_secs(10);

use crate::Input;
use crate::link::{self, Line};

type Map = Box<dyn FnOnce(&HubLine) -> Option<Input> + Send>;

enum Answer {
    Wait(WaitAnswer),
    Map(Map),
}

struct WaitAnswer {
    tx: Sender<HubLine>,
    // Declared after `tx`: fields drop in declaration order.
    _wake: WakeOnDrop,
}

/// Bumps the waiter's parker once the sender beside it is gone, so the woken
/// waiter sees the closed channel. A bump before that can wake it early and
/// leave it parked until its bound.
struct WakeOnDrop(Arc<Parker>);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        self.0.bump();
    }
}

#[derive(Default)]
struct State {
    stream: Option<UnixStream>,
    epoch: u64,
    global_file: Option<std::path::PathBuf>,
    requests: HashMap<String, Answer>,
    feed: Option<(Sender<Input>, Arc<link::Credits>)>,
    retry: Option<Arc<crate::retry::Retry>>,
    #[cfg(test)]
    waiting: usize,
}

/// A connection loss, cancellation, or request bound to an older connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AskError {
    Detached,
    Lost,
    Cancelled,
    OtherConnection,
}

impl fmt::Display for AskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Detached | Self::Lost => "connection lost",
            Self::Cancelled => "cancelled",
            Self::OtherConnection => "connection changed",
        })
    }
}

/// Cancellation of a worker waiting for a connection.
#[derive(Clone, Default)]
pub(crate) struct Cancel(Arc<AtomicBool>);
impl Cancel {
    pub(crate) fn set(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub(crate) fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Which thread waits: only the loop lends queue capacity.
pub(crate) enum Caller<'a> {
    Loop,
    Worker(&'a Cancel),
}

/// A registered answer, received without any router or login lock held.
pub(crate) struct Pending {
    epoch: u64,
    id: String,
    rx: Receiver<HubLine>,
    parker: Arc<Parker>,
    clock: Arc<dyn Clock>,
}
impl Pending {
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }
    pub(crate) fn wait(self) -> Result<HubLine, AskError> {
        self.rx.recv().map_err(|_| AskError::Lost)
    }
    fn wait_bounded(self, bound: Duration) -> Result<HubLine, AskError> {
        let Some(deadline) = self.clock.now().checked_add(bound) else {
            return Err(AskError::Lost);
        };
        loop {
            let seen = self.parker.generation();
            match self.rx.try_recv() {
                Ok(line) => {
                    return if self.clock.now() < deadline {
                        Ok(line)
                    } else {
                        Err(AskError::Lost)
                    };
                }
                Err(TryRecvError::Disconnected) => return Err(AskError::Lost),
                Err(TryRecvError::Empty) => {}
            }
            if self.clock.now() >= deadline {
                return Err(AskError::Lost);
            }
            self.parker.park(self.clock.as_ref(), Some(deadline), seen);
        }
    }
}

/// The terminal's single hub connection and its outstanding commands.
pub(crate) struct Router {
    state: Mutex<State>,
    changed: Condvar,
    clock: Arc<dyn Clock>,
    #[cfg(test)]
    pause_before_send: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}
impl Router {
    pub(crate) fn new() -> Arc<Self> {
        Self::build(Arc::new(support::clock::System))
    }
    #[cfg(test)]
    pub(crate) fn with_clock(clock: Arc<dyn Clock>) -> Arc<Self> {
        Self::build(clock)
    }
    fn build(clock: Arc<dyn Clock>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            clock,
            #[cfg(test)]
            pause_before_send: Mutex::new(None),
        })
    }
    pub(crate) fn attach(&self, stream: UnixStream) {
        let mut state = support::lock(&self.state);
        state.epoch += 1;
        state.stream = Some(stream);
        state.global_file = None;
        self.changed.notify_all();
    }
    pub(crate) fn detach(&self) {
        let requests = {
            let mut state = support::lock(&self.state);
            state.stream = None;
            state.global_file = None;
            std::mem::take(&mut state.requests)
        };
        drop(requests);
    }
    pub(crate) fn lose_on(&self, epoch: u64) {
        let (stream, requests, retry, credits) = {
            let mut state = support::lock(&self.state);
            if state.epoch != epoch || state.stream.is_none() {
                return;
            }
            state.global_file = None;
            (
                state.stream.take(),
                std::mem::take(&mut state.requests),
                state.retry.clone(),
                state.feed.as_ref().map(|(_, credits)| Arc::clone(credits)),
            )
        };
        if let Some(retry) = retry {
            retry.end_read();
        }
        if let Some(credits) = credits {
            credits.cancel();
        }
        if let Some(stream) = stream {
            drop(stream.shutdown(std::net::Shutdown::Both));
        }
        drop(requests);
    }
    pub(super) fn cached_global(&self) -> Option<std::path::PathBuf> {
        support::lock(&self.state).global_file.clone()
    }
    pub(super) fn cache_global(&self, epoch: u64, path: std::path::PathBuf) {
        let mut state = support::lock(&self.state);
        if state.epoch == epoch && state.stream.is_some() {
            state.global_file = Some(path);
        }
    }
    pub(crate) fn wake(&self) {
        let _state = support::lock(&self.state);
        self.changed.notify_all();
    }
    pub(crate) fn set_retry(&self, retry: Arc<crate::retry::Retry>) {
        support::lock(&self.state).retry = Some(retry);
    }
    pub(crate) fn set_feed(&self, tx: Sender<Input>, credits: Arc<link::Credits>) {
        support::lock(&self.state).feed = Some((tx, credits));
    }
    pub(crate) fn lend(&self) -> Option<link::Lend> {
        let credits = support::lock(&self.state)
            .feed
            .as_ref()
            .map(|(_, credits)| Arc::clone(credits));
        credits.map(|credits| credits.lend())
    }
    fn write(
        &self,
        epoch: Option<u64>,
        command: HubCommand,
        answer: Answer,
    ) -> Result<(String, u64), AskError> {
        let id = support::mint("c_");
        let line = serde_json::to_value(HubCommandLine {
            id: CommandId(id.clone()),
            session_id: None,
            command,
        })
        // A command line is strings, numbers and maps, so writing it
        // cannot fail; a failure answers like a lost write, with
        // nothing registered.
        .map_err(|_| AskError::Lost)?;
        let (id, stream, epoch) = {
            let mut state = support::lock(&self.state);
            let stream = state.stream.as_ref().ok_or(AskError::Detached)?;
            if epoch.is_some_and(|epoch| epoch != state.epoch) {
                return Err(AskError::OtherConnection);
            }
            let stream = stream.try_clone().map_err(|_| AskError::Lost)?;
            state.requests.insert(id.clone(), answer);
            (id, stream, state.epoch)
        };
        if link::write_line(&stream, &line.to_string()).is_err() {
            drop(support::lock(&self.state).requests.remove(&id));
            return Err(AskError::Lost);
        }
        Ok((id, epoch))
    }
    fn pending(
        &self,
        id: String,
        epoch: u64,
        rx: Receiver<HubLine>,
        parker: Arc<Parker>,
    ) -> Pending {
        let wake: Arc<dyn Wake> = parker.clone();
        self.clock.subscribe(Arc::downgrade(&wake));
        Pending {
            epoch,
            id,
            rx,
            parker,
            clock: Arc::clone(&self.clock),
        }
    }
    pub(crate) fn send(&self, command: HubCommand) -> Result<Pending, AskError> {
        let (tx, rx) = mpsc::channel();
        let parker = Arc::new(Parker::new());
        let (id, epoch) = self.write(
            None,
            command,
            Answer::Wait(WaitAnswer {
                tx,
                _wake: WakeOnDrop(Arc::clone(&parker)),
            }),
        )?;
        Ok(self.pending(id, epoch, rx, parker))
    }
    pub(crate) fn send_on(&self, epoch: u64, command: HubCommand) -> Result<Pending, AskError> {
        let (tx, rx) = mpsc::channel();
        let parker = Arc::new(Parker::new());
        let (id, epoch) = self.write(
            Some(epoch),
            command,
            Answer::Wait(WaitAnswer {
                tx,
                _wake: WakeOnDrop(Arc::clone(&parker)),
            }),
        )?;
        Ok(self.pending(id, epoch, rx, parker))
    }
    // Mutating cfg(test) waiter accounting changes no consumer-visible result.
    // docs/testing/mutants.md requires a function-scoped exemption rather than
    // a test pinning that instrumentation; attach and cancellation are tested.
    #[cfg_attr(false, mutants::skip)]
    pub(crate) fn wait_link(&self, cancel: &Cancel) -> Result<(), AskError> {
        let mut state = support::lock(&self.state);
        loop {
            if cancel.is_set() {
                return Err(AskError::Cancelled);
            }
            if state.stream.is_some() {
                return Ok(());
            }
            #[cfg(test)]
            {
                state.waiting += 1;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|poison| poison.into_inner());
            #[cfg(test)]
            {
                state.waiting -= 1;
            }
        }
    }
    pub(crate) fn ask(&self, command: HubCommand, caller: Caller<'_>) -> Result<HubLine, AskError> {
        match caller {
            Caller::Loop => {
                let _lend = self.lend();
                self.wait_loop(self.send(command)?)
            }
            Caller::Worker(cancel) => loop {
                if cancel.is_set() {
                    return Err(AskError::Cancelled);
                }
                match self.send(command.clone()) {
                    Err(AskError::Detached) => {
                        self.wait_link(cancel)?;
                        #[cfg(test)]
                        if let Some((arrived, release)) =
                            support::lock(&self.pause_before_send).take()
                        {
                            arrived.send(()).unwrap_or(());
                            release.recv().unwrap_or(());
                        }
                    }
                    result => return result?.wait(),
                }
            },
        }
    }
    pub(crate) fn wait_loop(&self, pending: Pending) -> Result<HubLine, AskError> {
        let id = pending.id.clone();
        let result = pending.wait_bounded(LOOP_ASK_TIMEOUT);
        drop(support::lock(&self.state).requests.remove(&id));
        result
    }
    pub(crate) fn ask_into(&self, command: HubCommand, map: Map) -> Result<(), AskError> {
        self.write(None, command, Answer::Map(map)).map(|_| ())
    }
    pub(crate) fn route(&self, line: &Line) -> bool {
        let Line::Hub(line) = line else {
            return false;
        };
        if !matches!(
            line.kind(),
            HubEventKind::CommandAccepted | HubEventKind::CommandRejected
        ) {
            return false;
        }
        let Some(id) = line.payload.get("command_id").and_then(Value::as_str) else {
            return false;
        };
        let (answer, feed) = {
            let mut state = support::lock(&self.state);
            (
                state.requests.remove(id),
                state.feed.as_ref().map(|(tx, _)| tx.clone()),
            )
        };
        match answer {
            Some(Answer::Wait(wait)) => {
                wait.tx.send(line.clone()).unwrap_or(());
            }
            Some(Answer::Map(map)) => {
                if let (Some(input), Some(tx)) = (map(line), feed) {
                    tx.send(input).unwrap_or(());
                }
            }
            None => return false,
        }
        true
    }
    #[cfg(test)]
    pub(crate) fn registered(&self) -> usize {
        support::lock(&self.state).requests.len()
    }
    #[cfg(test)]
    pub(crate) fn link_waiters(&self) -> usize {
        support::lock(&self.state).waiting
    }
}

#[cfg(test)]
#[path = "router_tests.rs"]
mod tests;
