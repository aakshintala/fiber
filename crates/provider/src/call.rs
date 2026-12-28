//! One model call, ready to send, shared by the four protocols: each
//! protocol keeps its path, auth header, body and decoder, and builds this
//! call with them (`docs/model-routing.md`, "Protocols and providers").

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use contract::clock::Clock;
use contract::diag::{DebugLog, HttpRequest, PrefixHashes, ProviderPurpose, Timing};
use contract::events::CacheLifetime;
use contract::provider::{CallError, CallUsage, Delta, InputSize, ModelCall, ModelRequest, Reply};
use contract::shapes::Tokens;

#[cfg(test)]
pub(crate) use support::duration::duration_ms;

use crate::http::{self, Cancel};
use crate::redact::Secrets;
use crate::{Endpoint, Error};

/// A reply decoder run through a call: the stream, the call's cache
/// lifetime and the delta sink. A decoder that needs no lifetime drops it.
#[allow(
    clippy::result_large_err,
    reason = "the decode carries its partial alongside the error for the call's usage"
)]
pub(crate) type Decode = fn(
    &mut dyn BufRead,
    CacheLifetime,
    &mut dyn FnMut(Delta),
) -> Result<Reply, (Error, Option<CallUsage>)>;

/// What one observed model call records: the writer, the clock, the
/// attempt and the model. Immutable: a factory captures one route's
/// values and the loop passes the attempt explicitly, so no global or
/// mutable context names the call. The model is bound by the protocol's
/// `call_observed`, which knows its own endpoint; the direct test seam
/// binds it explicitly. The optional timing times one connector attempt
/// group as `net.connect`; without one the call still records its
/// `http_request` line over the plain connector.
#[derive(Clone)]
pub struct RequestObservation {
    log: Arc<dyn DebugLog>,
    clock: Arc<dyn Clock>,
    attempt: NonZeroU32,
    model: Option<String>,
    timing: Option<Timing>,
    cache_diagnostics: bool,
}

impl RequestObservation {
    /// Observes one call as `attempt` of its logical request, writing to
    /// `log` and stamping `clock`. The model binds later, per endpoint.
    pub fn new(log: Arc<dyn DebugLog>, clock: Arc<dyn Clock>, attempt: NonZeroU32) -> Self {
        Self {
            log,
            clock,
            attempt,
            model: None,
            timing: None,
            cache_diagnostics: false,
        }
    }

    /// Binds the model the call goes to: the endpoint's own id. Each
    /// native `call_observed` binds its own after the debugging check, so
    /// the ordinary path clones no model.
    pub fn with_model(mut self, model: String) -> Self {
        self.model = Some(model);
        self
    }

    /// Times the call's connector group through `timing`: one `net.connect`
    /// scope from the first socket attempt to the kept socket. The factory
    /// captures one route's callable and the loop passes the attempt
    /// explicitly, so no global or mutable context names the call.
    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = Some(timing);
        self
    }

    /// Asks the encoder for redacted prefix digests and the reported
    /// cache use: the observation then carries them into the line
    /// (`docs/prompt-cache.md`, "Cache diagnostics"). Off by default,
    /// so an unset `cache.diagnostics` changes no line.
    #[must_use]
    pub fn with_cache_diagnostics(mut self, on: bool) -> Self {
        self.cache_diagnostics = on;
        self
    }

    /// Whether the encoder hashes the request's cacheable segments: with
    /// the flag off it performs no digest work, branching before any
    /// hashing.
    pub(crate) fn cache_diagnostics(&self) -> bool {
        self.cache_diagnostics
    }

    /// Whether the writer records debug lines: an `info` writer runs the
    /// call unobserved.
    pub(crate) fn debugging(&self) -> bool {
        self.log.debugging()
    }
}

