//! The fake provider server (`docs/testing.md`, "Model calls"): a local
//! HTTP/1.1 server that answers each request with the next response of its
//! script and records every request it receives. Accepting, head reading
//! and every reply run on the shared HTTP core; only the script, the
//! credential-safe projection and the hold below are this fake's own.

use std::collections::VecDeque;
use std::io;
use std::net::SocketAddr;
#[cfg(test)]
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};
/// A lock that outlives a panicked holder: the state is plain data, and a
/// test thread that panicked has already failed its test.
use support::lock;

use support::clock::Clock;

use crate::clock::SystemClock;
use crate::deadline::Deadline;
#[cfg(test)]
use crate::http_server::WaitAck;
use crate::http_server::server::DropProbe;
use crate::http_server::{
    Connection, HttpServer, Limits, StallEnd,
    request::{ParsedRequest, RequestOutcome, read_request},
};

/// Header names whose values are credentials, lowercase. Their values are
/// replaced by a fingerprint before a request is recorded, as is a `key`
/// query parameter, which Google's API also accepts (`docs/model-routing.md`). Shared with the request reader's redacted `Debug`.
pub(crate) const CREDENTIAL_HEADERS: [&str; 6] = [
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "x-goog-api-key",
    "api-key",
    "cookie",
];

/// A credential's fingerprint: `sha256:` and the first 8 lowercase hex digits
/// of SHA-256 over `value`, so a recording can be asserted without holding
/// the credential.
pub fn fingerprint(value: &str) -> String {
    let hex = support::sha256_hex(value.as_bytes());
    format!("sha256:{}", &hex[..8])
}

/// One scripted response: a status, headers and the body bytes, sent as they
/// are. A recorded stream is served by passing its bytes as the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The HTTP status code.
    pub status: u16,
    /// Response headers in the order they are sent. The server adds
    /// `content-length` and `connection: close` itself.
    pub headers: Vec<(String, String)>,
    /// The body bytes, byte for byte.
    pub body: Vec<u8>,
    /// When true, the server records the request, then drops the
    /// connection without answering: the client sees a dropped
    /// connection. `status`, `headers` and `body` are ignored.
    pub drop_connection: bool,
    /// When true, the server sends the head with the headers as scripted
    /// (the script gives `content-length`) and `body` as the only body
    /// bytes, then holds the connection open until the client closes it.
    pub stall: bool,
}

impl Response {
    /// A 200 server-sent-events stream with these bytes as its body.
    pub fn stream(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: body.into(),
            drop_connection: false,
            stall: false,
        }
    }

    /// A JSON response with this status, such as a 429 or a 500 error body.
    pub fn status(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: body.into(),
            drop_connection: false,
            stall: false,
        }
    }

    /// Drops the connection without answering, once the request is
    /// recorded: what a client that retries a dropped connection sees.
    pub fn drop_connection() -> Self {
        Self {
            status: 0,
            headers: Vec::new(),
            body: Vec::new(),
            drop_connection: true,
            stall: false,
        }
    }

    /// Sends the head with `total` as its `content-length` and `prefix` as
    /// the only body bytes, then holds the connection open until the client
    /// closes it: what a client blocked mid-body sees. `total` must exceed
    /// `prefix.len()`; the server records the partial send and the client's
    /// close for [`ProviderServer::await_partial`] and
    /// [`ProviderServer::await_closed`]. Chain `.header()` for the other
    /// headers, such as `content-type`.
    pub fn stall(status: u16, prefix: impl Into<Vec<u8>>, total: usize) -> Self {
        Self {
            status,
            headers: vec![("content-length".to_owned(), total.to_string())],
            body: prefix.into(),
            drop_connection: false,
            stall: true,
        }
    }

    /// The same response with one more header, such as `retry-after`.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

/// One request the server received, with credentials replaced by their
/// fingerprints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The method, such as `POST`.
    pub method: String,
    /// The request target: the path and any query, with a `key` query
    /// parameter's value replaced by its fingerprint.
    pub path: String,
    /// Headers in the order received, names lowercased, credential values
    /// replaced by their fingerprints.
    pub headers: Vec<(String, String)>,
    /// The body bytes, as received.
    pub body: Vec<u8>,
    /// The size of the body as received, in bytes.
    pub body_len: usize,
}

