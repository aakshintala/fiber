//! One `recent` worker per connection (`docs/invocation.md`, "The hub"):
//! pages are built off the thread that reads the connection's commands, so a
//! later command, such as `directories`, does not wait behind them. One
//! worker answers them in the order they came.

use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, mpsc};

use contract::{CommandId, ErrorCode};
use serde_json::{Map, Value};

use crate::connection::{Hub, Refused};
use crate::feed::{answer, recent_for_hub};

type Job = (CommandId, Map<String, Value>);

/// The connection's `recent` queue, its worker started by the first one.
#[derive(Default)]
pub(crate) struct Pages {
    jobs: Option<mpsc::Sender<Job>>,
}

impl Pages {
    pub(crate) fn submit(
        &mut self,
        id: CommandId,
        args: Map<String, Value>,
        hub: &Arc<Hub>,
        writer: &Arc<Mutex<UnixStream>>,
    ) {
        if self.jobs.is_none() {
            let (out, inbox) = mpsc::channel::<Job>();
            let (h, w) = (Arc::clone(hub), Arc::clone(writer));
            let spawned = crate::connection::spawn(hub, "hub-recent", move || {
                for (id, args) in inbox {
                    answer(&w, &h, &id, recent_for_hub(&h, &args));
                }
            });
            if let Err(error) = spawned {
                let refused = Refused {
                    code: ErrorCode::IoFailed,
                    message: format!("The listing could not start: {error}."),
                };
                answer(writer, hub, &id, Err(refused));
                return;
            }
            self.jobs = Some(out);
        }
        // The worker ends only when this sender drops, so a send reaches it.
        if let Some(jobs) = &self.jobs {
            jobs.send((id, args)).unwrap_or(());
        }
    }
}