/// One model call's diagnostic record while it runs: the milestones every
/// `_ms` counts from the send start, and the bytes read so far. Built
/// once the send's outcome is known, finished exactly once when the call
/// returns or its open reader ends.
pub(crate) struct ObservationFinish {
    log: Arc<dyn DebugLog>,
    clock: Arc<dyn Clock>,
    provider: String,
    model: Option<String>,
    url: String,
    redact: Secrets,
    attempt: NonZeroU32,
    request_bytes: u64,
    start: Instant,
    headers_at: Option<Instant>,
    status: Option<u16>,
    first_token_at: Option<Instant>,
    bytes: u64,
    hashes: Option<PrefixHashes>,
    cache_read: Option<u64>,
    cache_write: Option<BTreeMap<String, u64>>,
    done: bool,
}

impl ObservationFinish {
    pub(crate) fn new(
        observation: &RequestObservation,
        provider: &str,
        url: &str,
        request_bytes: u64,
        start: Instant,
    ) -> Self {
        Self {
            log: Arc::clone(&observation.log),
            clock: Arc::clone(&observation.clock),
            provider: provider.to_owned(),
            model: observation.model.clone(),
            url: url.to_owned(),
            redact: Secrets::default(),
            attempt: observation.attempt,
            request_bytes,
            start,
            headers_at: None,
            status: None,
            first_token_at: None,
            bytes: 0,
            hashes: None,
            cache_read: None,
            cache_write: None,
            done: false,
        }
    }

    /// Records the response head: when it arrived and what status came.
    pub(crate) fn sent(&mut self, headers_at: Instant, status: u16) {
        self.headers_at = Some(headers_at);
        self.status = Some(status);
    }

    /// Records a sent failure's milestones: the head when it arrived and
    /// the bytes read so far. A send that failed before the head keeps
    /// both absent.
    pub(crate) fn dispatched(&mut self, dispatched: &crate::http::Dispatched) {
        self.headers_at = dispatched.headers_at;
        self.status = dispatched.status;
        self.bytes = dispatched.bytes_read;
    }

    /// Sets the secrets the recorded target is redacted with: the call's
    /// own, enriched by the send, with every fixed header value of this
    /// attempt. Only the recorded host and path go through it; the
    /// request itself is unchanged.
    pub(crate) fn set_redact(&mut self, redact: Secrets) {
        self.redact = redact;
    }

    /// Stamps the first streamed token, once: the first `Delta` of any
    /// kind latches it before the delta is forwarded, and a later one
    /// never overwrites it. Headers, framing and reads alone never set it.
    pub(crate) fn latch_first_token(&mut self) {
        if self.first_token_at.is_none() {
            self.first_token_at = Some(self.clock.now());
        }
    }

    /// Holds the response bytes read so far.
    pub(crate) fn set_bytes(&mut self, bytes: u64) {
        self.bytes = bytes;
    }

    /// Holds the encoder's redacted prefix digests, once, on the observed
    /// run path: absent on a send failure, so those lines stay out of a
    /// miss count.
    fn set_hashes(&mut self, hashes: PrefixHashes) {
        self.hashes = Some(hashes);
    }

    /// Holds what the decoded response reported: its cache read and its
    /// cache write keyed by lifetime. Called once, after a successful
    /// decode, so a line carrying usage always carries a 2xx status;
    /// absent on a send or decode failure.
    fn set_usage(&mut self, tokens: &Tokens) {
        self.cache_read = Some(tokens.cache_read);
        self.cache_write = Some(tokens.cache_write.clone());
    }

    /// Writes the one `http_request` line, once. A second call writes
    /// nothing: the open reader's error and its drop share this guard.
    pub(crate) fn finish(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        let total = self.clock.now();
        let (host, path) = http::sanitized_target(&self.url, &self.redact);
        let mut request =
            HttpRequest::for_provider(self.provider.clone(), ProviderPurpose::ModelCall);
        request.model = self.model.clone();
        request.host = host;
        request.path = path;
        request.status = self.status;
        request.attempt = self.attempt.get();
        request.request_bytes = self.request_bytes;
        request.response_bytes = self.bytes;
        request.headers_ms = self.headers_at.map(|at| ms_since(self.start, at));
        request.first_token_ms = self.first_token_at.map(|at| ms_since(self.start, at));
        request.total_ms = ms_since(self.start, total);
        request.prefix_hashes = self.hashes.clone();
        request.cache_read = self.cache_read;
        request.cache_write = self.cache_write.clone();
        self.log.http_request(&request);
    }
}