impl Request {
    /// The value of the first header with this lowercase name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// How long [`ProviderServer::hold`] keeps a response for its release: the
/// whole test budget, so a test's own deadline (`WAITS` inside `BUDGET`)
/// fails it before the fake answers a 500 the test never asked for.
const HELD_LIMIT: Duration = crate::deadline::BUDGET;

/// How long one poll inside a hold wait lasts.
const HOLD_POLL: Duration = Duration::from_millis(1);

/// Answers one request from its content: the recorded request, so an answer
/// can depend on the request's body or on an earlier request's.
type Responder = std::sync::Arc<dyn Fn(&Request) -> Response + Send + Sync>;

struct State {
    script: VecDeque<Response>,
    /// Responses claimed by request path: the first request to a path takes
    /// its route, ahead of the script.
    routes: Vec<(String, Response)>,
    /// Answers every request from its content, ahead of the routes, when set.
    responder: Option<Responder>,
    /// The response of every request past the script.
    fallback: Option<Response>,
    /// The next responder turn, assigned with request recording.
    next_responder_turn: u64,
    requests: Vec<Request>,
    /// Recorded replies whose send attempt has not ended.
    pending: usize,
    /// The request-recording time relative to `started_at`, in request order.
    request_times: Vec<Duration>,
    /// The provider server's start on its injected clock.
    started_at: Instant,
    /// When set, a recorded request keeps its headers and `body_len` but
    /// its body is emptied before it is stored.
    drop_bodies: bool,
    /// When set, a recorded request is not answered until [`ProviderServer::release`].
    hold: bool,
    /// The number (1-based) of the first request a hold applies to.
    hold_from: usize,
    /// How long a held response waits for its release.
    hold_within: Duration,
    /// Held responses [`ProviderServer::release_one`] has let go.
    permits: usize,
    /// Stalled responses that sent their partial body.
    partial: usize,
    /// Stalled connections whose client side closed.
    closed: usize,
    /// The clock holds and core budgets run on.
    clock: Arc<dyn Clock>,
    /// Where held-response waits announce themselves while a test listens.
    #[cfg(test)]
    acks: Option<mpsc::Sender<WaitAck>>,
}

impl Default for State {
    fn default() -> Self {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let started_at = clock.now();
        Self {
            script: VecDeque::new(),
            routes: Vec::new(),
            responder: None,
            fallback: None,
            requests: Vec::new(),
            pending: 0,
            request_times: Vec::new(),
            started_at,
            next_responder_turn: 0,
            drop_bodies: false,
            hold: false,
            hold_from: 1,
            hold_within: HELD_LIMIT,
            permits: 0,
            partial: 0,
            closed: 0,
            clock,
            #[cfg(test)]
            acks: None,
        }
    }
}

/// A cursor in one provider server's arrival history.
///
/// Marks are opaque and cannot be used with another [`ProviderServer`].
pub struct RequestMark {
    server: Weak<Mutex<State>>,
    position: usize,
}

/// How long an ordered responder turn waits before the gate stalls. This
/// outlasts the longest test-owned responder hold and its bounded shutdown.
const RESPONDER_TURN_WAIT: Duration = Duration::from_secs(
    crate::deadline::WAITS.as_secs() + crate::http_server::SHUTDOWN_WITHIN.as_secs() + 8,
);

#[derive(Default)]
struct TurnState {
    current: u64,
    running: bool,
    stalled: bool,
}

impl TurnState {
    fn blocked(&self, requested: u64) -> bool {
        self.current != requested || self.running
    }

    fn waits(&self, requested: u64) -> bool {
        !self.stalled && self.blocked(requested)
    }

