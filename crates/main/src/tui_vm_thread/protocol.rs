//! Messages shared by the TUI VM caller and its worker.

use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use extensions::{LayoutRect, RenderOut, Span, TuiHandlerResult};
use serde_json::Value;

use super::Registration;

pub(super) struct Request {
    pub(super) call: Call,
    pub(super) timeout: Duration,
    pub(super) reply: Sender<Message>,
}

pub(super) enum Call {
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
    OnKey {
        slot: String,
        input: FocusedInput,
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

pub(super) enum FocusedInput {
    Key(String),
    Text(String),
    Paste(String),
}

pub(super) enum Message {
    Started(Option<Instant>),
    NeedBuiltin(BuiltinRequest),
    Done(Result<Output, extensions::Error>),
}

pub(super) enum LoadMessage {
    Started(Option<Instant>),
    Finished(Box<Result<Registration, extensions::Error>>),
}

pub(super) enum BuiltinRequest {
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

pub(super) enum Output {
    Lines(Vec<Vec<Span>>),
    Layout(Vec<(String, LayoutRect)>),
    Animated(RenderOut),
    Handler(TuiHandlerResult),
    Unit,
}