/// Whole milliseconds from `start` to `end`: truncated, saturating to
/// `u64::MAX`. A clock that runs backwards contributes zero: no panic
/// and no fabricated duration.
fn ms_since(start: Instant, end: Instant) -> u64 {
    support::duration::duration_ms(end.checked_duration_since(start).unwrap_or(Duration::ZERO))
}

/// One model call, ready to send.
pub struct Call {
    url: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
    input_size: InputSize,
    provider: String,
    login_advice: crate::LoginAdvice,
    signer: Option<Arc<dyn contract::signing::Signer>>,
    route: http::Route,
    cancel: Arc<Cancel>,
    secrets: Secrets,
    lifetime: CacheLifetime,
    hashes: Option<PrefixHashes>,
    decode: Decode,
    on_error: fn(Error) -> Error,
    observation: Option<RequestObservation>,
    /// Whether the response's `x-amzn-requestid` names the generation when
    /// the stream names none, as on `bedrock-converse`
    /// (`docs/model-routing.md`, "Bedrock Converse wire facts").
    named_by_request_id: bool,
}

impl Call {
    /// The call sending `body` to `url` with `headers`, decoded by
    /// `decode`. The reply's `input_size` is the call's.
    pub(crate) fn new(
        endpoint: &Endpoint,
        request: &ModelRequest,
        url: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        decode: Decode,
    ) -> Call {
        Call {
            input_size: crate::images::input_size(&body, request, endpoint.text_only),
            provider: endpoint.provider.clone(),
            login_advice: endpoint.login_advice,
            signer: endpoint.signer.clone(),
            route: http::Route::of(endpoint),
            cancel: Arc::default(),
            secrets: endpoint.secrets(),
            lifetime: request.cache_lifetime,
            hashes: None,
            url,
            headers,
            body,
            decode,
            on_error: std::convert::identity,
            observation: None,
            named_by_request_id: false,
        }
    }

    /// Takes the response's `x-amzn-requestid` as the generation's id, for a
    /// protocol whose stream names none. Without the header, or with an
    /// empty one, the generation stays unnamed and Fiber mints its id.
    #[must_use]
    pub(crate) fn named_by_request_id(self) -> Call {
        Call {
            named_by_request_id: true,
            ..self
        }
    }

