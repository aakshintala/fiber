//! The stdio MCP server used by a delegate on another harness
//! (`docs/delegates.md`, "Delegates on another harness"). It exposes only
//! the tools its caller supplies.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Read, Write};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use contract::ErrorCode;
use contract::emit::Emit;
use contract::shapes::ContentPart;
use contract::tool::{Cancel, Tool};
use serde_json::{Map, Value, json};
use support::cancel::Token;

use crate::pipes::MAX_LINE;
use crate::rpc;
use crate::server::PROTOCOL_VERSION;
const SERVER_NOT_INITIALIZED: i64 = -32002;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const PARSE_ERROR: i64 = -32700;

type SharedOutput<W> = Arc<Mutex<W>>;
type ActiveCalls = Arc<Mutex<BTreeMap<String, Token>>>;

/// Why the stdio server could not finish.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// Reading a request line failed.
    #[error("could not read MCP request: {0}")]
    Read(#[source] io::Error),
    /// Writing a response line failed.
    #[error("could not write MCP response: {0}")]
    Write(#[source] io::Error),
    /// One request line exceeded the stdio input limit.
    #[error("MCP request exceeded the input limit")]
    RequestTooLong,
    /// A tool worker could not write its response.
    #[error("could not write MCP tool response: {0}")]
    WorkerWrite(String),
    /// A tool worker could not be started.
    #[error("could not start MCP tool worker: {0}")]
    WorkerSpawn(#[source] io::Error),
    /// A tool worker panicked before writing its response.
    #[error("an MCP tool worker panicked")]
    WorkerPanicked,
}

impl ServeError {
    /// The stable code for each stdio server failure (`docs/errors.md`,
    /// "Where a code comes from").
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Read(_) | Self::Write(_) | Self::WorkerWrite(_) | Self::WorkerSpawn(_) => {
                ErrorCode::IoFailed
            }
            Self::RequestTooLong => ErrorCode::TooLarge,
            Self::WorkerPanicked => ErrorCode::ToolError,
        }
    }
}

/// Serves `tools/list` and `tools/call` as newline-delimited JSON-RPC over a
/// buffered reader and writer. End of input cancels and joins every active call.
pub fn serve<R, W>(
    tools: Vec<Box<dyn Tool>>,
    version: &str,
    reader: R,
    writer: W,
) -> Result<(), ServeError>
where
    R: BufRead,
    W: Write + Send + 'static,
{
    let tools = tools
        .into_iter()
        .map(Arc::<dyn Tool>::from)
        .collect::<Vec<_>>();
    let mut dispatch = Dispatch {
        output: Arc::new(Mutex::new(writer)),
        active: Arc::new(Mutex::new(BTreeMap::new())),
        worker_write_error: Arc::new(Mutex::new(None)),
        workers: Vec::new(),
    };
    let mut server = Server {
        tools,
        version: version.to_owned(),
        state: State::Uninitialized,
    };

    let read_result = read_requests(reader, &mut server, &mut dispatch);
    cancel_active(&dispatch.active);
    let mut worker_panicked = false;
    for worker in dispatch.workers.drain(..) {
        worker_panicked |= worker.join().is_err();
    }
    read_result?;
    if worker_panicked {
        return Err(ServeError::WorkerPanicked);
    }
    if let Some(error) = lock(&dispatch.worker_write_error).take() {
        return Err(ServeError::WorkerWrite(error));
    }
    Ok(())
}

