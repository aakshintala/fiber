//! The configuration views on the app (`docs/tui.md`, "Swapped views"):
//! which one is open, the seam they read and write through, the theme a
//! choice queued for the loop, and the last call's prompt size, which a
//! reload's cache rebuild costs. One view is open at a time; while it is,
//! it takes every key but Ctrl+C.

mod credential;

use std::path::PathBuf;
use std::sync::Arc;

use contract::ErrorCode;
use contract::commands::{Command, McpServerArgs};
use contract::events::UsageRecorded;
use contract::events::{CommandAccepted, CommandRejected, CommandResult};
use contract::{Envelope, SessionId};
use serde_json::Value;

use super::{App, Effect, doctor_view};
use crate::ThemeSetting;
use crate::configure::{Configure, ConfigureError, Layer, Saved};
use crate::keys::{Edit, Key};
use crate::login_view::Login;
use crate::login_worker::{LoginJob, LoginStart, LoginStep, LoginTicket, LoginWorker};
use crate::logout_view::Logout;
use crate::mcp_view::Mcp;
use crate::rules_view::Rules;
use crate::settings_view::{Act, BUILT_IN_THEMES, Ctx, Request, Screen, Settings, THEME};
use crate::skills_view::Skills;
use crate::swapped::{Frame, Spot};
use crate::tools_view::Tools;

/// What a view says when the terminal has nothing to address.
pub(in crate::app) const UNAVAILABLE: &str = "Not available in this terminal.";

/// A configuration view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigView {
    /// `/settings`.
    Settings,
    /// `/theme`: the theme picker, opened on its choices.
    Theme,
    /// `/tools`.
    Tools,
    /// `/skills`.
    Skills,
    /// `/rules`.
    Rules,
    /// `/login`.
    Login,
    /// `/logout`: built by the slash table below.
    Logout,
    /// `/mcp`.
    Mcp,
    /// `/credential`.
    Credential,
    /// `/doctor`: the report `fiber doctor` prints.
    Doctor,
}

/// The open view.
#[derive(Debug)]
enum Open {
    /// `/settings`.
    Settings(Box<Settings>),
    /// `/tools`.
    Tools(Tools),
    /// `/skills`.
    Skills(Skills),
    /// `/rules`.
    Rules(Rules),
    /// `/login`.
    Login(Login),
    /// `/logout`.
    Logout(Logout),
    /// `/mcp`.
    Mcp(Mcp),
    /// `/credential`.
    Credential(credential::Picker),
    /// `/doctor`: the scrolled list and the snapshot lines.
    Doctor(Box<doctor_view::Doctor>),
}

impl Open {
    /// The asking view's rejection: only for the id of the command it
    /// sent. Every other view keeps what it shows.
    fn rejected(&mut self, id: &str, message: &str) {
        match self {
            Open::Tools(tools) => tools.rejected(id, message),
            Open::Skills(skills) => skills.rejected(id, message),
            Open::Mcp(mcp) => mcp.rejected(id, message),
            Open::Credential(picker) => picker.rejected(id, message),
            // `/logout` and `/doctor` send nothing: neither waits on
            // an answer.
            Open::Logout(_) | Open::Doctor(..) => {}
            Open::Settings(_) | Open::Rules(_) | Open::Login(_) => {}
        }
    }
}

/// `/tools` waiting for the `tools` command `id` sent.
fn build_tools(id: String, ctx: &Ctx<'_>) -> Open {
    Open::Tools(Tools::open(id, ctx))
}

/// `/mcp` waiting for the `mcp_servers` command `id` sent.
fn build_mcp(id: String, _ctx: &Ctx<'_>) -> Open {
    Open::Mcp(Mcp::open(id))
}

/// `/skills` waiting for the `skills` command `id` sent.
fn build_skills(id: String, ctx: &Ctx<'_>) -> Open {
    Open::Skills(Skills::open(id, ctx))
}

/// The configuration views' state.
#[derive(Default)]
pub(in crate::app) struct ConfigViews {
    /// The seam the views read and write through, if `main` installed one
    /// before the first frame.
    seam: Option<Arc<dyn Configure>>,
    /// Hub-only operations; the configuration seam also points here remotely.
    remote: Option<Arc<crate::remote::Remote>>,
    /// The model-list reader the loop thread and the start pick read
    /// through: the same function take_reads hands the thread.
    models: Option<crate::ReadModels>,
    /// The feedback report writer `main` injected: the loop thread
    /// writes through it, and none writes nothing.
    feedback: Option<crate::WriteFeedback>,
    /// The doctor report reader `main` injected: the `/doctor` view
    /// shows its snapshot, and none opens the Unavailable shape.
    doctor: Option<contract::feedback::ReadDoctor>,
    /// Reads only the first startup blocker and whether its fix is a key.
    doctor_blocker: Option<contract::feedback::ReadDoctorBlocker>,
    /// The login opened automatically while completing first-run setup.
    automatic_login: bool,
    /// A command the settings screen asked to run after a home session starts.
    pub(super) after_start_command: Option<String>,
    /// The sole owner of an outstanding hub editor copy.
    copy: Option<crate::remote::RemoteCopy>,
    /// The open view.
    open: Option<Open>,
    /// A theme chosen and not yet applied by the loop.
    theme: Option<ThemeSetting>,
    /// The latest call's prompt size in tokens, and its session.
    usage: Option<(SessionId, u64)>,
    /// The browser login tickets handed out, in order: incremented before
    /// use, so the first ticket is 1. Tickets stay distinct until the
    /// counter saturates at `u64::MAX`, which is then handed out again
    /// for every later start.
    tickets: LoginTicket,
    /// The browser login start the loop has not picked up yet.
    pending_login: Option<LoginStart>,
    /// The MCP logins not yet answered, as (session, server, command id):
    /// they outlive the `/mcp` view that sent them.
    mcp_logins: Vec<(contract::SessionId, String, String)>,
    /// The newest credential query and saving switch awaiting answers.
    credential: credential::Waits,
}

impl App {
    /// Opens the login for first-run without changing the home draft.
    pub(crate) fn open_first_run_login(&mut self) -> Effect {
        let draft = std::mem::take(&mut self.draft);
        let effect = self.open_config_view(ConfigView::Login);
        self.draft = draft;
        self.config_views.automatic_login = true;
        effect
    }

    /// Sets the seam the views read and write through.
    pub(crate) fn set_configure(&mut self, seam: Arc<dyn Configure>) {
        self.config_views.seam = Some(seam);
    }

    /// Sets the model-list reader the start pick reads through.
    pub(crate) fn set_models(&mut self, models: Option<crate::ReadModels>) {
        self.config_views.models = models;
    }

    /// Sets the feedback report writer the loop writes through.
    pub(crate) fn set_feedback(&mut self, writer: Option<crate::WriteFeedback>) {
        self.config_views.feedback = writer;
    }

    /// Sets the doctor report reader the `/doctor` view shows.
    pub(crate) fn set_doctor(&mut self, reader: Option<contract::feedback::ReadDoctor>) {
        self.config_views.doctor = reader;
    }