    /// `decoded`, its generation named by `request_id` on a call that takes
    /// the request id; unchanged on any other call.
    #[allow(
        clippy::result_large_err,
        reason = "the decode carries its partial alongside the error for the call's usage"
    )]
    fn named(
        &self,
        mut decoded: Result<Reply, (Error, Option<CallUsage>)>,
        request_id: Option<String>,
    ) -> Result<Reply, (Error, Option<CallUsage>)> {
        if !self.named_by_request_id {
            return decoded;
        }
        let generation = match &mut decoded {
            Ok(reply) => &mut reply.generation_id,
            Err((_, Some(partial))) => &mut partial.generation_id,
            Err((_, None)) => return decoded,
        };
        *generation = request_id.map(contract::GenerationId);
        decoded
    }

    /// Carries the encoder's redacted prefix digests: the observed run
    /// path writes them into the line. Only a `call_observed` with the
    /// setting on builds one, so an unobserved or opted-out call carries
    /// none.
    #[must_use]
    pub(crate) fn with_hashes(mut self, hashes: PrefixHashes) -> Self {
        self.hashes = Some(hashes);
        self
    }

    /// Runs `hook` over a failed send's error, after `should_retry` is
    /// read from it. A decode failure never runs it.
    #[must_use]
    pub(crate) fn on_error(self, hook: fn(Error) -> Error) -> Call {
        Call {
            on_error: hook,
            ..self
        }
    }

    /// What each protocol's `call_observed` returns. An `info` writer runs
    /// the call exactly as an unobserved one, with no model cloned. The
    /// digests cost a second encoding, so `hashes` runs only with the cache
    /// diagnostics setting on.
    pub(crate) fn boxed_observed(
        mut self,
        observation: RequestObservation,
        model: &str,
        hashes: impl FnOnce() -> PrefixHashes,
    ) -> Box<dyn ModelCall> {
        if !observation.debugging() {
            return Box::new(self);
        }
        if observation.cache_diagnostics() {
            self = self.with_hashes(hashes());
        }
        Box::new(self.observed(observation.with_model(model.to_owned())))
    }

    /// Observes this call, writing one `http_request` line when the
    /// call was sent. At `info` the call runs exactly as an unobserved one
    /// does: no clock is read and no line is written.
    #[must_use]
    pub fn observed(self, observation: RequestObservation) -> Call {
        Call {
            observation: Some(observation),
            ..self
        }
    }

    /// The observation when it writes: `Some` only while the writer is at
    /// `debug`. An `info` writer passed here runs the call unchanged, with
    /// no clock read, no state and no line.
    fn active(&self) -> Option<&RequestObservation> {
        self.observation
            .as_ref()
            .filter(|observation| observation.debugging())
    }

    /// The secrets the recorded target is redacted with: the send's own,
    /// enriched with every fixed header value of this attempt.
    fn redact_with(&self, secrets: &Secrets) -> Secrets {
        let mut redact = secrets.clone();
        for (name, value) in &self.headers {
            redact.add_header(name, value);
        }
        redact
    }

    /// Sends the request and returns the reply's bytes, unread. An
    /// observation is not applied: only [`ModelCall::run`] writes a line.
    pub fn open(&self) -> Result<impl Read + use<>, Error> {
        let mut secrets = self.secrets.clone();
        http::post_signed(
            &self.url,
            &self.headers,
            &self.body,
            self.signer.as_deref(),
            &self.route,
            &self.cancel,
            &mut secrets,
        )
        .map(|(body, _, _)| body)
    }
}

impl ModelCall for Call {
    /// One `http_request` line when an observed request was sent, whatever
    /// the call returns. The total runs through decoding and the result, not
    /// merely the last byte read. A request never sent writes no line, and an
    /// unobserved call reads no clock.
    fn run(&self, sink: &mut dyn FnMut(Delta)) -> Result<Reply, CallError> {
        let observation = self.active();
        let observe = observation.map(|observation| http::SendObservation {
            clock: &observation.clock,
            timing: observation.timing.as_ref(),
        });
        let mut secrets = self.secrets.clone();
        let outcome = http::send_signed(
            &self.url,
            &self.headers,
            &self.body,
            self.signer.as_deref(),
            &self.route,
            &self.cancel,
            &mut secrets,
            observe.as_ref(),
        );
        // The record, built once the send's outcome is known: an unobserved
        // call or a request never sent leaves it absent and writes no line.
        let mut finish: Option<ObservationFinish> = None;
        let (decoded, should_retry) = match outcome {
            Ok(sent) => {
                finish = observation.zip(sent.stamps).map(|(observation, stamps)| {
                    let mut record = self.record(observation, stamps.start, &secrets);
                    record.sent(stamps.headers_at, stamps.status);
                    record
                });
                let mut counted = sent.stream;
                // The first `Delta` of any kind latches the token stamp
                // before it is forwarded; every delta reaches the caller
                // unchanged.
                let decoded = (self.decode)(
                    &mut BufReader::new(&mut counted),
                    self.lifetime,
                    &mut |delta| {
                        if let Some(record) = finish.as_mut() {
                            record.latch_first_token();
                        }
                        sink(delta);
                    },
                );
                // The buffered reader may have read ahead: the count, not
                // the reader's end, says what came. A decoded reply reports
                // its cache use only with the setting on; a failure or an
                // unflagged observation leaves it absent, so those lines
                // stay out of a miss count.
                if let Some(record) = finish.as_mut() {
                    record.set_bytes(counted.consumed());
                    if observation.is_some_and(RequestObservation::cache_diagnostics)
                        && let Ok(reply) = &decoded
                    {
                        record.set_usage(&reply.tokens);
                    }
                }
                (self.named(decoded, sent.request_id), sent.should_retry)
            }
            Err(failed) => {
                finish = observation
                    .zip(failed.sent)
                    .map(|(observation, dispatched)| {
                        let mut record = self.record(observation, dispatched.start, &secrets);
                        record.dispatched(&dispatched);
                        record
                    });
                let should_retry = failed.error.should_retry();
                (Err(((self.on_error)(failed.error), None)), should_retry)
            }
        };
        let result = self.finish_send(&secrets, decoded, should_retry);
        if let Some(record) = finish.as_mut() {
            record.finish();
        }
        result
    }

    fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Call {
    /// The record of a sent request. The bytes went out, so their digests are
    /// known even when the reply then fails.
    fn record(
        &self,
        observation: &RequestObservation,
        start: Instant,
        secrets: &Secrets,
    ) -> ObservationFinish {
        // The request body's length as posted: the same figure as the
        // call's `InputSize::bytes`.
        let mut record = ObservationFinish::new(
            observation,
            &self.provider,
            &self.url,
            self.body.len() as u64,
            start,
        );
        record.set_redact(self.redact_with(secrets));
        if let Some(hashes) = &self.hashes {
            record.set_hashes(hashes.clone());
        }
        record
    }

    /// Builds the call's result from its decoded reply: the cancel that
    /// landed ends it, whatever it returned.
    #[allow(
        clippy::result_large_err,
        reason = "the error is the model call's, returned unchanged"
    )]
    fn finish_send(
        &self,
        secrets: &Secrets,
        decoded: Result<Reply, (Error, Option<CallUsage>)>,
        should_retry: Option<bool>,
    ) -> Result<Reply, CallError> {
        let input_size = self.input_size;
        // Whatever a cancelled call returns, the cancel ended it.
        if self.cancel.is_cancelled() {
            return Err(CallError::Cancelled {
                usage: crate::unfinished::carried(&decoded, input_size),
            });
        }
        let usage = crate::unfinished::carried(&decoded, input_size);
        match decoded {
            Ok(mut reply) => {
                reply.input_size = input_size;
                Ok(reply)
            }
            Err((error, _)) => Err(CallError::Failed {
                failure: error.failure(&self.provider, self.login_advice, secrets),
                should_retry,
                usage,
            }),
        }
    }
}

/// The headers every request sends, in order: `content-type`, `accept`
/// naming the reply's framing (`text/event-stream`, or AWS's
/// `application/vnd.amazon.eventstream`), each of `fixed` (such as
/// Anthropic's `anthropic-version`, which stays between `accept` and
/// `user-agent` so an endpoint's own repeat of the name reads as today),
/// `user-agent`, the auth header when there is one, each of the endpoint's
/// own headers, then the cache key under `cache_key_header` when one is set.
pub(crate) fn base_headers(
    endpoint: &Endpoint,
    accept: &str,
    fixed: &[(&str, &str)],
    auth: Option<(&str, String)>,
    cache_key_header: Option<&str>,
    cache_key: &str,
) -> Vec<(String, String)> {
    let mut headers = vec![
        ("content-type".to_owned(), "application/json".to_owned()),
        ("accept".to_owned(), accept.to_owned()),
    ];
    headers.extend(
        fixed
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
    );
    headers.push((
        "user-agent".to_owned(),
        concat!("fiber/", env!("CARGO_PKG_VERSION")).to_owned(),
    ));
    if let Some((name, value)) = auth {
        headers.push((name.to_owned(), value));
    }
    headers.extend(endpoint.headers.iter().cloned());
    if let Some(name) = cache_key_header {
        headers.push((name.to_owned(), cache_key.to_owned()));
    }
    headers
}

#[cfg(test)]
#[path = "call_tests.rs"]
mod tests;