    fn should_stall(&self, requested: u64, expired: bool) -> bool {
        self.waits(requested) && expired
    }
}

struct ResponderTurns {
    state: Mutex<TurnState>,
    changed: Condvar,
    wait: Duration,
}

impl Default for ResponderTurns {
    fn default() -> Self {
        Self::with_wait(RESPONDER_TURN_WAIT)
    }
}

impl ResponderTurns {
    fn with_wait(wait: Duration) -> Self {
        Self {
            state: Mutex::new(TurnState::default()),
            changed: Condvar::new(),
            wait,
        }
    }
    #[allow(
        clippy::print_stderr,
        reason = "a stalled turn must report both the requested and holding turn"
    )]
    fn enter(&self, requested: u64) -> bool {
        let deadline = Deadline::after(self.wait);
        let mut state = lock(&self.state);
        while state.waits(requested) {
            let (next, _) = self
                .changed
                .wait_timeout_while(state, deadline.left(), |state| state.waits(requested))
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
            if state.should_stall(requested, deadline.left().is_zero()) {
                state.stalled = true;
                eprintln!(
                    "provider responder turn timed out: requested={requested} current={}",
                    state.current
                );
                self.changed.notify_all();
                return false;
            }
        }
        if state.stalled {
            return false;
        }
        state.running = true;
        true
    }

    fn finish(&self, requested: u64) {
        let mut state = lock(&self.state);
        state.running = false;
        state.current = requested + 1;
        self.changed.notify_all();
    }

    fn stall(&self) {
        lock(&self.state).stalled = true;
        self.changed.notify_all();
    }
}

struct TurnCompletion<'a> {
    turns: &'a ResponderTurns,
    requested: u64,
}

impl Drop for TurnCompletion<'_> {
    fn drop(&mut self) {
        self.turns.finish(self.requested);
    }
}

/// How often [`ProviderServer::drop`] retries its hold release: a try-lock
/// may miss while a serving thread updates state. Responders no longer run
/// under that lock, so each miss is brief.
const RELEASE_RETRIES: usize = 1_000;

/// A fake provider listening on a local port. Each request gets the next
/// response of the script, and a request past its end gets a 500 saying so.
/// Dropping the server closes its port.
pub struct ProviderServer {
    addr: SocketAddr,
    core: HttpServer,
    state: Arc<Mutex<State>>,
    arrived: Arc<Condvar>,
    turns: Arc<ResponderTurns>,
}

fn request_wait_should_end(timed_out: bool, request_count: usize, cursor: usize) -> bool {
    timed_out && request_count <= cursor
}

fn has_pending_replies(pending: usize) -> bool {
    pending > 0
}

impl ProviderServer {
    /// Listens on a free port on 127.0.0.1 and serves `script` in order. The
    /// port accepts connections when this returns.
    pub fn start(script: impl IntoIterator<Item = Response>) -> io::Result<Self> {
        Self::start_with_fallback(script, no_scripted_response())
    }

    /// Like [`ProviderServer::start`], but every request past the script
    /// gets `fallback` instead of the 500 saying the script ran out.
    pub fn start_with_fallback(
        script: impl IntoIterator<Item = Response>,
        fallback: Response,
    ) -> io::Result<Self> {
        Self::start_with(
            State {
                script: script.into_iter().collect(),
                fallback: Some(fallback),
                ..State::default()
            },
            Arc::new(SystemClock),
        )
    }

    /// Like [`ProviderServer::start_with_fallback`], but each of `routes` is
    /// answered to the first request for its path (the target without its
    /// query), whenever that request arrives. A request no route claims gets
    /// `fallback`. For clients whose concurrent requests have no fixed order.
    pub fn start_routed<'a>(
        routes: impl IntoIterator<Item = (&'a str, Response)>,
        fallback: Response,
    ) -> io::Result<Self> {
        let server = Self::start_with_fallback([], fallback)?;
        lock(&server.state).routes = routes
            .into_iter()
            .map(|(path, response)| (path.to_owned(), response))
            .collect();
        Ok(server)
    }

    /// Like [`ProviderServer::start_routed`], but every request is answered
    /// by `responder`, called with the recorded request: an answer can
    /// depend on the request's body or on an earlier request's. Calls run
    /// one at a time in request-arrival order, without the server state lock;
    /// `hold`, `release` and `release_one` still gate the returned response.
    /// Responders may wait on the test but must not call back into the server.
    pub fn start_responding(
        responder: impl Fn(&Request) -> Response + Send + Sync + 'static,
    ) -> io::Result<Self> {
        Self::start_with(
            State {
                responder: Some(Arc::new(responder)),
                ..State::default()
            },
            Arc::new(SystemClock),
        )
    }

    /// Listens on a free port on 127.0.0.1 with `state` on `clock` and
    /// serves it: the one start path behind every constructor. The port
    /// accepts connections when this returns.
    fn start_with(state: State, clock: Arc<dyn Clock>) -> io::Result<Self> {
        let core = HttpServer::bind(Arc::clone(&clock), Limits::default())?;
        Ok(Self::serve_on(state, clock, core))
    }