    /// Sets the narrow reader for home startup blockers.
    pub(crate) fn set_doctor_blocker(
        &mut self,
        reader: Option<contract::feedback::ReadDoctorBlocker>,
    ) {
        self.config_views.doctor_blocker = reader;
    }

    /// The feedback report writer, absent with nothing to write through.
    pub(crate) fn feedback_writer(&self) -> Option<crate::WriteFeedback> {
        self.config_views.feedback.clone()
    }

    /// The model-list reader, absent with no list to read.
    pub(in crate::app) fn models_reader(&self) -> Option<crate::ReadModels> {
        self.config_views.models.clone()
    }

    /// Installs the hub seam and its remote editor and search operations.
    pub(crate) fn set_remote(&mut self, remote: Arc<crate::remote::Remote>) {
        self.config_views.seam = Some(Arc::clone(&remote) as Arc<dyn Configure>);
        self.config_views.remote = Some(remote);
    }

    /// The remote operations, absent on local terminals.
    pub(crate) fn remote(&self) -> Option<Arc<crate::remote::Remote>> {
        self.config_views.remote.clone()
    }

    /// The seam the views and the model picker write through.
    pub(crate) fn configure_seam(&self) -> Option<Arc<dyn Configure>> {
        self.config_views.seam.clone()
    }

    /// The effective client-side editor command, if configured.
    pub(crate) fn editor_setting(&mut self) -> Option<String> {
        // `tui.editor` is the client's: a remote terminal reads its own
        // file, which needs no link to the hub.
        let rows = match self.remote() {
            Some(remote) => remote.client_settings(&self.launch_overrides),
            None => self
                .configure_seam()?
                .settings(&self.workspace()?, &self.launch_overrides),
        };
        rows.ok()?
            .into_iter()
            .find(|row| row.key == "tui.editor")
            .and_then(|row| crate::settings_view::current_text(&row.value))
    }

    /// Runs `/theme <name>`: saves the named theme to the global file
    /// and applies it at once, without opening the picker. The whole
    /// name is matched exactly against the built-ins and the seam's
    /// file themes, so `solar dawn` is one theme and `Light` is
    /// unknown; an unknown name is refused with a notice naming it,
    /// and nothing changes. With nothing addressable, a notice says
    /// so and nothing changes.
    pub(in crate::app) fn theme_command(&mut self, name: &str) -> Effect {
        self.draft.clear();
        let Some(seam) = self.configure_seam() else {
            return Effect::None;
        };
        let Some(workspace) = self.view_workspace() else {
            // A failed remote read already pushed its notice; a local
            // terminal with no workspace says the view is unavailable.
            if self.remote().is_none() {
                self.push_notice(ErrorCode::IoFailed, UNAVAILABLE.to_owned());
            }
            return Effect::None;
        };
        let known = BUILT_IN_THEMES
            .iter()
            .map(|name| (*name).to_owned())
            .chain(seam.themes(&workspace));
        if !known.into_iter().any(|known| known == name) {
            self.push_notice(
                ErrorCode::InvalidArguments,
                format!("Unknown theme \"{name}\"."),
            );
            return Effect::None;
        }
        let text = Value::String(name.to_owned()).to_string();
        match self.write_global(THEME, &text) {
            Some(Ok(_)) => self.config_act(Act::Theme(seam.theme(&workspace, name))),
            Some(Err(error)) => {
                self.push_notice(
                    ErrorCode::IoFailed,
                    format!("Could not save {THEME}: {}", error.message),
                );
                Effect::None
            }
            // Unreachable: this runs only after `view_workspace` found
            // an address, which is also what `write_global` writes to.
            None => Effect::None,
        }
    }

    /// Saves one setting's text to the global configuration through the
    /// seam, as `fiber config set` would (`docs/tui.md`, "Layout",
    /// "The rail"). A failed save and each warning is a notice, so it
    /// shows on the frame drawn next, keeping the live width. With no
    /// local workspace the write goes to the hub-global file.
    pub(crate) fn save_setting(&mut self, key: &str, value: &str) {
        let Some(result) = self.write_global(key, value) else {
            return;
        };
        match result {
            Ok(saved) => {
                for warning in saved.warnings {
                    self.push_notice(ErrorCode::ConfigInvalid, warning);
                }
            }
            Err(error) => self.push_notice(
                ErrorCode::IoFailed,
                format!("Could not save {key}: {}", error.message),
            ),
        }
    }

    /// The workspace a configuration view reads: the one in use, or the
    /// hub-global parent with no local workspace. `None` when the
    /// hub-global read fails (after its notice) or a local terminal names
    /// none.
    fn view_workspace(&mut self) -> Option<PathBuf> {
        if self.installing() {
            self.push_notice(ErrorCode::IoFailed, Self::INSTALLING_TEXT.to_owned());
            return None;
        }
        match self.workspace() {
            Some(workspace) => Some(workspace),
            None => {
                let remote = self.remote()?;
                match remote.global_parent() {
                    Ok(parent) => Some(parent),
                    Err(error) => {
                        self.push_notice(
                            ErrorCode::IoFailed,
                            format!("Could not load configuration: {}", error.message),
                        );
                        None
                    }
                }
            }
        }
    }

    /// Writes one global setting: at the workspace in use through the
    /// seam, or at the hub-global parent with no local workspace. `None`
    /// with nothing to address; the caller keeps its own notice.
    pub(in crate::app) fn write_global(
        &self,
        key: &str,
        text: &str,
    ) -> Option<Result<Saved, ConfigureError>> {
        let seam = self.configure_seam()?;
        if self.installing() {
            return Some(Err(ConfigureError {
                code: contract::ErrorCode::IoFailed,
                message: Self::INSTALLING_TEXT.to_owned(),
            }));
        }
        Some(match self.workspace() {
            Some(workspace) => seam.set(&workspace, Layer::Global, key, text),
            // With no local workspace the hub-global parent stands in
            // for the workspace: on a remote terminal the seam is the
            // remote, so this writes the hub global file, client-owned
            // keys to the local client dir, as `set` does. A local
            // terminal names none and has no remote: nothing to address.
            None => {
                let remote = self.remote()?;
                let parent = match remote.global_parent() {
                    Ok(parent) => parent,
                    Err(error) => return Some(Err(error)),
                };
                seam.set(&parent, Layer::Global, key, text)
            }
        })
    }

    /// Opens `/login` with `provider` focused, using the same swapped-view
    /// and install-guard rules as `open_config_view`.
    pub(crate) fn open_login_on(&mut self, provider: &str) -> Effect {
        if self.installing() {
            self.push_notice(ErrorCode::IoFailed, Self::INSTALLING_TEXT.to_owned());
            return Effect::None;
        }
        self.draft.clear();
        self.model_picker.close();
        self.close_session_view();
        self.config_views.open = None;
        let Some(seam) = self.configure_seam() else {
            return Effect::None;
        };
        let Some(workspace) = self.view_workspace() else {
            return Effect::None;
        };
        let open = Open::Login(Login::open_on(
            &self.config_ctx(seam.as_ref(), &workspace),
            provider,
        ));
        self.config_views.open = Some(open);
        Effect::None
    }

    /// Opens `view`, closing any open, its unsaved edit dropped.
    pub(crate) fn open_config_view(&mut self, view: ConfigView) -> Effect {
        self.open_config_view_on(view, None)
    }

