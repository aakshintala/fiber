use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use contract::SessionId;
use contract::hook::Hooks;
use contract::inbox::Delivery;
use contract::provider::Provider;
use contract::rules::Rules;
use contract::tool::Tool;
use fakes::clock::FakeClock;
use fakes::{NoRules, Scripted, ScriptedProvider, TempDir};
use log::{Log, Watcher};

use crate::{Loop, Model};

enum WorkspacePath {
    Default,
    Home,
}

type ProviderWrapper =
    Box<dyn FnOnce(Arc<ScriptedProvider>, Sender<Delivery>) -> Arc<dyn Provider>>;
type WorkspacePrepare = Box<dyn FnOnce(&Path)>;
type LoopWire = Box<dyn FnOnce(Loop) -> Loop>;

/// Parses a canonical session ID or maps a readable fixture label to one.
pub(crate) fn fixture_id(label: &str) -> SessionId {
    if let Ok(id) = SessionId::parse(label) {
        return id;
    }
    let suffix = label.strip_prefix("s_").unwrap_or(label);
    let hex = if suffix
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        format!("{suffix:0<16}")
    } else {
        let mut hex = String::new();
        for byte in suffix.bytes().take(8) {
            hex.push_str(&format!("{byte:02x}"));
        }
        hex.push_str(&"0".repeat(16 - hex.len()));
        hex
    };
    SessionId::parse(&format!("s_{hex}"))
        .expect("test fixture label maps to a canonical session ID")
}

enum ProviderChoice {
    Scripted,
    Injected(Arc<dyn Provider>),
    Wrapped(ProviderWrapper),
}

/// Options for constructing the common test loop.
pub(crate) struct Builder {
    script: Vec<Scripted>,
    session_id: String,
    clock: Option<Arc<FakeClock>>,
    events_path: Option<PathBuf>,
    workspace_path: WorkspacePath,
    provider: ProviderChoice,
    tools: Vec<Arc<dyn Tool>>,
    rules: Arc<dyn Rules>,
    hooks: Option<Arc<dyn Hooks>>,
    prepare: Option<WorkspacePrepare>,
    inbox: Option<(Sender<Delivery>, Receiver<Delivery>)>,
    answerable: Option<bool>,
    watch: bool,
    wire: Option<LoopWire>,
}

/// The loop and handles commonly retained by a loop test's `World`.
pub(crate) struct Started {
    pub(crate) home: TempDir,
    pub(crate) dir: PathBuf,
    pub(crate) clock: Arc<FakeClock>,
    pub(crate) log: Arc<Log>,
    pub(crate) inbox: Sender<Delivery>,
    pub(crate) scripted_provider: Arc<ScriptedProvider>,
    pub(crate) watcher: Option<Watcher>,
    pub(crate) looped: Loop,
}

impl Builder {
    /// Starts with the scripted provider used by most loop tests.
    pub(crate) fn new(script: Vec<Scripted>) -> Self {
        Self {
            script,
            session_id: "s_05c85dd431fb8428".into(),
            clock: None,
            events_path: None,
            workspace_path: WorkspacePath::Default,
            provider: ProviderChoice::Scripted,
            tools: Vec::new(),
            rules: Arc::new(NoRules),
            hooks: None,
            prepare: None,
            inbox: None,
            answerable: None,
            watch: false,
            wire: None,
        }
    }

    /// Uses `session_id` for the log directory and event stream.
    pub(crate) fn session_id(mut self, session_id: &str) -> Self {
        self.session_id = session_id.into();
        self
    }

