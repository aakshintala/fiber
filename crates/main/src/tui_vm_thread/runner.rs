//! Runs each TUI VM and its calls on the owning worker thread.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use contract::clock::Clock;
use extensions::{LayoutRect, Span, TuiVm};
use serde_json::Value;

use super::Registration;
use super::protocol::*;

pub(super) fn run_vm(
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
        Call::OnKey {
            slot,
            input,
            session_id,
        } => {
            let input = match &input {
                FocusedInput::Key(key) => extensions::OnKeyInput::Key(key),
                FocusedInput::Text(text) => extensions::OnKeyInput::Text(text),
                FocusedInput::Paste(text) => extensions::OnKeyInput::Paste(text),
            };
            vm.run_on_key(&slot, input, session_id.as_deref())
                .map(Output::Boolean)
        }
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
