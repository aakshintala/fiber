use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};

use contract::SessionId;
use contract::inbox::Delivery;
use contract::rules::Rules;
use fakes::clock::FakeClock;
use fakes::{NoRules, Scripted, ScriptedProvider, TempDir};
use log::Log;

use crate::{Loop, Model};

enum WorkspacePath {
    Default,
    Home,
}

/// Options for constructing the common test loop.
pub(crate) struct Builder {
    script: Vec<Scripted>,
    session_id: String,
    events_path: Option<PathBuf>,
    workspace_path: WorkspacePath,
    rules: Arc<dyn Rules>,
    wire: Option<Box<dyn FnOnce(Loop) -> Loop>>,
}

/// The loop and handles commonly retained by a loop test's `World`.
pub(crate) struct Started {
    pub(crate) home: TempDir,
    pub(crate) clock: Arc<FakeClock>,
    pub(crate) inbox: Sender<Delivery>,
    pub(crate) looped: Loop,
}

impl Builder {
    /// Starts with the scripted provider used by most loop tests.
    pub(crate) fn new(script: Vec<Scripted>) -> Self {
        Self {
            script,
            session_id: "s_test".into(),
            events_path: None,
            workspace_path: WorkspacePath::Default,
            rules: Arc::new(NoRules),
            wire: None,
        }
    }

    /// Uses `session_id` for the log directory and event stream.
    pub(crate) fn session_id(mut self, session_id: &str) -> Self {
        self.session_id = session_id.into();
        self
    }

    /// Resolves a relative event path against the temporary home directory.
    pub(crate) fn events_path(mut self, events_path: impl Into<PathBuf>) -> Self {
        self.events_path = Some(events_path.into());
        self
    }

    /// Uses the temporary home itself as the workspace.
    pub(crate) fn workspace_at_home(mut self) -> Self {
        self.workspace_path = WorkspacePath::Home;
        self
    }

    /// Uses `rules` for permission checks.
    pub(crate) fn rules(mut self, rules: Arc<dyn Rules>) -> Self {
        self.rules = rules;
        self
    }

    /// Applies test-specific wiring after the loop starts.
    pub(crate) fn wire(mut self, wire: impl FnOnce(Loop) -> Loop + 'static) -> Self {
        self.wire = Some(Box::new(wire));
        self
    }

    /// Builds a started loop and the handles its test world keeps.
    pub(crate) fn build(self) -> Started {
        let home = TempDir::new("fiber-loop-test");
        let workspace = match self.workspace_path {
            WorkspacePath::Default => home.path().join("workspace"),
            WorkspacePath::Home => home.path().to_path_buf(),
        };
        let credentials = home.path().join("credentials");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&credentials).unwrap();

        let clock = FakeClock::new();
        let dyn_clock: Arc<dyn contract::clock::Clock> = clock.clone();
        let session_id = self.session_id;
        let log = Arc::new(
            Log::create(
                home.path(),
                SessionId(session_id.clone()),
                Arc::clone(&dyn_clock),
            )
            .unwrap(),
        );
        let events_path = self
            .events_path
            .map(|path| home.path().join(path))
            .unwrap_or_else(|| home.path().join(&session_id).join("events.jsonl"));
        let (inbox, inbox_rx) = mpsc::channel();
        let provider = Arc::new(ScriptedProvider::new(self.script));
        let looped = Loop::start(
            crate::Session {
                log,
                provider: provider as Arc<dyn contract::provider::Provider>,
                model: Model {
                    reference: "fake/model".into(),
                    cost: None,
                    subscription: false,
                },
                prompt: crate::PromptInputs::new(
                    home.path().to_path_buf(),
                    "/bin/sh".into(),
                    events_path.display().to_string(),
                    dyn_clock,
                    fakes::CONTEXT_WINDOW,
                ),
                inbox: inbox_rx,
                tools: Vec::new(),
                permissions: crate::Permissions {
                    workspace: workspace.display().to_string(),
                    credentials,
                    credential_files: Vec::new(),
                    rules: self.rules,
                },
            },
            None,
        )
        .unwrap();
        let looped = match self.wire {
            Some(wire) => wire(looped),
            None => looped,
        };

        Started {
            home,
            clock,
            inbox,
            looped,
        }
    }
}