    /// Opens a configuration view with an optional setting row focused.
    pub(crate) fn open_config_view_on(&mut self, view: ConfigView, focus: Option<&str>) -> Effect {
        if self.installing() {
            self.push_notice(ErrorCode::IoFailed, Self::INSTALLING_TEXT.to_owned());
            return Effect::None;
        }
        self.draft.clear();
        self.model_picker.close();
        self.close_session_view();
        self.config_views.open = None;
        let Some(seam) = self.configure_seam() else {
            self.push_notice(ErrorCode::IoFailed, UNAVAILABLE.to_owned());
            return Effect::None;
        };
        let open = match view {
            // `/doctor` reads a local snapshot through no seam reader:
            // with no reader a notice says the view is unavailable, and
            // a capture failure keeps a notice and opens nothing.
            ConfigView::Doctor => match self.config_views.doctor.clone() {
                None => {
                    self.push_notice(ErrorCode::IoFailed, UNAVAILABLE.to_owned());
                    return Effect::None;
                }
                Some(reader) => match reader() {
                    Ok(report) => Open::Doctor(Box::new(doctor_view::Doctor::open(report))),
                    Err(text) => {
                        self.push_notice(ErrorCode::IoFailed, text);
                        return Effect::None;
                    }
                },
            },
            ConfigView::Credential => {
                let Some((id, line)) = self.send_config_command(Command::Credentials) else {
                    return Effect::None;
                };
                self.outbox.pending.insert(
                    id.clone(),
                    (super::Kind::Command, crate::input::Draft::default()),
                );
                self.outbox.wait(&id, super::Waiting::Credentials);
                self.config_views.open = Some(Open::Credential(credential::Picker::open(id)));
                return Effect::Send(vec![line]);
            }
            ConfigView::Settings => {
                let Some(workspace) = self.view_workspace() else {
                    return Effect::None;
                };
                let ctx = self.config_ctx(seam.as_ref(), &workspace);
                let settings = match focus {
                    Some(key) => Settings::open_on(&ctx, self.launch_overrides.clone(), key),
                    None => Settings::open(&ctx, self.launch_overrides.clone()),
                };
                Open::Settings(Box::new(settings))
            }
            ConfigView::Theme => {
                let Some(workspace) = self.view_workspace() else {
                    return Effect::None;
                };
                Open::Settings(Box::new(Settings::open_theme(
                    &self.config_ctx(seam.as_ref(), &workspace),
                    self.launch_overrides.clone(),
                )))
            }
            ConfigView::Tools => {
                return self.open_asking(seam, Command::Tools, build_tools);
            }
            ConfigView::Skills => {
                return self.open_asking(seam, Command::Skills, build_skills);
            }
            ConfigView::Rules => {
                let Some(workspace) = self.view_workspace() else {
                    return Effect::None;
                };
                Open::Rules(Rules::open(&self.config_ctx(seam.as_ref(), &workspace)))
            }
            ConfigView::Mcp => {
                return self.open_asking(seam, Command::McpServers, build_mcp);
            }
            ConfigView::Login => {
                let Some(workspace) = self.view_workspace() else {
                    return Effect::None;
                };
                Open::Login(Login::open(&self.config_ctx(seam.as_ref(), &workspace)))
            }
            ConfigView::Logout => {
                let Some(workspace) = self.view_workspace() else {
                    return Effect::None;
                };
                Open::Logout(Logout::open(&self.config_ctx(seam.as_ref(), &workspace)))
            }
        };
        self.config_views.open = Some(open);
        Effect::None
    }

    /// Sends `command` with `args` to the session on screen: the sent
    /// line and its id, for the caller to record and send. Nothing when
    /// no session is attached.
    fn send_config_command(&mut self, command: Command) -> Option<(String, String)> {
        let (session, _) = self.command_session()?;
        let id = support::mint("c_");
        let line = super::session_line(&contract::CommandId(id.clone()), &session, command);
        Some((id, line))
    }