fn read_requests<R, W>(
    mut reader: R,
    server: &mut Server,
    dispatch: &mut Dispatch<W>,
) -> Result<(), ServeError>
where
    R: BufRead,
    W: Write + Send + 'static,
{
    loop {
        let mut line = Vec::new();
        let bytes = reader
            .by_ref()
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(ServeError::Read)?;
        if bytes == 0 {
            return Ok(());
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.len() > MAX_LINE {
            return Err(ServeError::RequestTooLong);
        }
        server.handle_line(&String::from_utf8_lossy(&line), dispatch)?;
    }
}

struct Dispatch<W> {
    output: SharedOutput<W>,
    active: ActiveCalls,
    worker_write_error: Arc<Mutex<Option<String>>>,
    workers: Vec<JoinHandle<()>>,
}

struct Server {
    tools: Vec<Arc<dyn Tool>>,
    version: String,
    state: State,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Uninitialized,
    AwaitingInitialized,
    Ready,
}

impl Server {
    fn handle_line<W>(&mut self, line: &str, dispatch: &mut Dispatch<W>) -> Result<(), ServeError>
    where
        W: Write + Send + 'static,
    {
        let request: Value = match serde_json::from_str(line) {
            Ok(request) => request,
            Err(_) => {
                return self.error(&dispatch.output, Value::Null, PARSE_ERROR, "Parse error");
            }
        };
        let Some(object) = request.as_object() else {
            return self.error(
                &dispatch.output,
                Value::Null,
                INVALID_REQUEST,
                "Invalid Request",
            );
        };
        let id = valid_id(object.get("id"));
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return self.error(
                &dispatch.output,
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "Invalid Request",
            );
        }
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            return self.error(
                &dispatch.output,
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "Invalid Request",
            );
        };
        if object.contains_key("id") && id.is_none() {
            return self.error(
                &dispatch.output,
                Value::Null,
                INVALID_REQUEST,
                "Invalid Request",
            );
        }
        let params = object.get("params").cloned().unwrap_or_else(|| json!({}));
        let Some(id) = id else {
            self.notification(method, &params, &dispatch.active);
            return Ok(());
        };
        self.request(method, params, id, dispatch)
    }

    fn notification(&mut self, method: &str, params: &Value, active: &ActiveCalls) {
        match method {
            "notifications/initialized" => {
                if self.state == State::AwaitingInitialized {
                    self.state = State::Ready;
                }
            }
            "notifications/cancelled" => cancel_request(active, params),
            _ => {}
        }
    }

    fn request<W>(
        &mut self,
        method: &str,
        params: Value,
        id: Value,
        dispatch: &mut Dispatch<W>,
    ) -> Result<(), ServeError>
    where
        W: Write + Send + 'static,
    {
        match method {
            "ping" => self.result(&dispatch.output, id, json!({})),
            "initialize" => self.initialize(&dispatch.output, id, &params),
            "notifications/initialized" | "notifications/cancelled" => {
                self.error(&dispatch.output, id, INVALID_REQUEST, "Invalid Request")
            }
            "tools/list" => {
                if self.state != State::Ready {
                    return self.error(
                        &dispatch.output,
                        id,
                        SERVER_NOT_INITIALIZED,
                        "Server not initialized",
                    );
                }
                if !params.is_object() {
                    return self.error(&dispatch.output, id, INVALID_PARAMS, "Invalid params");
                }
                let tools = self
                    .tools
                    .iter()
                    .map(|tool| tool.definition())
                    .collect::<Vec<_>>();
                let mut tools = tools;
                tools.sort_by(|left, right| left.name.cmp(&right.name));
                let tools = tools
                    .into_iter()
                    .map(|tool| {
                        json!({
                            "name": tool.name,
                            "description": tool.description,
                            "inputSchema": tool.input_schema,
                        })
                    })
                    .collect::<Vec<_>>();
                self.result(&dispatch.output, id, json!({"tools": tools}))
            }
            "tools/call" => {
                if self.state != State::Ready {
                    return self.error(
                        &dispatch.output,
                        id,
                        SERVER_NOT_INITIALIZED,
                        "Server not initialized",
                    );
                }
                self.call(params, id, dispatch)
            }
            _ => self.error(&dispatch.output, id, METHOD_NOT_FOUND, "Method not found"),
        }
    }

    fn initialize<W>(
        &mut self,
        output: &SharedOutput<W>,
        id: Value,
        params: &Value,
    ) -> Result<(), ServeError>
    where
        W: Write + Send + 'static,
    {
        if self.state != State::Uninitialized {
            return self.error(output, id, INVALID_REQUEST, "Already initialized");
        }
        let Some(params) = params.as_object() else {
            return self.error(output, id, INVALID_PARAMS, "Invalid params");
        };
        if params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .is_none()
        {
            return self.error(output, id, INVALID_PARAMS, "Invalid params");
        }
        let response = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "fiber", "version": self.version.clone()},
        });
        self.state = State::AwaitingInitialized;
        self.result(output, id, response)
    }

    fn call<W>(
        &self,
        params: Value,
        id: Value,
        dispatch: &mut Dispatch<W>,
    ) -> Result<(), ServeError>
    where
        W: Write + Send + 'static,
    {
        let Some(params) = params.as_object() else {
            return self.error(&dispatch.output, id, INVALID_PARAMS, "Invalid params");
        };
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return self.error(&dispatch.output, id, INVALID_PARAMS, "Invalid params");
        };
        let Some(arguments) = params.get("arguments").and_then(Value::as_object) else {
            return self.error(&dispatch.output, id, INVALID_PARAMS, "Invalid params");
        };
        let Some(tool) = self
            .tools
            .iter()
            .find(|tool| tool.definition().name == name)
            .cloned()
        else {
            return self.tool_error(&dispatch.output, id, format!("Unknown tool: {name}"));
        };
        let Some(call_key) = id_key(&id) else {
            return self.error(&dispatch.output, id, INVALID_REQUEST, "Invalid Request");
        };
        let token = Token::new();
        {
            let mut calls = lock(&dispatch.active);
            if calls.contains_key(&call_key) {
                return self.error(
                    &dispatch.output,
                    id,
                    INVALID_REQUEST,
                    "Duplicate request id",
                );
            }
            calls.insert(call_key.clone(), token.clone());
        }
        let arguments = arguments.clone();
        let output = Arc::clone(&dispatch.output);
        let active = Arc::clone(&dispatch.active);
        let worker_write_error = Arc::clone(&dispatch.worker_write_error);
        let worker = thread::Builder::new()
            .spawn(move || {
                let response = call_tool(tool.as_ref(), &arguments, &token);
                if let Err(error) = write_response(&output, &rpc::encode_result(&id, &response)) {
                    *lock(&worker_write_error) = Some(error.to_string());
                }
                lock(&active).remove(&call_key);
            })
            .map_err(ServeError::WorkerSpawn)?;
        dispatch.workers.push(worker);
        Ok(())
    }

    fn result<W>(
        &self,
        output: &SharedOutput<W>,
        id: Value,
        result: Value,
    ) -> Result<(), ServeError>
    where
        W: Write + Send + 'static,
    {
        write_response(output, &rpc::encode_result(&id, &result)).map_err(ServeError::Write)
    }

    fn error<W>(
        &self,
        output: &SharedOutput<W>,
        id: Value,
        code: i64,
        message: &str,
    ) -> Result<(), ServeError>
    where
        W: Write + Send + 'static,
    {
        write_response(output, &rpc::encode_error(&id, code, message)).map_err(ServeError::Write)
    }

    fn tool_error<W>(
        &self,
        output: &SharedOutput<W>,
        id: Value,
        message: String,
    ) -> Result<(), ServeError>
    where
        W: Write + Send + 'static,
    {
        self.result(
            output,
            id,
            json!({"content": [{"type": "text", "text": message}], "isError": true}),
        )
    }
}