    /// Serves `state` on `core`, bound on `clock`.
    fn serve_on(state: State, clock: Arc<dyn Clock>, core: HttpServer) -> Self {
        let addr = core.addr();
        let mut state = state;
        state.started_at = clock.now();
        state.clock = Arc::clone(&clock);
        let server = Self {
            addr,
            core,
            state: Arc::new(Mutex::new(state)),
            arrived: Arc::new(Condvar::new()),
            turns: Arc::new(ResponderTurns::default()),
        };
        let shared = Arc::clone(&server.state);
        let wake = Arc::clone(&server.arrived);
        let turns = Arc::clone(&server.turns);
        let ticking = clock;
        server
            .core
            .serve_persistent(move |conn| serve(conn, &shared, &wake, &turns, &ticking));
        server
    }

    /// [`ProviderServer::start`], on `clock`: the test drives timed holds
    /// without waiting them out. Test-only: production constructors run on
    /// the process clock.
    #[cfg(test)]
    pub(crate) fn start_on(clock: Arc<dyn Clock>, script: Vec<Response>) -> io::Result<Self> {
        Self::start_with(scripted(script), clock)
    }

    /// [`ProviderServer::start_on`], on a `core` the test bound on `clock`
    /// and set up before any accept: its limits and gate hold from the
    /// first window. Test-only.
    #[cfg(test)]
    pub(crate) fn start_on_core(
        clock: Arc<dyn Clock>,
        core: HttpServer,
        script: Vec<Response>,
    ) -> Self {
        Self::serve_on(scripted(script), clock, core)
    }

    /// Receives every held-response wait announcement from here on.
    #[cfg(test)]
    pub(crate) fn test_acknowledgments(&self) -> mpsc::Receiver<WaitAck> {
        let (tx, rx) = mpsc::channel();
        lock(&self.state).acks = Some(tx);
        rx
    }

    /// The base URL, such as `http://127.0.0.1:49152`, for a provider
    /// definition's base URL.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Every request received so far, in arrival order. A request is
    /// recorded before its response is sent, so once a client has its
    /// response the request is here.
    pub fn requests(&self) -> Vec<Request> {
        lock(&self.state).requests.clone()
    }

    /// Marks the end of the current request arrival history.
    pub fn mark(&self) -> RequestMark {
        let state = lock(&self.state);
        RequestMark {
            server: Arc::downgrade(&self.state),
            position: state.requests.len(),
        }
    }

    /// Every request recorded after `after`, in arrival order.
    ///
    /// # Panics
    ///
    /// Panics clearly if `after` belongs to another provider server.
    pub fn requests_since(&self, after: &RequestMark) -> Vec<Request> {
        self.validate_mark(after);
        lock(&self.state)
            .requests
            .iter()
            .skip(after.position)
            .cloned()
            .collect()
    }

    /// Waits, at most what remains of `deadline`, for the first matching
    /// request after `after`. The returned mark is immediately after the
    /// match, so a later wait can examine every later arrival.
    ///
    /// # Panics
    ///
    /// Panics clearly if `after` belongs to another provider server. A
    /// panic from `predicate` propagates to the caller.
    pub fn await_request(
        &self,
        after: &RequestMark,
        predicate: impl Fn(&Request) -> bool,
        deadline: Deadline,
    ) -> Option<(Request, RequestMark)> {
        self.validate_mark(after);
        let mut cursor = after.position;
        loop {
            let request = {
                let mut state = lock(&self.state);
                loop {
                    if let Some(request) = state.requests.get(cursor) {
                        break request.clone();
                    }
                    let remaining = deadline.left();
                    if remaining.is_zero() {
                        return None;
                    }
                    let (next, timeout) = self
                        .arrived
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(PoisonError::into_inner);
                    state = next;
                    if request_wait_should_end(timeout.timed_out(), state.requests.len(), cursor) {
                        return None;
                    }
                }
            };
            cursor += 1;
            if predicate(&request) {
                return Some((
                    request,
                    RequestMark {
                        server: Arc::downgrade(&self.state),
                        position: cursor,
                    },
                ));
            }
        }
    }

    fn validate_mark(&self, mark: &RequestMark) {
        assert!(
            Weak::ptr_eq(&mark.server, &Arc::downgrade(&self.state)),
            "request mark belongs to a different ProviderServer"
        );
    }