    /// Uses a test's clock when its injected provider needs the same one.
    pub(crate) fn clock(mut self, clock: Arc<FakeClock>) -> Self {
        self.clock = Some(clock);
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

    /// Uses a test-specific provider instead of the scripted one.
    pub(crate) fn provider(mut self, provider: Arc<dyn Provider>) -> Self {
        self.provider = ProviderChoice::Injected(provider);
        self
    }

    /// Wraps the scripted provider with test-specific call behavior.
    pub(crate) fn wrap_provider(
        mut self,
        wrap: impl FnOnce(Arc<ScriptedProvider>, Sender<Delivery>) -> Arc<dyn Provider> + 'static,
    ) -> Self {
        self.provider = ProviderChoice::Wrapped(Box::new(wrap));
        self
    }

    /// Registers `tools` under the built-in tool source.
    pub(crate) fn tools(mut self, tools: Vec<Arc<dyn Tool>>) -> Self {
        self.tools = tools;
        self
    }

    /// Uses `rules` for permission checks.
    pub(crate) fn rules(mut self, rules: Arc<dyn Rules>) -> Self {
        self.rules = rules;
        self
    }

    /// Installs `hooks` on the started loop.
    pub(crate) fn hooks(mut self, hooks: Option<Arc<dyn Hooks>>) -> Self {
        self.hooks = hooks;
        self
    }

    /// Runs `prepare` on the workspace before the loop starts.
    pub(crate) fn prepare(mut self, prepare: impl FnOnce(&Path) + 'static) -> Self {
        self.prepare = Some(Box::new(prepare));
        self
    }

    /// Uses the test-held inbox channel.
    pub(crate) fn inbox(mut self, inbox: Sender<Delivery>, inbox_rx: Receiver<Delivery>) -> Self {
        self.inbox = Some((inbox, inbox_rx));
        self
    }

    /// Sets whether the loop can answer requests without a client.
    pub(crate) fn answerable(mut self, answerable: bool) -> Self {
        self.answerable = Some(answerable);
        self
    }

    /// Subscribes before the loop starts and returns its watcher.
    pub(crate) fn watch(mut self) -> Self {
        self.watch = true;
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
        if let Some(prepare) = self.prepare {
            prepare(&workspace);
        }

        let clock = self.clock.unwrap_or_else(FakeClock::new);
        let dyn_clock: Arc<dyn contract::clock::Clock> = clock.clone();
        let session_id = self.session_id;
        let log = Arc::new(
            Log::create(
                home.path(),
                SessionId::parse(&session_id).expect("canonical session ID"),
                Arc::clone(&dyn_clock),
            )
            .unwrap(),
        );
        let dir = home.path().join(&session_id);
        let events_path = self
            .events_path
            .map(|path| home.path().join(path))
            .unwrap_or_else(|| dir.join("events.jsonl"));
        let watcher = self.watch.then(|| log.watch());
        let (inbox, inbox_rx) = self.inbox.unwrap_or_else(mpsc::channel);
        let scripted_provider = Arc::new(ScriptedProvider::new(self.script));
        let provider = match self.provider {
            ProviderChoice::Scripted => Arc::clone(&scripted_provider) as Arc<dyn Provider>,
            ProviderChoice::Injected(provider) => provider,
            ProviderChoice::Wrapped(wrap) => wrap(Arc::clone(&scripted_provider), inbox.clone()),
        };
        let mut looped = Loop::start(
            crate::Session {
                log: Arc::clone(&log),
                provider,
                model: Model {
                    reference: "fake/model".into(),
                    cost: None,
                    subscription: false,
                },
                prompt: crate::PromptInputs::new(
                    home.path().to_path_buf(),
                    "/bin/sh".into(),
                    events_path.display().to_string(),
                    Arc::clone(&dyn_clock),
                    fakes::CONTEXT_WINDOW,
                ),
                inbox: inbox_rx,
                tools: self
                    .tools
                    .into_iter()
                    .map(|tool| ("builtin".to_owned(), tool))
                    .collect(),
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
        if let Some(answerable) = self.answerable {
            looped = looped.answerable(answerable);
        }
        if let Some(wire) = self.wire {
            looped = wire(looped);
        }
        if let Some(hooks) = self.hooks {
            looped = looped.hooks(hooks);
        }

        Started {
            home,
            dir,
            clock,
            log,
            inbox,
            scripted_provider,
            watcher,
            looped,
        }
    }
}