fn call_tool(tool: &dyn Tool, arguments: &Map<String, Value>, cancel: &dyn Cancel) -> Value {
    if let Err(error) = tool.effects(arguments) {
        return json!({
            "content": [{"type": "text", "text": error.to_string()}],
            "isError": true,
        });
    }
    let output = tool.run(arguments, cancel, &Silent);
    let content = output
        .content
        .into_iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(json!({"type": "text", "text": text})),
            ContentPart::Image { .. } | ContentPart::Pdf(_) => Some(json!({
                "type": "text",
                "text": "This MCP server cannot return binary tool content."
            })),
            ContentPart::Unknown => None,
        })
        .collect::<Vec<_>>();
    json!({"content": content, "isError": output.error.is_some()})
}

struct Silent;

impl Emit for Silent {
    fn emit(&self, _event: &contract::events::Event) {}
}

fn valid_id(id: Option<&Value>) -> Option<Value> {
    id.filter(|id| id.is_string() || id.is_number()).cloned()
}

fn id_key(id: &Value) -> Option<String> {
    id.as_str()
        .map(|id| format!("s:{id}"))
        .or_else(|| id.as_number().map(|id| format!("n:{id}")))
}

fn cancel_request(active: &ActiveCalls, params: &Value) {
    let Some(id) = params
        .as_object()
        .and_then(|params| params.get("requestId"))
        .and_then(id_key)
    else {
        return;
    };
    if let Some(token) = lock(active).get(&id) {
        token.cancel();
    }
}

fn cancel_active(active: &ActiveCalls) {
    for token in lock(active).values() {
        token.cancel();
    }
}

fn write_response<W: Write>(output: &SharedOutput<W>, response: &str) -> io::Result<()> {
    let mut output = lock(output);
    writeln!(output, "{response}")?;
    output.flush()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
#[path = "serve_tests.rs"]
mod tests;