    /// The request paths with their elapsed recording times, in arrival
    /// order. Returns `None` when the state lock is busy, so timeout
    /// diagnostics never wait behind the server they are inspecting.
    #[doc(hidden)]
    pub fn request_timeline(&self) -> Option<Vec<(Duration, String)>> {
        let state = self.state.try_lock().ok()?;
        Some(
            state
                .request_times
                .iter()
                .zip(&state.requests)
                .map(|(elapsed, request)| (*elapsed, request.path.clone()))
                .collect(),
        )
    }

    /// Empties each request's body as it is recorded: the record keeps
    /// every request's method, path, headers and `body_len`, so its
    /// length stays exact, but the stored bodies hold no bytes. A
    /// responder still answers from the full body of the request it
    /// sees. For a run whose requests carry an ever-growing conversation
    /// and which asserts only the count, so the record never holds them
    /// all.
    pub fn drop_bodies(&self) {
        lock(&self.state).drop_bodies = true;
    }

    /// Waits, at most what remains of `deadline`, until at least `count`
    /// requests are recorded. True once they are; false at the deadline.
    /// This does not wait for the responder to finish its callback.
    /// Dropping the server ends no wait early.
    pub fn await_requests(&self, count: usize, deadline: Deadline) -> bool {
        let within = deadline.left();
        let guard = lock(&self.state);
        let (guard, _) = self
            .arrived
            .wait_timeout_while(guard, within, |state| state.requests.len() < count)
            .unwrap_or_else(PoisonError::into_inner);
        guard.requests.len() >= count
    }

    /// Waits, at most what remains of `deadline`, until no recorded reply
    /// is still unfinished. True once every send attempt ended; false at
    /// the deadline. Idle admits at once.
    pub fn await_idle(&self, deadline: Deadline) -> bool {
        let within = deadline.left();
        let guard = lock(&self.state);
        let (guard, _) = self
            .arrived
            .wait_timeout_while(guard, within, |state| has_pending_replies(state.pending))
            .unwrap_or_else(PoisonError::into_inner);
        guard.pending == 0
    }

    /// Holds every response until [`ProviderServer::release`]. A request is
    /// still recorded first, so [`ProviderServer::await_requests`] sees it
    /// while the client waits for the body. A held response never counts
    /// toward [`ProviderServer::await_closed`], which counts only stalled
    /// responses whose client closed.
    ///
    /// The default limit is `BUDGET`, longer than any wait (`WAITS`) a
    /// test makes, so the test's own deadline fails a hold nobody releases
    /// and the limit never fires first on a loaded machine. A test that
    /// relies on the 500 passes its own limit to [`ProviderServer::hold_from`].
    pub fn hold(&self) {
        self.hold_from(1, HELD_LIMIT);
    }

    /// As [`ProviderServer::hold`], for the `number`th request and every
    /// later one (1-based): earlier requests are answered at once. A held
    /// response nobody releases within `within` is answered with a 500
    /// naming the hold, so a test that never releases fails instead of
    /// hanging.
    pub fn hold_from(&self, number: usize, within: Duration) {
        let mut state = lock(&self.state);
        state.hold = true;
        state.hold_from = number;
        state.hold_within = within;
    }

    /// Sends the responses [`ProviderServer::hold`] is holding.
    pub fn release(&self) {
        lock(&self.state).hold = false;
        self.arrived.notify_all();
    }

    /// Lets one held response go, while the hold stays on for the rest: the
    /// next response sent is the one of the oldest request waiting, or of
    /// the next request to arrive.
    pub fn release_one(&self) {
        lock(&self.state).permits += 1;
        self.arrived.notify_all();
    }

    /// Waits, at most what remains of `deadline`, until at least `count`
    /// stalled responses have sent their partial body. True once they have;
    /// false at the deadline.
    pub fn await_partial(&self, count: usize, deadline: Deadline) -> bool {
        let within = deadline.left();
        let guard = lock(&self.state);
        let (guard, _) = self
            .arrived
            .wait_timeout_while(guard, within, |state| state.partial < count)
            .unwrap_or_else(PoisonError::into_inner);
        guard.partial >= count
    }