    /// Opens a view on the session on screen that waits for its command's
    /// answer: sends `command` and opens what `build` makes of its id.
    /// With no session attached the notice is pushed and nothing opens.
    fn open_asking(
        &mut self,
        seam: Arc<dyn Configure>,
        command: Command,
        build: fn(String, &Ctx<'_>) -> Open,
    ) -> Effect {
        let Some((id, line)) = self.send_config_command(command) else {
            return Effect::None;
        };
        let Some(workspace) = self.view_workspace() else {
            return Effect::None;
        };
        let ctx = self.config_ctx(seam.as_ref(), &workspace);
        self.outbox.wait(&id, super::Waiting::ConfigAsk);
        self.config_views.open = Some(build(id, &ctx));
        Effect::Send(vec![line])
    }

    /// Closes any open configuration view, so another swapped view can take
    /// its place.
    pub(in crate::app) fn close_config_view(&mut self) {
        self.config_views.open = None;
    }

    /// Whether a configuration view is open.
    pub(crate) fn config_view_open(&self) -> bool {
        self.config_views.open.is_some()
    }

    /// The open view's height: the attached conversation's, or the
    /// screen's on home. The frame drawn and the list's paging use one
    /// number.
    fn config_view_height(&self) -> usize {
        if self.on_home() {
            usize::from(self.screen.height())
        } else {
            self.conversation_height()
        }
    }

    /// The width the views draw in: the conversation column attached, the
    /// screen on home. Every draw after a resize wraps at the new width.
    fn config_view_width(&self) -> usize {
        // The text panes wrap at the width they draw in: the
        // conversation column attached, the screen on home.
        if self.on_home() {
            usize::from(self.screen.width())
        } else {
            usize::from(self.column_width())
        }
    }

    /// What a call needs: the seam, the workspace, the view's rows and
    /// the last call's prompt size on the session on screen.
    fn config_ctx<'a>(&self, seam: &'a dyn Configure, workspace: &'a std::path::Path) -> Ctx<'a> {
        let height = self.config_view_height();
        let width = self.config_view_width();
        let usage = self
            .config_views
            .usage
            .as_ref()
            .filter(|(session, _)| self.session() == Some(session))
            .map(|(_, tokens)| *tokens);
        let local_launch = matches!(
            &self.home.launch.location,
            crate::LaunchLocation::Local { .. }
        );
        let workspace_here = local_launch.then(|| self.workspace()).flatten();
        let canonical_workspace = workspace_here
            .as_ref()
            .and_then(|workspace| std::fs::canonicalize(workspace).ok());
        let home = workspace_here.and(self.home_path.clone());
        // The attached session's widgets, in arrival order: the
        // panel-cards checklist lists them. A remote terminal's panel
        // already holds the widgets it was sent.
        let widgets = self
            .panel_state()
            .widgets()
            .iter()
            .map(|widget| (widget.extension.clone(), widget.widget.clone()))
            .collect();
        Ctx {
            seam,
            workspace,
            canonical_workspace,
            home,
            widgets,
            height,
            width,
            usage,
        }
    }

    /// Hands `key` to the open view. `None` with no view open, and for
    /// Ctrl+C, which goes on to the quit flow.
    pub(in crate::app) fn config_view_key(&mut self, key: &Key) -> Option<Effect> {
        if self.config_views.open.is_none() || *key == Key::CtrlC {
            return None;
        }
        let height = self.config_view_height();
        let width = self.config_view_width();
        if let Some(Open::Credential(picker)) = &mut self.config_views.open {
            let pick = picker.key(key, height);
            return Some(self.credential_pick(pick));
        }
        // `/doctor` shows a local snapshot through no seam: Esc and
        // scrolling never reach the configure seam or a workspace.
        if let Some(Open::Doctor(doctor)) = &mut self.config_views.open {
            let act = doctor.key(key, width, height);
            return Some(self.config_act(act));
        }
        let Some(seam) = self.configure_seam() else {
            return Some(Effect::None);
        };
        let Some(workspace) = self.view_workspace() else {
            return Some(Effect::None);
        };
        self.settle_settings_picker();
        let ctx = self.config_ctx(seam.as_ref(), &workspace);
        let restore_blockers =
            *key == Key::Esc && matches!(self.config_views.open, Some(Open::Login(_)));
        let blocker = restore_blockers.then(|| {
            // Keep reader absence distinct from an installed reader with no blocker.
            self.config_views.doctor_blocker.as_ref().map(|read| read())
        });
        let act = match &mut self.config_views.open {
            Some(Open::Settings(settings)) => settings.key(key, &ctx),
            Some(Open::Tools(tools)) => tools.key(key, &ctx),
            Some(Open::Skills(skills)) => skills.key(key, &ctx),
            Some(Open::Mcp(mcp)) => mcp.key(key, &ctx),
            Some(Open::Rules(rules)) => rules.key(key, &ctx),
            Some(Open::Login(login)) => login.key(key, &ctx),
            Some(Open::Logout(logout)) => logout.key(key, &ctx),
            // The early routes above keep `/doctor` and the picker out
            // of the seam match: named here for exhaustiveness.
            Some(Open::Doctor(..)) => esc(key),
            Some(Open::Credential(_)) | None => esc(key),
        };
        if restore_blockers && matches!(act, Act::Close) {
            if let Some(Some(blocker)) = blocker {
                let (lines, keys) = match blocker {
                    Some((line, key)) => (vec![line], vec![key]),
                    None => (Vec::new(), Vec::new()),
                };
                self.set_home_blockers(lines, keys);
            }
            self.config_views.automatic_login = false;
        }
        Some(self.config_act_then_requests(act))
    }

    /// Shifts the open configuration view's window one wheel step through
    /// its own entry point: an open edit field takes Up/Down without
    /// scrolling, so the wheel is swallowed there and never retargets
    /// the row the field edits. `None` with no view open. Never an
    /// Up/Down step: the keys keep their own path.
    pub(in crate::app) fn config_view_wheel(&mut self, up: bool) -> Option<Effect> {
        self.config_views.open.as_ref()?;
        let height = self.config_view_height();
        let width = self.config_view_width();
        if let Some(Open::Credential(picker)) = &mut self.config_views.open {
            let pick = picker.wheel(up, height);
            return Some(self.credential_pick(pick));
        }
        // `/doctor` shows a local snapshot through no seam, as its keys do.
        if let Some(Open::Doctor(doctor)) = &mut self.config_views.open {
            let act = doctor.wheel(up, width, height);
            return Some(self.config_act(act));
        }
        let Some(seam) = self.configure_seam() else {
            return Some(Effect::None);
        };
        let Some(workspace) = self.view_workspace() else {
            return Some(Effect::None);
        };
        self.settle_settings_picker();
        let ctx = self.config_ctx(seam.as_ref(), &workspace);
        let act = match &mut self.config_views.open {
            Some(Open::Settings(settings)) => settings.wheel(up, &ctx),
            Some(Open::Tools(tools)) => tools.wheel(up, &ctx),
            Some(Open::Skills(skills)) => skills.wheel(up, &ctx),
            Some(Open::Mcp(mcp)) => mcp.wheel(up, &ctx),
            Some(Open::Rules(rules)) => rules.wheel(up, &ctx),
            Some(Open::Login(login)) => login.wheel(up, &ctx),
            Some(Open::Logout(logout)) => logout.wheel(up, &ctx),
            // The early routes above keep `/doctor` and the picker out
            // of the seam match: named here for exhaustiveness. Neither
            // scrolls, so the wheel is swallowed.
            Some(Open::Doctor(..) | Open::Credential(_)) | None => Act::Stay,
        };
        Some(self.config_act(act))
    }

    /// Hands an editing key to the open view's field. `None` with no view
    /// open.
    pub(in crate::app) fn config_view_edit(&mut self, edit: &Edit) -> Option<Effect> {
        self.config_views.open.as_ref()?;
        // `/doctor` has no field: edits change nothing, through no seam.
        if matches!(self.config_views.open, Some(Open::Doctor(..))) {
            return Some(Effect::None);
        }
        let Some(seam) = self.configure_seam() else {
            return Some(Effect::None);
        };
        let Some(workspace) = self.view_workspace() else {
            return Some(Effect::None);
        };
        self.settle_settings_picker();
        let ctx = self.config_ctx(seam.as_ref(), &workspace);
        let act = match &mut self.config_views.open {
            Some(Open::Settings(settings)) => settings.edit_key(edit.clone(), &ctx),
            Some(Open::Tools(tools)) => {
                tools.edit_key(edit);
                Act::Stay
            }
            Some(Open::Mcp(_)) => Act::Stay,
            Some(Open::Skills(skills)) => {
                skills.edit_key(edit);
                Act::Stay
            }
            Some(Open::Rules(rules)) => rules.edit_key(edit, &ctx),
            Some(Open::Login(login)) => {
                login.edit_key(edit);
                Act::Stay
            }
            // `/logout` has no field: nothing takes an edit.
            Some(Open::Logout(_)) => Act::Stay,
            // The early route above keeps `/doctor` out of the
            // seam match: named here for exhaustiveness.
            Some(Open::Doctor(..)) => Act::Stay,
            Some(Open::Credential(_)) | None => Act::Stay,
        };
        Some(self.config_act_then_requests(act))
    }

    /// A click on the open view's `spot`.
    pub(in crate::app) fn config_view_click(&mut self, spot: Spot) -> Effect {
        let height = self.config_view_height();
        let width = self.config_view_width();
        if let Some(Open::Credential(picker)) = &mut self.config_views.open {
            let pick = picker.click(spot, height);
            return self.credential_pick(pick);
        }
        // `/doctor` routes only action rows through its local report view.
        if let Some(Open::Doctor(doctor)) = &mut self.config_views.open
            && matches!(spot, Spot::Row(_))
        {
            let act = doctor.click(spot, width, height);
            return self.config_act(act);
        }
        // `/doctor` uses no configure seam; shared close targets remain below.
        let act = match spot {
            // The picker's `x` cancels like Esc: with the theme choices
            // open the capture is queued first, then the view closes.
            Spot::Close => {
                let restore = match &self.config_views.open {
                    Some(Open::Settings(settings)) => settings.choices_entry(),
                    _ => None,
                };
                self.config_views.open = None;
                if let Some(entry) = restore {
                    return self.config_act(Act::Theme(entry));
                }
                return Effect::None;
            }
            Spot::Row(_) | Spot::Switch { .. } | Spot::Revoke(_) | Spot::Item(_) => {
                let Some(seam) = self.configure_seam() else {
                    return Effect::None;
                };
                let Some(workspace) = self.view_workspace() else {
                    return Effect::None;
                };
                self.settle_settings_picker();
                let ctx = self.config_ctx(seam.as_ref(), &workspace);
                match &mut self.config_views.open {
                    Some(Open::Settings(settings)) => settings.click(spot, &ctx),
                    Some(Open::Tools(tools)) => tools.click(spot, &ctx),
                    Some(Open::Skills(skills)) => skills.click(spot, &ctx),
                    Some(Open::Mcp(mcp)) => mcp.click(spot, &ctx),
                    Some(Open::Rules(rules)) => rules.click(spot, &ctx),
                    Some(Open::Login(login)) => login.click(spot, &ctx),
                    Some(Open::Logout(logout)) => logout.click(spot, &ctx),
                    // The early route above keeps `/doctor` out of the
                    // seam match: named here for exhaustiveness.
                    Some(Open::Doctor(..)) => Act::Stay,
                    Some(Open::Credential(_)) | None => Act::Stay,
                }
            }
            // Only the model picker draws cells with targets of their
            // own; here a cell is never pushed.
            Spot::Cell(_, _) | Spot::Esc => Act::Stay,
        };
        self.config_act_then_requests(act)
    }

    /// Whether `/settings` is open and waiting on the model picker.
    #[cfg(test)]
    pub(in crate::app) fn settings_awaiting_model(&self) -> bool {
        matches!(&self.config_views.open, Some(Open::Settings(settings)) if settings.awaiting_model())
    }

    /// A model picker that closed without choosing leaves `/settings`
    /// waiting for nothing: it wrote nothing, and its row stays focused.
    fn settle_settings_picker(&mut self) {
        if !self.model_picker_open()
            && let Some(Open::Settings(settings)) = &mut self.config_views.open
        {
            settings.model_cancelled();
        }
    }

    /// Runs a command-table entry after closing `/settings`.
    fn config_screen_command(&mut self, command: &str) -> Effect {
        self.config_views.open = None;
        if matches!(self.phase, super::Phase::Attached { .. }) {
            self.draft.set(command);
            return self.built_in().unwrap_or(Effect::None);
        }
        self.config_views.after_start_command = Some(command.to_owned());
        self.draft.clear();
        if matches!(self.phase, super::Phase::Starting) {
            self.start_session_for_settings()
        } else {
            Effect::None
        }
    }

    /// Whether the settings screen is waiting for the home session's
    /// command table before running its requested command.
    pub(super) fn has_after_start_command(&self) -> bool {
        self.config_views.after_start_command.is_some()
    }

    /// Runs the queued settings command through the same slash-command
    /// table used for typed input after `/commands` has been folded.
    pub(super) fn run_after_start_command(&mut self) -> Effect {
        let Some(command) = self.config_views.after_start_command.take() else {
            return Effect::None;
        };
        self.draft.set(&command);
        self.built_in().unwrap_or(Effect::None)
    }

    /// Discards a command queued for a home start that failed.
    pub(super) fn clear_after_start_command(&mut self) {
        self.config_views.after_start_command = None;
    }

    /// Carries out what the view asked, then what `/settings` asked of the
    /// app: a screen row opens its screen, and a model row opens the model
    /// picker over the view. The view names no slash command and writes
    /// no pseudo-key for either.
    fn config_act_then_requests(&mut self, act: Act) -> Effect {
        let effect = self.config_act(act);
        let request = match &mut self.config_views.open {
            Some(Open::Settings(settings)) => settings.take_request(),
            _ => None,
        };
        let asked = match request {
            None => Effect::None,
            Some(Request::Screen(screen)) => match screen {
                Screen::Keys => self.open_keys(),
                Screen::ScopedModels => self.scoped_models_command(),
                Screen::ReviewerNotes | Screen::Credentials => {
                    let command = screen.row().map_or("", |row| row.command);
                    self.config_screen_command(command)
                }
                Screen::Rules => self.open_config_view(ConfigView::Rules),
                Screen::Tools => self.open_config_view(ConfigView::Tools),
                Screen::Skills => self.open_config_view(ConfigView::Skills),
                Screen::Mcp => self.open_config_view(ConfigView::Mcp),
            },
            Some(Request::Model) => self.open_model_picker_over_settings(),
        };
        if matches!(effect, Effect::None) {
            asked
        } else {
            effect
        }
    }

    /// The model picker's choice, when it was opened for a `/settings`
    /// row: saved to that row's key and layer, byte for byte, and nothing
    /// else. No session is commanded, no home chip changes and no global
    /// default is written. A refused save keeps the picker open and says
    /// why. `None` when the picker was opened for anything else.
    pub(in crate::app) fn settings_choice(
        &mut self,
        choice: &crate::model_picker::Choice,
    ) -> Option<Effect> {
        let Some(Open::Settings(settings)) = &self.config_views.open else {
            return None;
        };
        if !settings.awaiting_model() {
            return None;
        }
        if choice.session_only {
            self.push_notice(
                ErrorCode::Usage,
                "A setting is saved, never for one session only.".to_owned(),
            );
            return Some(Effect::None);
        }
        let Some(seam) = self.configure_seam() else {
            return Some(Effect::None);
        };
        let Some(workspace) = self.view_workspace() else {
            return Some(Effect::None);
        };
        let ctx = self.config_ctx(seam.as_ref(), &workspace);
        let Some(Open::Settings(settings)) = &mut self.config_views.open else {
            return None;
        };
        if settings.choose_model(&choice.reference, &ctx) {
            self.model_picker.close();
        } else if let Some(said) = settings.last_said().map(str::to_owned) {
            self.push_notice(ErrorCode::IoFailed, said);
        }
        Some(Effect::None)
    }

    fn clear_first_run_on_save(&mut self) {
        if self.login_view().is_some_and(Login::stored) {
            self.first_run_no_credential = false;
        }
    }

    /// Carries out what the view asked.
    fn config_act(&mut self, act: Act) -> Effect {
        match act {
            Act::Stay => {
                self.clear_first_run_on_save();
                let finished = self.config_views.automatic_login
                    && self.login_view().is_some_and(Login::ended_successfully);
                if finished {
                    self.config_views.automatic_login = false;
                    self.config_views.open = None;
                    if self.home.launch.model.is_none() {
                        self.open_model_picker(crate::model_picker::Mode::Choose);
                        self.model_picker.unselect_for_first_run();
                    }
                }
                Effect::None
            }
            Act::Close => {
                self.config_views.open = None;
                Effect::None
            }
            Act::Theme(setting) => {
                self.config_views.theme = Some(setting);
                Effect::None
            }
            Act::OpenLocal(file) => {
                let file = file
                    .or_else(|| self.remote().map(|remote| remote.local_global_file()))
                    .or_else(|| self.configure_seam().map(|seam| seam.global_file()));
                let Some(file) = file else {
                    self.push_notice(ErrorCode::IoFailed, UNAVAILABLE.to_owned());
                    return Effect::None;
                };
                Effect::OpenFile(crate::editor::OpenFile {
                    path: file,
                    line: None,
                })
            }
            Act::Open(file) => {
                let Some(remote) = self.remote() else {
                    return Effect::OpenFile(crate::editor::OpenFile {
                        path: file,
                        line: None,
                    });
                };
                // With no local workspace only a hub-global file has an
                // address; a project-scoped file fails on the notice path.
                let fetched = match self.workspace() {
                    Some(workspace) => remote.fetch_file(&workspace, &file),
                    None => remote.fetch_file_global(&file),
                };
                let copy = fetched
                    .map_err(|error| error.message)
                    .and_then(|(text, version)| {
                        crate::remote::RemoteCopy::create(
                            &std::env::temp_dir(),
                            &file,
                            &text,
                            version,
                        )
                        .map_err(|error| error.to_string())
                    });
                match copy {
                    Ok(copy) => {
                        let temp = copy.temp.clone();
                        self.config_views.copy = Some(copy);
                        Effect::OpenFile(crate::editor::OpenFile {
                            path: temp,
                            line: None,
                        })
                    }
                    Err(message) => {
                        self.notices.push(ErrorCode::IoFailed, message);
                        Effect::None
                    }
                }
            }
            Act::Login(name) => {
                let Some(seam) = self.configure_seam() else {
                    return Effect::None;
                };
                // Tickets stay distinct until the counter saturates at
                // `u64::MAX`, which is then handed out again for every
                // later start: below saturation every start advances.
                self.config_views.tickets = self.config_views.tickets.next();
                let ticket = self.config_views.tickets;
                self.config_views.pending_login = Some(LoginStart {
                    ticket,
                    name,
                    seam,
                    job: LoginJob::Browser,
                });
                if let Some(Open::Login(login)) = &mut self.config_views.open {
                    login.wait(ticket);
                }
                Effect::None
            }
            Act::Reviewer(name) => {
                let Some(seam) = self.configure_seam() else {
                    return Effect::None;
                };
                // The key is stored; only the reviewer read runs, on a
                // fresh ticket with the same saturation rule as a login.
                self.config_views.tickets = self.config_views.tickets.next();
                let ticket = self.config_views.tickets;
                let label = match self.config_views.open.as_ref() {
                    Some(Open::Login(login)) => login.reviewer_label(),
                    _ => None,
                };
                self.config_views.pending_login = Some(LoginStart {
                    ticket,
                    name: name.clone(),
                    seam,
                    job: LoginJob::Reviewer { label },
                });
                if let Some(Open::Login(login)) = &mut self.config_views.open {
                    login.wait_reviewer(ticket, name);
                }
                self.clear_first_run_on_save();
                Effect::None
            }
            Act::McpReconnect(server) => self.send_mcp_driver(
                Command::McpReconnect(McpServerArgs {
                    server: server.clone(),
                }),
                &server,
                false,
            ),
            Act::McpLogin(server) => self.send_mcp_driver(
                Command::McpLogin(McpServerArgs {
                    server: server.clone(),
                }),
                &server,
                true,
            ),
            Act::Copy(url) => {
                // As a focused link's `y`: the copy goes through OSC 52
                // and, on a local session, the system clipboard as well.
                self.copied = true;
                Effect::Copy(url)
            }
        }
    }

    /// Sends a per-server driver command for the open MCP view and
    /// remembers its id as the server's wait: the answer clears the wait
    /// and queries the rows again. Nothing when no session is attached.
    fn send_mcp_driver(&mut self, command: Command, server: &str, login: bool) -> Effect {
        let Some((id, line)) = self.send_config_command(command) else {
            return Effect::None;
        };
        if let Some(Open::Mcp(mcp)) = &mut self.config_views.open {
            mcp.sent(server, id.clone(), login);
        }
        if login && let Some((session, _)) = self.command_session() {
            self.config_views
                .mcp_logins
                .push((session, server.to_owned(), id.clone()));
        }
        self.schedule_login_poll();
        self.outbox.wait(&id, super::Waiting::ConfigAsk);
        Effect::Send(vec![line])
    }

    /// Re-sends `mcp_servers` for the open MCP view: its answer fills
    /// what `expect` names. Nothing when no session is attached.
    fn remcp_query(&mut self) -> Vec<String> {
        let Some((id, line)) = self.send_config_command(Command::McpServers) else {
            return Vec::new();
        };
        if let Some(Open::Mcp(mcp)) = &mut self.config_views.open {
            mcp.expect(id.clone());
        }
        self.outbox.wait(&id, super::Waiting::ConfigAsk);
        vec![line]
    }

    /// Forgets the MCP login `id` answered or rejected, if it is one.
    fn end_mcp_login(&mut self, id: &str) {
        self.config_views
            .mcp_logins
            .retain(|(_, _, login)| login != id);
    }

    /// Gives the open MCP view the waits of the logins still in flight on
    /// the session on screen: a reopened view did not send them.
    fn resume_mcp_logins(&mut self) {
        let Some((session, _)) = self.command_session() else {
            return;
        };
        if let Some(Open::Mcp(mcp)) = &mut self.config_views.open {
            for (of, server, id) in &self.config_views.mcp_logins {
                if *of == session {
                    mcp.resume_login(server, id);
                }
            }
        }
    }

    /// Arms the open MCP view's next query for a login URL it lacks.
    fn schedule_login_poll(&mut self) {
        let at = self
            .motion
            .now_instant()
            .and_then(|now| now.checked_add(crate::tick::TICK));
        if let Some(Open::Mcp(mcp)) = &mut self.config_views.open {
            mcp.poll_login_url(at);
        }
    }

    /// When the open MCP view's next query is due.
    pub(super) fn login_poll_at(&self) -> Option<std::time::Instant> {
        match &self.config_views.open {
            Some(Open::Mcp(mcp)) => mcp.poll_at(),
            _ => None,
        }
    }

    /// Sends the open MCP view's query once its login URL poll is due.
    pub(super) fn poll_login_url(&mut self) -> Vec<String> {
        let now = self.motion.now_instant();
        if self
            .login_poll_at()
            .zip(now)
            .is_some_and(|(at, now)| now >= at)
        {
            self.remcp_query()
        } else {
            Vec::new()
        }
    }

    /// The browser login start the loop has not picked up yet, once.
    pub(crate) fn take_login_start(&mut self) -> Option<LoginStart> {
        self.config_views.pending_login.take()
    }

    /// Keeps the started login worker in the waiting view; with no login
    /// view open it is dropped, cancelling it at once.
    pub(crate) fn login_started(&mut self, worker: LoginWorker) {
        match &mut self.config_views.open {
            Some(Open::Login(login)) => login.started(worker),
            _ => drop(worker),
        }
    }

    /// Folds the waiting ticket's login progress into the view: an event
    /// for another ticket changes nothing. Returns the URL to open, only
    /// for `Open` on the waiting ticket.
    pub(crate) fn on_login(&mut self, ticket: LoginTicket, step: LoginStep) -> Option<String> {
        let url = match &mut self.config_views.open {
            Some(Open::Login(login)) => login.step(ticket, step),
            _ => return None,
        };
        self.clear_first_run_on_save();
        url
    }

    /// The open logout view, in any mode: what the swapped view draws in
    /// the shared overlay frame.
    pub(crate) fn logout_view(&self) -> Option<&Logout> {
        match &self.config_views.open {
            Some(Open::Logout(logout)) => Some(logout),
            _ => None,
        }
    }

    /// The open login view, in any mode: what the swapped view draws in
    /// the shared overlay frame.
    pub(crate) fn login_view(&self) -> Option<&Login> {
        match &self.config_views.open {
            Some(Open::Login(login)) => Some(login),
            _ => None,
        }
    }

    /// The open view's frame.
    pub(crate) fn config_view_screen(&self) -> Option<Frame> {
        let usage = self
            .config_views
            .usage
            .as_ref()
            .filter(|(session, _)| self.session() == Some(session))
            .map(|(_, tokens)| *tokens);
        Some(match self.config_views.open.as_ref()? {
            Open::Settings(settings) => settings.frame(
                self.config_view_width(),
                self.config_view_height(),
                usage,
                usize::from(self.screen.width()),
            ),
            Open::Tools(tools) => {
                tools.frame(self.config_view_width(), self.reload_cost().as_deref())
            }
            Open::Skills(skills) => {
                skills.frame(self.config_view_width(), self.config_view_height())
            }
            Open::Mcp(mcp) => mcp.frame(self.config_view_width(), self.config_view_height()),
            Open::Credential(picker) => picker.frame(),
            Open::Doctor(doctor) => {
                doctor.frame(self.config_view_width(), self.config_view_height())
            }
            Open::Rules(rules) => rules.frame(
                self.config_view_width(),
                self.motion().wall_ms(),
                &self.session_names,
            ),
            Open::Login(_) => return None,
            // `/logout` draws its own overlay, as `/login` does.
            Open::Logout(_) => return None,
        })
    }

    /// The last call's prompt size on the session on screen, if its
    /// call was the session's own: what a reload's cache rebuild costs.
    /// A copied or extension call, or another session's, counts nothing.
    pub(in crate::app) fn usage_on_screen(&self) -> Option<u64> {
        self.config_views
            .usage
            .as_ref()
            .filter(|(session, _)| self.session() == Some(session))
            .map(|(_, tokens)| *tokens)
    }

    /// What a reload's cache rebuild costs on the session on screen, as
    /// the tools view's last row says it: its size, and its price when
    /// the on-screen model's catalogue entry names one. `None` before
    /// the session's first call.
    fn reload_cost(&self) -> Option<String> {
        let tokens = self.usage_on_screen()?;
        let model = self.panel_state.session_model();
        let price = self
            .model_picker
            .catalogue
            .models
            .iter()
            .find(|entry| Some(entry.reference.as_str()) == model)
            .and_then(|entry| entry.price.as_ref());
        Some(crate::model_picker::rebuild_cost(tokens, price))
    }

    /// The theme a choice queued, once.
    pub(crate) fn take_theme_choice(&mut self) -> Option<ThemeSetting> {
        self.config_views.theme.take()
    }

    /// The editor Ctrl+G opened returned: the open view reads its rows
    /// again, and an error is a notice.
    pub(crate) fn config_file_closed(&mut self, result: Result<(), String>) {
        let result =
            if let (Some(remote), Some(copy)) = (self.remote(), self.config_views.copy.take()) {
                // With no local workspace only a hub-global file has an
                // address; a project-scoped file fails on the notice path.
                let workspace = self.workspace();
                let result = result
                    .and_then(|()| {
                        std::fs::read_to_string(&copy.temp).map_err(|error| error.to_string())
                    })
                    .and_then(|text| {
                        let stored = match workspace.as_ref() {
                            Some(workspace) => {
                                remote.store_file(workspace, &copy.hub, &text, &copy.version)
                            }
                            None => remote.store_file_global(&copy.hub, &text, &copy.version),
                        };
                        stored.map_err(|error| error.message)
                    });
                drop(copy);
                result
            } else {
                result
            };
        if let Err(message) = result {
            self.notices.push(ErrorCode::IoFailed, message);
        }
        let Some(seam) = self.configure_seam() else {
            return;
        };
        let Some(workspace) = self.view_workspace() else {
            return;
        };
        let ctx = self.config_ctx(seam.as_ref(), &workspace);
        match &mut self.config_views.open {
            Some(Open::Settings(settings)) => settings.reread(&ctx),
            Some(Open::Rules(rules)) => rules.reread(&ctx),
            Some(Open::Skills(skills)) => skills.reread(&ctx),
            // `/logout` and `/doctor` open no file an editor could
            // return from: the snapshot never rereads.
            Some(Open::Logout(_) | Open::Doctor(..)) => {}
            Some(Open::Credential(_) | Open::Tools(_) | Open::Mcp(_) | Open::Login(_)) | None => {}
        }
    }

    /// Folds a `command_accepted` or `command_rejected` on the session on
    /// screen into the open asking view: only the answer to the command
    /// it sent, of its result kind, fills it. A follow-up driver answer
    /// and a server event re-query the MCP rows. Every other line, and
    /// any line with another view open, does nothing. Returns the lines
    /// the fold sends. The asking and credential answers route by tag;
    /// every other line folds as before.
    pub(in crate::app) fn config_views_line(
        &mut self,
        envelope: &Envelope,
        answer: Option<&super::answer::Answer<'_>>,
    ) -> Vec<String> {
        match answer.and_then(|answer| answer.waiting.as_ref()) {
            Some(super::Waiting::ConfigAsk) => {
                if let Some(answer) = answer {
                    self.outbox.settled(answer.id);
                }
                return self.config_asking_line(envelope, Vec::new());
            }
            Some(super::Waiting::Credentials) | Some(super::Waiting::CredentialSwitch) => {
                if let Some(answer) = answer {
                    self.outbox.settled(answer.id);
                }
                return self.credential_line(envelope);
            }
            Some(
                super::Waiting::Find
                | super::Waiting::Commands
                | super::Waiting::Model
                | super::Waiting::Reply
                | super::Waiting::OfferFile
                | super::Waiting::Steer
                | super::Waiting::Shell,
            ) => {}
            Some(
                super::Waiting::Dismiss(_)
                | super::Waiting::Fork
                | super::Waiting::RewindHistory
                | super::Waiting::RewindSend
                | super::Waiting::ChangeWorkspace(_)
                | super::Waiting::ClearStart
                | super::Waiting::ClearClose
                | super::Waiting::History
                | super::Waiting::ImageFetch { .. }
                | super::Waiting::ImageDisplay { .. }
                | super::Waiting::Sessions
                | super::Waiting::Abandoned
                | super::Waiting::Directories(..)
                | super::Waiting::Subscribe { .. }
                | super::Waiting::Stop
                | super::Waiting::Delete
                | super::Waiting::Archive
                | super::Waiting::OfferImport
                | super::Waiting::DeleteDiscovery(..)
                | super::Waiting::DeleteStop { .. }
                | super::Waiting::DeleteFinal(..)
                | super::Waiting::ArchiveDiscovery(..)
                | super::Waiting::ArchiveStop { .. }
                | super::Waiting::ArchiveFinal(..)
                | super::Waiting::Feed
                | super::Waiting::Recent(..)
                | super::Waiting::Close,
            )
            | Some(
                super::Waiting::Figures
                | super::Waiting::Diff
                | super::Waiting::Hooks
                | super::Waiting::Branch
                | super::Waiting::Quota
                | super::Waiting::ArtifactPage
                | super::Waiting::JobStop
                | super::Waiting::JobInput,
            )
            | None => {}
        }
        let credential_send = self.credential_line(envelope);
        self.config_asking_line(envelope, credential_send)
    }

    /// Folds one attached-session envelope into the open asking view, if
    /// one is open: the tools, skills and MCP rows answer their own
    /// command's id, and a server event re-queries the MCP rows.
    /// `credential_send` carries the credential fold's follow-up lines.
    fn config_asking_line(
        &mut self,
        envelope: &Envelope,
        credential_send: Vec<String>,
    ) -> Vec<String> {
        // A login's answer counts with no view open.
        if let contract::events::Section::CommandAcknowledgements(kind) = envelope.kind().section()
        {
            let id = match kind {
                contract::events::CommandAcknowledgement::CommandAccepted => {
                    super::read!(envelope, CommandAccepted).map(|accepted| accepted.command_id)
                }
                contract::events::CommandAcknowledgement::CommandRejected => {
                    super::read!(envelope, CommandRejected).and_then(|rejected| rejected.command_id)
                }
            };
            if let Some(id) = id {
                self.end_mcp_login(&id.0);
            }
        }
        if !matches!(
            self.config_views.open,
            Some(Open::Tools(_) | Open::Skills(_) | Open::Mcp(_))
        ) {
            return credential_send;
        }
        let Some(seam) = self.configure_seam() else {
            return credential_send;
        };
        let Some(workspace) = self.view_workspace() else {
            return credential_send;
        };
        let ctx = self.config_ctx(seam.as_ref(), &workspace);
        let mut send = credential_send;
        match envelope.kind().section() {
            contract::events::Section::ProcessBoundary(_) => {}
            contract::events::Section::SessionAndTurn(_) => {}
            contract::events::Section::Actions(_) => {}
            contract::events::Section::Approval(_) => {}
            contract::events::Section::Interactions(_) => {}
            contract::events::Section::RepositoryCode(_) => {}
            contract::events::Section::UsageAndNotices(_) => {}
            contract::events::Section::Preamble(_) => {}
            contract::events::Section::OpeningMessage(_) => {}
            contract::events::Section::Compaction(_) => {}
            contract::events::Section::McpServers(kind) => match kind {
                // A server's state changed, or its set did: the open view
                // queries again, unless its last answer is still in flight.
                contract::events::McpServerKind::McpServerFailed
                | contract::events::McpServerKind::McpServerReady
                | contract::events::McpServerKind::Reloaded => {
                    let live =
                        matches!(&self.config_views.open, Some(Open::Mcp(mcp)) if mcp.live());
                    if live {
                        send.extend(self.remcp_query());
                    }
                }
            },
            contract::events::Section::Extensions(_) => {}
            contract::events::Section::Jobs(_) => {}
            contract::events::Section::CommandAcknowledgements(kind) => match kind {
                contract::events::CommandAcknowledgement::CommandAccepted => {
                    if let Some(accepted) = super::read!(envelope, CommandAccepted) {
                        match &mut self.config_views.open {
                            Some(Open::Tools(tools)) => {
                                if let Some(CommandResult::Tools {
                                    tools: answered,
                                    built_in_off,
                                }) = accepted.result
                                {
                                    let id = &accepted.command_id.0;
                                    tools.answered(id, &answered, built_in_off, &ctx);
                                }
                            }
                            Some(Open::Skills(skills)) => {
                                if let Some(CommandResult::Skills { skills: answered }) =
                                    accepted.result
                                {
                                    skills.answered(&accepted.command_id.0, &answered, &ctx);
                                }
                            }
                            Some(Open::Mcp(mcp)) => match accepted.result {
                                Some(CommandResult::McpServers { servers }) => {
                                    mcp.answered(&accepted.command_id.0, &servers, &ctx);
                                    self.resume_mcp_logins();
                                    self.schedule_login_poll();
                                }
                                // A follow-up driver answer carries no
                                // result: its id clears the wait, and the
                                // rows query again.
                                _ => {
                                    if mcp.followup(&accepted.command_id.0) {
                                        send.extend(self.remcp_query());
                                    }
                                }
                            },
                            // `/logout` and `/doctor` wait on no command: no
                            // line folds into them.
                            Some(Open::Logout(_) | Open::Doctor(..)) => {}
                            Some(
                                Open::Credential(_)
                                | Open::Settings(_)
                                | Open::Rules(_)
                                | Open::Login(_),
                            )
                            | None => {}
                        }
                    }
                }
                contract::events::CommandAcknowledgement::CommandRejected => {
                    if let Some(rejected) = super::read!(envelope, CommandRejected)
                        && let Some(id) = rejected.command_id
                        && let Some(open) = &mut self.config_views.open
                    {
                        open.rejected(&id.0, &rejected.message);
                    }
                }
            },
            contract::events::Section::Unknown => {}
        }
        send
    }

    /// A hub `command_rejected` for the command the asking view sent
    /// shows its message: only for its id.
    pub(in crate::app) fn config_views_refused(&mut self, id: &str, message: &str) {
        self.end_mcp_login(id);
        if let Some(open) = &mut self.config_views.open {
            open.rejected(id, message);
        }
    }

    /// A `usage_recorded` on the session on screen: a call of its own,
    /// not a copy or an extension's, sets the prompt size a reload's cache
    /// rebuild costs: its input, cache read and cache write tokens. A call
    /// that reports none, as a failed one does, leaves the size as it was.
    pub(in crate::app) fn config_views_usage(&mut self, envelope: &Envelope) {
        let Some(usage) = super::read!(envelope, UsageRecorded) else {
            return;
        };
        if usage.origin_session_id.is_some() || usage.extension.is_some() {
            return;
        }
        let tokens = usage.tokens.cache_write.values().fold(
            usage.tokens.input.saturating_add(usage.tokens.cache_read),
            |sum, n| sum.saturating_add(*n),
        );
        if tokens > 0 {
            self.config_views.usage = Some((envelope.session_id.clone(), tokens));
        }
    }
}

/// A view with nothing to show closes on Esc and does nothing else.
fn esc(key: &Key) -> Act {
    if *key == Key::Esc {
        Act::Close
    } else {
        Act::Stay
    }
}

#[cfg(test)]
#[path = "config_views_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "config_login_tests.rs"]
mod login_tests;

#[cfg(test)]
#[path = "config_logout_tests.rs"]
mod logout_tests;

#[cfg(test)]
#[path = "config_skills_tests.rs"]
mod skills_tests;

#[cfg(test)]
#[path = "config_mcp_tests.rs"]
mod mcp_tests;

#[cfg(test)]
#[path = "doctor_view_tests.rs"]
mod doctor_tests;