    /// Waits, at most what remains of `deadline`, until at least `count`
    /// stalled connections saw their client side close. True once they did;
    /// false at the deadline.
    pub fn await_closed(&self, count: usize, deadline: Deadline) -> bool {
        let within = deadline.left();
        let guard = lock(&self.state);
        let (guard, _) = self
            .arrived
            .wait_timeout_while(guard, within, |state| state.closed < count)
            .unwrap_or_else(PoisonError::into_inner);
        guard.closed >= count
    }

    /// The dropped server's own state, read after the drop: take it
    /// before the drop, since the server moves into the drop. The probe
    /// holds the shared core, so it stays valid past the drop.
    #[doc(hidden)]
    pub fn drop_probe(&self) -> DropProbe {
        self.core.drop_probe()
    }
}

impl Drop for ProviderServer {
    fn drop(&mut self) {
        // Stop queued responder turns before releasing holds or shutting
        // down the core, so each queued request closes without an answer.
        self.turns.stall();
        // Release what the holds are holding before reaping: a held
        // response is answered, and every serving thread ends its core
        // wait stopped on its own. The state lock is retried, never blocked
        // on, and callbacks do not hold it.
        for _ in 0..RELEASE_RETRIES {
            if let Ok(mut state) = self.state.try_lock() {
                state.hold = false;
                break;
            }
            std::thread::yield_now();
        }
        self.arrived.notify_all();
        self.core.shutdown();
    }
}

/// Whether the closing adapter discards already-arrived pipelined bytes
/// past a declared fixed body so the close delivers the reply instead of
/// resetting. A pure function, so a unit test pins each side directly:
/// every scripted request carries several headers and no scripted chunked
/// request carries content-length, so no socket test distinguishes either
/// operator.
fn discards_pipelined(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(name, _)| name == "content-length")
        && !headers.iter().any(|(name, _)| name == "transfer-encoding")
}

/// Whether `body` contains a JSON string token that decodes to `properties`.
/// Decode string tokens so escaped JSON keys still match, without parsing
/// unrelated request bodies.
fn mentions_properties(body: &[u8]) -> bool {
    let mut at = 0;
    while let Some(relative) = body
        .get(at..)
        .and_then(|remaining| remaining.iter().position(|byte| *byte == b'"'))
    {
        let start = at + relative;
        let mut end = start + 1;
        let mut escaped = false;
        while let Some(byte) = body.get(end).copied() {
            end += 1;
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                break;
            }
        }
        if body.get(start..end).is_some_and(|token| {
            serde_json::from_slice::<String>(token)
                .as_deref()
                .is_ok_and(|decoded| decoded == "properties")
        }) {
            return true;
        }
        at = end;
    }
    false
}

/// Rejects only malformed top-level OpenAI Responses function properties.
/// Parse the request body only when the prefilter finds that key.
fn invalid_openai_properties(request: &ParsedRequest) -> bool {
    if request.target.split('?').next() != Some("/v1/responses") {
        return false;
    }
    let body = &request.body;
    if !mentions_properties(body) {
        return false;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    value
        .get("tools")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|tools| {
            tools.iter().any(|tool| {
                tool.get("parameters")
                    .and_then(|parameters| parameters.get("properties"))
                    .is_some_and(|properties| !properties.is_object())
            })
        })
}

struct PendingReply<'a> {
    state: &'a Mutex<State>,
    arrived: &'a Condvar,
}

impl Drop for PendingReply<'_> {
    fn drop(&mut self) {
        let mut state = lock(self.state);
        state.pending -= 1;
        drop(state);
        self.arrived.notify_all();
    }
}

/// Serves one connection: records the request under the state lock, then
/// answers from the script, the routes, the responder or the fallback. A
/// malformed body is the client's bug: it is recorded with its decoded
/// prefix and answered 400, and the script keeps its next response.
fn serve(
    conn: Connection,
    state: &Mutex<State>,
    arrived: &Condvar,
    turns: &ResponderTurns,
    clock: &Arc<dyn Clock>,
) {
    let mut conn = conn;
    let request = match read_request(&mut conn) {
        RequestOutcome::Complete(request) => request,
        RequestOutcome::Eof | RequestOutcome::Invalid(_) | RequestOutcome::Stopped => return,
    };
    if discards_pipelined(&request.headers) {
        conn.drain_socket();
    }
    let malformed = request.malformed;
    let invalid_openai_properties = invalid_openai_properties(&request);
    enum Answer {
        Response(Response),
        Responder {
            responder: Responder,
            request: Request,
            turn: u64,
        },
    }
    let answer = {
        let mut state = lock(state);
        // Clone the request only for a valid responder call: the scripted
        // path never reads it, and cloning every growing body is expensive.
        let responder = if malformed.is_none() {
            state.responder.clone()
        } else {
            None
        };
        let mut record = project(&request);
        if state.drop_bodies {
            record.body = Vec::new();
        }
        let request_path = record.path.clone();
        let received = state
            .clock
            .now()
            .saturating_duration_since(state.started_at);
        state.requests.push(record);
        state.request_times.push(received);
        state.pending += 1;
        arrived.notify_all();
        match malformed {
            Some(why) => Answer::Response(Response::status(
                400,
                format!(r#"{{"error":"fakes: malformed chunked body: {why}"}}"#),
            )),
            None if invalid_openai_properties => Answer::Response(Response::status(
                400,
                r#"{"error":"fakes: OpenAI Responses properties must be an object"}"#,
            )),
            None => match responder {
                Some(responder) => {
                    let turn = state.next_responder_turn;
                    state.next_responder_turn += 1;
                    Answer::Responder {
                        responder,
                        request: project(&request),
                        turn,
                    }
                }
                None => {
                    let target = request_path.split('?').next().unwrap_or_default();
                    let route = state.routes.iter().position(|(path, _)| path == target);
                    Answer::Response(
                        route
                            .map(|index| state.routes.remove(index).1)
                            .or_else(|| state.script.pop_front())
                            .or_else(|| state.fallback.clone())
                            .unwrap_or_else(no_scripted_response),
                    )
                }
            },
        }
    };
    let _pending = PendingReply { state, arrived };
    let response = match answer {
        Answer::Response(response) => response,
        Answer::Responder {
            responder,
            request,
            turn,
        } => {
            if !turns.enter(turn) {
                return;
            }
            let completion = TurnCompletion {
                turns,
                requested: turn,
            };
            let response = responder(&request);
            drop(completion);
            response
        }
    };
    if response.drop_connection {
        // Recorded above; the open stream drops here, so the client
        // sees a connection closed with no response.
        return;
    }
    if let Some(expired) = hold_wait(state, arrived, clock) {
        let _ = conn.reply_full(head(&expired, true).as_bytes(), &expired.body, None);
        return;
    }
    if response.stall {
        if !conn.stall_send(head(&response, false).as_bytes(), &response.body, None) {
            return;
        }
        {
            lock(state).partial += 1;
            arrived.notify_all();
        }
        if conn.stall_wait() == StallEnd::Closed {
            lock(state).closed += 1;
            arrived.notify_all();
        }
        return;
    }
    let _ = conn.reply_full(head(&response, true).as_bytes(), &response.body, None);
}

/// Whether a held response may go: released, permitted or dropped. A
/// pure function, so a unit test pins each side directly: the hold's
/// millisecond re-poll observes every release without it, so no socket
/// test distinguishes either comparison.
fn hold_released(hold: bool, permits: usize) -> bool {
    !hold || permits > 0
}

/// Holds a recorded response until its release, permit or the server's
/// drop: `None` once it may go, the 500 naming the hold when nobody
/// releases it within its bound. The bound runs on the injected clock,
/// announced once so the test advances past it only when waited for.
fn hold_wait(state: &Mutex<State>, arrived: &Condvar, clock: &Arc<dyn Clock>) -> Option<Response> {
    let until = {
        let state = lock(state);
        if !(state.hold && state.requests.len() >= state.hold_from) {
            return None;
        }
        clock.now().checked_add(state.hold_within)
    };
    // One announcement: the waiter is past its check and parked before
    // the test advances.
    #[cfg(test)]
    if let Some(acks) = lock(state).acks.as_ref() {
        match acks.send(WaitAck {
            phase: "to wait out the held response",
            thread: std::thread::current().id(),
            seq: 1,
            until,
        }) {
            Ok(()) | Err(_) => {}
        }
    }
    let mut guard = lock(state);
    loop {
        if !guard.hold {
            return None;
        }
        if guard.permits > 0 {
            guard.permits -= 1;
            return None;
        }
        // The bound wins over a simultaneous release, as the
        // real-clock wait it replaces did.
        if until.is_some_and(|until| clock.now() >= until) {
            return Some(Response::status(
                500,
                r#"{"error":"fakes: a held response was never released"}"#,
            ));
        }
        let predicate = |state: &mut State| hold_released(state.hold, state.permits);
        guard = support::clock::park(
            clock.as_ref(),
            until,
            Some(HOLD_POLL),
            arrived,
            guard,
            predicate,
        )
        .unwrap_or_else(|| lock(state));
    }
}

/// A test script's state: `script` in order, then the 500 saying it ran
/// out.
#[cfg(test)]
fn scripted(script: Vec<Response>) -> State {
    State {
        script: script.into_iter().collect(),
        fallback: Some(no_scripted_response()),
        ..State::default()
    }
}

fn no_scripted_response() -> Response {
    Response::status(
        500,
        r#"{"error":"fakes: no scripted response left for this request"}"#,
    )
}

/// The recorded request: credentials fingerprinted, exact `body_len`.
pub(crate) fn project(request: &ParsedRequest) -> Request {
    Request {
        method: request.method.clone(),
        path: fingerprint_query(&request.target),
        headers: request
            .headers
            .iter()
            .map(|(name, value)| {
                if CREDENTIAL_HEADERS.contains(&name.as_str()) {
                    (name.clone(), fingerprint(value))
                } else {
                    (name.clone(), value.clone())
                }
            })
            .collect(),
        body_len: request.body.len(),
        body: request.body.clone(),
    }
}

/// The response head: the status line, the scripted headers, the body's
/// measured length when `with_length`, and `connection: close`. A stalled
/// response carries its scripted `content-length` instead, since its body
/// is only a prefix of what it declares.
fn head(response: &Response, with_length: bool) -> String {
    let mut head = format!("HTTP/1.1 {} Fake\r\n", response.status);
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if with_length {
        head.push_str(&format!("content-length: {}\r\n", response.body.len()));
    }
    head.push_str("connection: close\r\n\r\n");
    head
}

/// The request target with any `key` query parameter's value replaced by
/// its fingerprint. Shared with the request reader's redacted `Debug`.
pub(crate) fn fingerprint_query(target: &str) -> String {
    let Some((path, query)) = target.split_once('?') else {
        return target.to_owned();
    };
    let query: Vec<String> = query
        .split('&')
        .map(|param| match param.split_once('=') {
            Some(("key", value)) => format!("key={}", fingerprint(value)),
            _ => param.to_owned(),
        })
        .collect();
    format!("{path}?{}", query.join("&"))
}

/// The derived wait includes the full test wait, server shutdown and margin.
#[cfg(test)]
#[test]
fn responder_turn_wait_budget_is_waits_plus_shutdown_and_margin() {
    assert_eq!(
        RESPONDER_TURN_WAIT,
        crate::deadline::WAITS + crate::http_server::SHUTDOWN_WITHIN + Duration::from_secs(8)
    );
}

#[cfg(test)]
#[test]
fn turn_state_waits_for_earlier_turn_but_not_for_matching_idle_turn() {
    let earlier_idle = TurnState {
        current: 3,
        running: false,
        stalled: false,
    };
    assert!(earlier_idle.blocked(4));
    assert!(earlier_idle.blocked(2));
    let matching_idle = TurnState {
        current: 3,
        running: false,
        stalled: false,
    };
    assert!(!matching_idle.blocked(3));
    let matching_running = TurnState {
        current: 3,
        running: true,
        stalled: false,
    };
    assert!(matching_running.blocked(3));
}

#[cfg(test)]
#[test]
fn turn_state_stalls_only_when_expired_and_blocked() {
    let waiting_for_earlier = TurnState {
        current: 3,
        running: false,
        stalled: false,
    };
    assert!(!waiting_for_earlier.should_stall(4, false));
    assert!(waiting_for_earlier.should_stall(4, true));
    assert!(!waiting_for_earlier.should_stall(2, false));
    let matching_running = TurnState {
        current: 3,
        running: true,
        stalled: false,
    };
    assert!(!matching_running.should_stall(3, false));
    assert!(matching_running.should_stall(3, true));
    let already_stalled = TurnState {
        current: 3,
        running: false,
        stalled: true,
    };
    assert!(!already_stalled.should_stall(4, true));
    let matching_idle = TurnState {
        current: 3,
        running: false,
        stalled: false,
    };
    assert!(!matching_idle.should_stall(3, true));
}

#[cfg(test)]
#[path = "provider_server_tests.rs"]
mod tests;
