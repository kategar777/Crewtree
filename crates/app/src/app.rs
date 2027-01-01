//! The window's state and what each action does. Drawing is in `views`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use gpui_kit::App as App_;
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::*;
use multiharness_core::activity::{self, Task};
use multiharness_core::agent::{
    Adapter, AgentEvent, AgentKind, Answer, ApprovalRequest, Approvals, Cancel, Finished, Model,
    RunRequest, SlashCommand, Totals,
};
use multiharness_core::claude::Claude;
use multiharness_core::gate::SharedGuard;
use multiharness_core::git::{self, Change};
use multiharness_core::guard::{self, Guard, Stale};
use multiharness_core::plan;
use multiharness_core::process;
use multiharness_core::rpc::{Antigravity, Codex};
use multiharness_core::store::{Chat, Project, RunRecord, Store, now};
use multiharness_core::swarm::Swarm;
use multiharness_core::transcript::{self, Block};
use multiharness_core::update::{self, Install, Update};
use multiharness_core::workspace;
use tokio::sync::mpsc::UnboundedSender;

/// Where history and separate copies are kept.
fn data_dir() -> Result<PathBuf> {
    Ok(match std::env::var_os("MULTIHARNESS_DATA") {
        Some(folder) => PathBuf::from(folder),
        None => directories::ProjectDirs::from("", "", "MultiHarness")
            .context("There is no home folder to keep history in")?
            .data_dir()
            .to_owned(),
    })
}

pub fn open_store() -> Result<Store> {
    Store::open(&data_dir()?.join("history.db"))
}

const NO_GIT: &str = "This folder isn't a git repository, so stale checks are off.";

/// The task of a turn the CLI started by itself.
const FOLLOW_UP: &str = "Background follow-up";

/// A question the window is asking before it acts.
#[derive(Clone, Copy, PartialEq)]
pub enum Confirm {
    FullAccess { run_plan: bool },
    ForceApply,
    Discard,
}

/// A CLI process kept for the next message, so it starts answering sooner.
struct Live {
    generation: u64,
    agent: AgentKind,
    /// `None` until the first message from the new-chat screen.
    chat: Option<i64>,
    project: i64,
    mode: Approvals,
    model: Option<String>,
    /// The folder the CLI runs in.
    cwd: PathBuf,
    /// Whether Full access was confirmed when it started.
    confirmed: bool,
    guard: SharedGuard,
    prompts: UnboundedSender<String>,
    cancel: Cancel,
    checkpoint: Option<String>,
}

pub struct Running {
    pub chat: i64,
    pub approvals: Vec<ApprovalRequest>,
    pub started: Instant,
    started_at: i64,
    task: String,
    model: String,
    mode: Approvals,
    guard: SharedGuard,
    checkpoint: Option<String>,
    /// Whether the CLI has been given the message.
    sent: bool,
    cancelled: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Panel {
    Changes,
    Activity,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Menu {
    Folders,
    Models,
    Commands,
    Agents,
    Swarm,
}

/// Which CLIs Swarm Mode starts workers with.
#[derive(Clone, Copy, PartialEq)]
pub enum SwarmMode {
    Off,
    /// The lead agent picks a CLI for each subtask.
    Auto,
    /// Every CLI that is installed, taken in turn.
    All,
    Only(AgentKind),
}

impl SwarmMode {
    pub fn name(self) -> String {
        match self {
            Self::Off => "Swarm off".to_owned(),
            Self::Auto => "Swarm: auto".to_owned(),
            Self::All => "Swarm: all CLIs".to_owned(),
            Self::Only(kind) => format!("Swarm: {}", kind.name()),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::All => "all",
            Self::Only(kind) => kind.id(),
        }
    }

    fn from_id(id: &str) -> Self {
        match id {
            "auto" => Self::Auto,
            "all" => Self::All,
            id => AgentKind::from_id(id).map_or(Self::Off, Self::Only),
        }
    }
}

/// Where a CLI is installed, if it is.
pub fn installed(kind: AgentKind) -> Option<PathBuf> {
    process::find_program(match kind {
        AgentKind::Antigravity => "agy",
        kind => kind.id(),
    })
}

fn missing(kind: AgentKind) -> String {
    format!(
        "{} isn't installed, or isn't on your PATH. Install it, sign in, and pick it again.",
        kind.name()
    )
}

/// How to start one CLI.
fn adapter(kind: AgentKind) -> Result<Arc<dyn Adapter>> {
    let program = installed(kind).with_context(|| missing(kind))?;
    Ok(match kind {
        AgentKind::Claude => Arc::new(Claude {
            program,
            helper: std::env::current_exe()?,
            env: Vec::new(),
        }),
        AgentKind::Codex => Arc::new(Codex { program }),
        AgentKind::Antigravity => Arc::new(Antigravity { program }),
    })
}

pub struct App {
    store: Store,
    runtime: tokio::runtime::Handle,
    pub projects: Vec<Project>,
    pub chats: Vec<Chat>,
    /// The open chat. `None` is the new-chat screen.
    pub current: Option<i64>,
    /// The project a new chat goes into.
    pub project: Option<i64>,
    pub blocks: Vec<Block>,
    pub running: Option<Running>,
    live: Option<Live>,
    generation: u64,
    pub approval_mode: Approvals,
    pub confirm: Option<Confirm>,
    /// What to do instead, sent with a refusal.
    pub feedback: Entity<TextareaState>,
    /// Whether swarms work in a separate copy of the folder.
    pub isolate_swarm: bool,
    /// Chats in Full access, which is never saved. `None` is the new-chat screen.
    full: HashSet<Option<i64>>,
    /// Chats whose last run was a plan that finished.
    planned: HashSet<i64>,
    /// Per chat: the write that was stopped, and the task it belonged to.
    stale: HashMap<i64, (Stale, String)>,
    /// `None` for the CLI's own default.
    pub model: Option<String>,
    /// The CLI the chat on screen uses.
    pub agent: AgentKind,
    pub swarm: SwarmMode,
    /// A newer release, once the check finds one.
    pub update: Option<Update>,
    /// What installing it is doing.
    pub update_note: Option<String>,
    /// Whether the update window is open.
    pub update_popup: bool,
    /// The program to start again once it has been replaced.
    pub restart: Option<std::path::PathBuf>,
    pub commands: Vec<SlashCommand>,
    pub models: Vec<Model>,
    /// Per chat: the commands and subagents it has run since the app opened.
    pub tasks: HashMap<i64, Vec<Task>>,
    /// Steps and tasks showing their details.
    pub expanded: HashSet<String>,
    pub menu: Option<Menu>,
    pub sidebar: bool,
    /// Column widths that suit the window's current size.
    pub sidebar_width: f32,
    pub panel_width: f32,
    pub panel: Option<Panel>,
    /// Per chat: the files the last run changed.
    pub changes: HashMap<i64, Vec<Change>>,
    pub error: Option<String>,
    pub input: Entity<TextareaState>,
    pub scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl App {
    pub fn new(
        store: Store,
        runtime: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 10)
                .submit_on_enter(true)
                .placeholder("Describe a task, or type / for commands")
        });
        let feedback = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 4)
                .placeholder("Optional: tell the agent what to do instead")
        });
        let enter = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
            // The command list follows what is typed.
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        // Give the CLI a moment to stop before the program ends.
        let quit = cx.on_app_quit(|this, cx| {
            let stopping = this
                .running
                .as_ref()
                .and(this.live.as_ref())
                .map(|live| live.cancel.clone());
            if let Some(cancel) = &stopping {
                cancel.cancel();
            }
            let timer = cx.background_executor().timer(Duration::from_millis(600));
            async move {
                if stopping.is_some() {
                    timer.await;
                }
            }
        });
        let mut app = Self {
            store,
            runtime,
            projects: Vec::new(),
            chats: Vec::new(),
            current: None,
            project: None,
            blocks: Vec::new(),
            running: None,
            live: None,
            generation: 0,
            approval_mode: Approvals::default(),
            confirm: None,
            feedback,
            isolate_swarm: false,
            full: HashSet::new(),
            planned: HashSet::new(),
            stale: HashMap::new(),
            model: None,
            agent: AgentKind::Claude,
            swarm: SwarmMode::Off,
            update: None,
            update_note: None,
            update_popup: false,
            restart: None,
            commands: Vec::new(),
            models: Vec::new(),
            tasks: HashMap::new(),
            expanded: HashSet::new(),
            menu: None,
            sidebar: true,
            sidebar_width: 272.,
            panel_width: 440.,
            panel: None,
            changes: HashMap::new(),
            error: None,
            input,
            scroll: ScrollHandle::new(),
            _subscriptions: vec![enter, quit],
        };
        app.reload();
        app.project = app.projects.first().map(|project| project.id);
        app.isolate_swarm = matches!(app.store.setting("isolate-swarm"), Ok(Some(v)) if v == "1");
        if let Ok(Some(id)) = app.store.setting("agent") {
            app.agent = AgentKind::from_id(&id).unwrap_or_default();
        }
        if let Ok(Some(id)) = app.store.setting("swarm") {
            app.swarm = SwarmMode::from_id(&id);
        }
        app.load_model();
        app.check_for_update(cx);
        app.warm(cx);
        // Keeps the elapsed times in the activity list moving.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.running.is_some() || this.background_work() {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        app
    }

    /// The folder of the project on screen.
    fn folder(&self) -> Option<PathBuf> {
        self.project_of(self.project).map(|p| p.path.clone())
    }

    pub fn open_folder(&mut self, cx: &mut Context<Self>) {
        if let Some(folder) = self.folder() {
            cx.open_with_system(&folder);
        }
    }

    pub fn open_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.folder() else { return };
        let mut shell = terminal(&folder);
        let opened = shell.spawn().context("Couldn't open a terminal");
        self.report(opened);
        cx.notify();
    }

    pub fn copy_reply(&mut self, cx: &mut Context<Self>) {
        let reply = self.blocks.iter().rev().find_map(|block| match block {
            Block::Text { text, .. } => Some(text.clone()),
            _ => None,
        });
        if let Some(reply) = reply {
            cx.write_to_clipboard(ClipboardItem::new_string(reply));
        }
    }

    fn reload(&mut self) {
        let result = self.store.projects().and_then(|projects| {
            self.projects = projects;
            self.chats = self.store.chats()?;
            Ok(())
        });
        self.report(result);
    }

    fn report<T>(&mut self, result: Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                None
            }
        }
    }

    pub fn chat(&self) -> Option<&Chat> {
        self.chats.iter().find(|chat| Some(chat.id) == self.current)
    }

    pub fn project_of(&self, id: Option<i64>) -> Option<&Project> {
        self.projects.iter().find(|project| Some(project.id) == id)
    }

    /// The run going on in the open chat.
    pub fn running_here(&self) -> Option<&Running> {
        self.running
            .as_ref()
            .filter(|running| Some(running.chat) == self.current)
    }

    fn check_for_update(&mut self, cx: &mut Context<Self>) {
        let check = self.runtime.spawn(update::check(env!("CARGO_PKG_VERSION")));
        cx.spawn(async move |this, cx| {
            // Being offline or rate limited is not worth an error on screen.
            if let Ok(Ok(found)) = check.await {
                let _ = this.update(cx, |this, cx| {
                    this.update_popup = found.is_some();
                    this.update = found;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn install_update(&mut self, cx: &mut Context<Self>) {
        let Some(found) = self.update.clone() else {
            return;
        };
        if self.update_note.is_some() {
            return;
        }
        let how = Install::current();
        if how == Install::Manual {
            cx.open_url(&found.page);
            return;
        }
        self.update_note = Some("Downloading\u{2026}".to_owned());
        let target = match &how {
            Install::Swap(path) => Some(path.clone()),
            _ => None,
        };
        let install = self
            .runtime
            .spawn(async move { update::install(&found, &how).await });
        cx.spawn(async move |this, cx| {
            let done = install.await;
            let _ = this.update(cx, |this, cx| {
                match done.map_err(anyhow::Error::from).and_then(|done| done) {
                    Ok((note, open)) => {
                        this.update_note = Some(note);
                        this.update = None;
                        this.restart = target;
                        if let Some(file) = open {
                            cx.open_with_system(&file);
                        }
                    }
                    Err(error) => {
                        this.update_note = None;
                        this.error = Some(format!("Couldn't update: {error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Starts the new version and closes this one.
    pub fn restart_app(&mut self, cx: &mut Context<Self>) {
        let Some(program) = self.restart.as_ref() else {
            return;
        };
        match std::process::Command::new(program).spawn() {
            Ok(_) => cx.quit(),
            Err(error) => {
                self.error = Some(format!("Couldn't restart: {error}"));
                self.update_popup = false;
                cx.notify();
            }
        }
    }

    fn model_setting(&self) -> String {
        match self.agent {
            AgentKind::Claude => "model".to_owned(),
            kind => format!("model-{}", kind.id()),
        }
    }

    /// Models belong to one CLI, so each keeps its own choice.
    fn load_model(&mut self) {
        self.model = self
            .store
            .setting(&self.model_setting())
            .ok()
            .flatten()
            .filter(|model| !model.is_empty());
    }

    fn switch_agent(&mut self, kind: AgentKind) {
        if self.agent != kind {
            self.agent = kind;
            self.commands.clear();
            self.models.clear();
            self.load_model();
        }
    }

    /// Picking another CLI starts a new chat, as a chat stays with its own.
    pub fn choose_agent(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        self.menu = None;
        if installed(kind).is_none() {
            self.error = Some(missing(kind));
        } else if self.agent != kind {
            self.error = None;
            self.current = None;
            self.blocks.clear();
            self.reset_mode();
            self.switch_agent(kind);
            let saved = self.store.set_setting("agent", kind.id());
            self.report(saved);
            self.warm(cx);
        }
        cx.notify();
    }

    pub fn choose_swarm(&mut self, mode: SwarmMode, cx: &mut Context<Self>) {
        self.menu = None;
        if self.busy("Stop the run before changing the swarm.", cx) {
            return;
        }
        if let SwarmMode::Only(kind) = mode
            && installed(kind).is_none()
        {
            self.error = Some(missing(kind));
        } else {
            self.swarm = mode;
            let saved = self.store.set_setting("swarm", mode.id());
            self.report(saved);
            self.drop_live();
            self.warm(cx);
        }
        cx.notify();
    }

    /// The chosen CLI, or a swarm led by it.
    fn starter(&self) -> Result<Arc<dyn Adapter>> {
        let lead = adapter(self.agent)?;
        let kinds = match self.swarm {
            SwarmMode::Off => return Ok(lead),
            SwarmMode::All | SwarmMode::Auto => AgentKind::ALL.to_vec(),
            SwarmMode::Only(kind) => vec![kind],
        };
        let mut workers = kinds
            .into_iter()
            .filter(|kind| installed(*kind).is_some())
            .map(adapter)
            .collect::<Result<Vec<_>>>()?;
        if workers.is_empty() {
            workers.push(lead.clone());
        }
        Ok(Arc::new(Swarm {
            orchestrator: lead,
            workers,
            auto: self.swarm == SwarmMode::Auto,
        }))
    }

    pub fn new_chat(&mut self, project: Option<i64>, window: &mut Window, cx: &mut Context<Self>) {
        self.current = None;
        self.blocks.clear();
        self.reset_mode();
        self.panel = None;
        self.menu = None;
        // A made folder belongs to its own chat, so a new chat gets a new one.
        let previous = self
            .project_of(self.project)
            .filter(|p| !is_workspace(&p.path))
            .map(|p| p.id);
        self.project = project.or(previous);
        self.input.update(cx, |input, cx| input.focus(window, cx));
        self.warm(cx);
        cx.notify();
    }

    /// Picks the folder for a new chat. `None` makes one when the chat starts.
    pub fn choose_project(&mut self, project: Option<i64>, cx: &mut Context<Self>) {
        if self.current.is_some() {
            self.reset_mode();
        }
        self.current = None;
        self.blocks.clear();
        self.project = project;
        self.menu = None;
        self.warm(cx);
        cx.notify();
    }

    pub fn open_chat(&mut self, id: i64, cx: &mut Context<Self>) {
        // The running chat's newest blocks are only in memory, so keep them.
        self.save_open_chat();
        self.menu = None;
        match self.store.transcript(id) {
            Ok(blocks) => {
                self.blocks = blocks;
                self.current = Some(id);
                self.confirm = None;
                self.approval_mode = self.saved_mode(id);
                self.project = self.chat().map(|chat| chat.project_id);
                if let Some(kind) = self.chat().map(|chat| chat.agent) {
                    self.switch_agent(kind);
                }
                self.forget_missing_tree();
                self.scroll.scroll_to_bottom();
                if let Some((before, after)) = self.checkpoints(id)
                    && let Some(folder) = self.cwd()
                {
                    self.read_changes(id, folder, before, after, cx);
                }
                self.warm(cx);
            }
            Err(error) => self.error = Some(format!("{error:#}")),
        }
        cx.notify();
    }

    /// The checkpoints either side of the chat's last run.
    fn checkpoints(&mut self, chat: i64) -> Option<(String, String)> {
        let saved = self.store.setting(&format!("checkpoint:{chat}"));
        let saved = self.report(saved)??;
        let (before, after) = saved.split_once(' ')?;
        Some((before.to_owned(), after.to_owned()))
    }

    fn save_open_chat(&mut self) {
        let Some(chat) = self.chat() else { return };
        let result = self.store.save_chat(
            chat.id,
            chat.session_id.as_deref(),
            chat.totals,
            &self.blocks,
        );
        self.report(result);
    }

    pub fn add_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = chosen.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match answer {
                    Ok(Ok(Some(paths))) => {
                        for path in paths {
                            let added = this.store.add_project(&path);
                            if let Some(project) = this.report(added) {
                                this.reload();
                                this.new_chat(Some(project.id), window, cx);
                            }
                        }
                    }
                    Ok(Err(error)) => {
                        this.error = Some(format!("Couldn't open the folder picker: {error:#}"));
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A new chat asks first, and Full access has to be confirmed again.
    fn reset_mode(&mut self) {
        self.full.remove(&None);
        self.confirm = None;
        self.approval_mode = Approvals::AskFirst;
    }

    fn saved_mode(&self, chat: i64) -> Approvals {
        if self.full.contains(&Some(chat)) {
            return Approvals::FullAccess;
        }
        match Approvals::from_name(&self.setting(&format!("mode:{chat}"))) {
            Some(Approvals::Plan) => Approvals::Plan,
            _ => Approvals::AskFirst,
        }
    }

    /// Sets the open chat's mode. Only a confirmed choice may pass Full access.
    fn set_mode(&mut self, mode: Approvals) {
        // A process still doing background work must not keep Full access.
        if self.approval_mode == Approvals::FullAccess && mode != Approvals::FullAccess {
            self.drop_live();
        }
        self.approval_mode = mode;
        let mut saved = mode;
        if mode == Approvals::FullAccess {
            self.full.insert(self.current);
            saved = Approvals::AskFirst;
        } else {
            self.full.remove(&self.current);
        }
        if let Some(chat) = self.current {
            self.save_setting(&format!("mode:{chat}"), saved.name());
        }
    }

    /// Whether a run is going, which also says so on screen.
    fn busy(&mut self, error: &str, cx: &mut Context<Self>) -> bool {
        if self.running.is_some() {
            self.error = Some(error.to_owned());
            cx.notify();
        }
        self.running.is_some()
    }

    pub fn choose_mode(&mut self, mode: Approvals, cx: &mut Context<Self>) {
        if self.busy("Stop the run before changing the mode.", cx) {
            return;
        }
        if mode == Approvals::FullAccess && self.approval_mode != mode {
            self.confirm = Some(Confirm::FullAccess { run_plan: false });
        } else {
            self.set_mode(mode);
            self.warm(cx);
        }
        cx.notify();
    }

    pub fn confirm_yes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.confirm.take() {
            Some(Confirm::FullAccess { run_plan }) => {
                if !self.busy("Stop the run before changing the mode.", cx) {
                    self.set_mode(Approvals::FullAccess);
                    if run_plan {
                        self.approve_plan(Approvals::FullAccess, window, cx);
                    } else {
                        self.warm(cx);
                    }
                }
            }
            Some(Confirm::ForceApply) => self.force(cx),
            Some(Confirm::Discard) => self.discard(cx),
            None => {}
        }
        cx.notify();
    }

    pub fn confirm_no(&mut self, cx: &mut Context<Self>) {
        self.confirm = None;
        cx.notify();
    }

    pub fn plan_ready(&self) -> bool {
        self.current.is_some_and(|id| self.planned.contains(&id))
    }

    pub fn approve_plan(&mut self, mode: Approvals, _: &mut Window, cx: &mut Context<Self>) {
        if self.busy("Stop the run before changing the mode.", cx) {
            return;
        }
        if mode == Approvals::FullAccess && self.approval_mode != mode {
            self.confirm = Some(Confirm::FullAccess { run_plan: true });
        } else {
            self.set_mode(mode);
            self.carry_out(cx);
        }
        cx.notify();
    }

    /// Starts on the saved plan, taking in any edits the user made to it.
    fn carry_out(&mut self, cx: &mut Context<Self>) {
        let Some((id, folder)) = self.current.zip(self.cwd()) else {
            return;
        };
        if self.plan_file().is_none() {
            self.error = Some(format!(
                "plans/multiharness-plan-{id}.md is missing or is a link, so the plan was not run"
            ));
            return;
        }
        let key = format!("plan-base:{id}");
        let base = self.setting(&key);
        if !base.is_empty() {
            let adopted = plan::adopt(&folder, &base, id);
            let Some(base) = self.report(adopted) else {
                return;
            };
            self.save_setting(&key, &base);
        }
        self.submit(
            format!("The plan is approved. Read plans/multiharness-plan-{id}.md and carry it out."),
            cx,
        );
    }

    /// The open chat's saved plan, if there is one.
    pub fn plan_file(&self) -> Option<PathBuf> {
        plan::existing(&self.cwd()?, self.current?)
    }

    pub fn open_plan(&mut self, cx: &mut Context<Self>) {
        if let Some(file) = self.plan_file() {
            cx.open_with_system(&file);
        }
    }

    /// The saved plan's text, or the last reply if there is no file.
    fn plan_text(&self) -> String {
        self.plan_file()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .unwrap_or_else(|| self.last_reply())
    }

    /// Saves a finished plan's reply and notes where it went.
    fn save_plan(
        &mut self,
        chat: &Chat,
        task: &str,
        checkpoint: Option<&str>,
        blocks: &mut Vec<Block>,
    ) {
        let start = blocks
            .iter()
            .rposition(|block| matches!(block, Block::User { .. }))
            .map_or(0, |at| at + 1);
        let text = |blocks: &[Block]| {
            let found: Vec<_> = blocks
                .iter()
                .filter_map(|block| match block {
                    Block::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            found.join("\n\n")
        };
        // What follows the last tool step is the plan; before it is narration.
        let turn = &blocks[start..];
        let last = turn
            .iter()
            .rposition(|block| matches!(block, Block::Step { .. }))
            .map_or(0, |at| at + 1);
        let mut reply = text(&turn[last..]);
        if reply.trim().is_empty() {
            reply = text(turn);
        }
        let asked = self.setting(&format!("task:{}", chat.id));
        let task = if asked.is_empty() { task } else { &asked };
        let Some(folder) = self.chat_folder(chat) else {
            return;
        };
        if reply.trim().is_empty() {
            return;
        }
        let saved = plan::save(&folder, chat.id, task, &reply);
        if self.report(saved).is_none() {
            return;
        }
        if let Some(base) = checkpoint {
            let adopted = plan::adopt(&folder, base, chat.id);
            let Some(base) = self.report(adopted) else {
                return;
            };
            self.save_setting(&format!("plan-base:{}", chat.id), &base);
        } else {
            self.save_setting(&format!("plan-base:{}", chat.id), "");
        }
        self.planned.insert(chat.id);
        blocks.push(Block::Note {
            text: format!("Plan saved to plans/multiharness-plan-{}.md", chat.id),
            error: false,
        });
    }

    pub fn stale_here(&self) -> Option<&Stale> {
        self.current
            .and_then(|id| self.stale.get(&id))
            .map(|(stale, _)| stale)
    }

    pub fn dismiss_stale(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.current {
            self.stale.remove(&id);
        }
        cx.notify();
    }

    /// Ends the run at once, so a recovery can start the next one.
    fn stop_now(&mut self, cx: &mut Context<Self>) {
        self.drop_live();
        if self.running.is_some() {
            self.finish(failure("Stopped to recover".into()), cx);
        }
    }

    /// The open chat's stopped write: its ID, what changed and the task.
    /// Recovering stops the run, so another chat's run is left alone.
    fn recovery(&mut self, cx: &mut Context<Self>) -> Option<(i64, Stale, String)> {
        let id = self.current?;
        if self.running.as_ref().is_some_and(|run| run.chat != id) {
            self.error = Some("Stop the run in the other chat first.".into());
            cx.notify();
            return None;
        }
        let (stale, task) = self.stale.get(&id)?;
        let (stale, task) = (stale.clone(), task.clone());
        let asked = self.setting(&format!("task:{id}"));
        Some((id, stale, if asked.is_empty() { task } else { asked }))
    }

    pub fn reanalyze(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some((id, stale, task)) = self.recovery(cx) else {
            return;
        };
        self.stop_now(cx);
        self.save_setting(&format!("plan-base:{id}"), "");
        self.set_mode(Approvals::Plan);
        let files = changed(&stale);
        self.submit(
            format!(
                "The files changed after your plan was made ({files}). Read them again and \
                 give an updated step-by-step plan for the same task: {task}"
            ),
            cx,
        );
    }

    pub fn force_apply(&mut self, cx: &mut Context<Self>) {
        self.confirm = Some(Confirm::ForceApply);
        cx.notify();
    }

    fn force(&mut self, cx: &mut Context<Self>) {
        let Some((id, stale, task)) = self.recovery(cx) else {
            return;
        };
        self.stop_now(cx);
        self.save_setting(&format!("plan-base:{id}"), "");
        if self.approval_mode == Approvals::Plan {
            self.set_mode(Approvals::AskFirst);
        }
        let files = changed(&stale);
        self.submit(
            format!(
                "The user chose to apply anyway, although these changed: {files}. \
                 Read them again, then carry out: {task}"
            ),
            cx,
        );
    }

    pub fn run_in_worktree(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some((id, stale, task)) = self.recovery(cx) else {
            return;
        };
        if self.worktree_here().is_some() {
            self.error = Some("Apply or discard this chat's separate copy first.".into());
            cx.notify();
            return;
        }
        self.stop_now(cx);
        let plan = self.plan_text();
        if !self.enter_worktree(id, &stale.base) {
            cx.notify();
            return;
        }
        if self.approval_mode == Approvals::Plan {
            self.set_mode(Approvals::AskFirst);
        }
        self.submit_as(
            "Carry out the plan in a separate copy.".into(),
            format!("{task}\n\nThe plan agreed earlier:\n{plan}"),
            cx,
        );
    }

    fn last_reply(&self) -> String {
        self.blocks
            .iter()
            .rev()
            .find_map(|block| match block {
                Block::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// The chat's separate copy and the commit it started from.
    fn tree(&self, chat: i64) -> Option<(PathBuf, String)> {
        let saved = self.setting(&format!("tree:{chat}"));
        let (folder, base) = saved.split_once('\n')?;
        Some((folder.into(), base.to_owned()))
    }

    /// The folder the open chat works in.
    fn cwd(&self) -> Option<PathBuf> {
        let tree = self.current.and_then(|id| self.tree(id));
        tree.map(|(folder, _)| folder).or_else(|| self.folder())
    }

    pub fn worktree_here(&self) -> Option<PathBuf> {
        self.tree(self.current?).map(|(folder, _)| folder)
    }

    /// A CLI session and its checkpoints belong to one folder, so moving the
    /// open chat drops them.
    fn move_chat(&mut self, chat: i64, tree: &str) {
        self.drop_live();
        self.save_setting(&format!("tree:{chat}"), tree);
        self.save_setting(&format!("plan-base:{chat}"), "");
        self.save_setting(&format!("checkpoint:{chat}"), "");
        self.changes.remove(&chat);
        if let Some(found) = self.chats.iter_mut().find(|c| c.id == chat) {
            found.session_id = None;
        }
        self.save_open_chat();
    }

    /// Gives the open chat a separate copy of the files at `base`.
    fn enter_worktree(&mut self, chat: i64, base: &str) -> bool {
        let Some(project) = self.folder() else {
            return false;
        };
        let made = data_dir().and_then(|data| {
            let to = data
                .join("worktrees")
                .join(format!("chat-{chat}-{}", now()));
            guard::add_worktree(&project, base, &to)
        });
        let Some(to) = self.report(made) else {
            return false;
        };
        self.move_chat(chat, &format!("{}\n{base}", to.display()));
        true
    }

    /// Like `busy`, for work still going after its run.
    fn in_background(&mut self, error: &str, cx: &mut Context<Self>) -> bool {
        let working = self.background_work();
        if working {
            self.error = Some(error.to_owned());
            cx.notify();
        }
        working
    }

    /// Brings the open chat home if its separate copy was deleted.
    fn forget_missing_tree(&mut self) {
        let gone = self.worktree_here().is_some_and(|tree| !tree.is_dir());
        // A run going elsewhere keeps its process.
        if let Some(chat) = self.current
            && gone
            && self.running.is_none()
        {
            self.move_chat(chat, "");
            self.blocks.push(Block::Note {
                text: "The separate copy is gone, so this chat is back in the project folder"
                    .into(),
                error: false,
            });
            self.save_open_chat();
        }
    }

    pub fn apply_worktree(&mut self, cx: &mut Context<Self>) {
        self.forget_missing_tree();
        if self.busy("Wait for the run to finish before applying.", cx)
            || self.in_background("Wait for the background work before applying.", cx)
        {
            return;
        }
        let Some(((tree, base), project)) =
            self.current.and_then(|id| self.tree(id)).zip(self.folder())
        else {
            return;
        };
        match guard::apply_worktree(&tree, &base, &project) {
            Ok(left) if !left.is_empty() => {
                // Removing the copy would lose these.
                self.error = Some(format!(
                    "Applied the other changes. These can't be carried over and are still \
                     in {}: {}. Move what you need, then discard the copy.",
                    tree.display(),
                    left.join(", ")
                ));
            }
            Ok(_) => {
                if let Some(left) = self.leave_worktree(&project, &tree) {
                    self.error = Some(format!("Applied the changes, but {left}"));
                }
                self.blocks.push(Block::Note {
                    text: "Applied the separate copy's changes".into(),
                    error: false,
                });
                self.save_open_chat();
                self.warm(cx);
            }
            Err(error) => {
                self.error = Some(format!(
                    "Couldn't apply the changes; they are still in {}: {error:#}",
                    tree.display()
                ));
            }
        }
        cx.notify();
    }

    /// Brings the open chat home, even if its copy can't be removed: git may
    /// have forgotten it already. Returns what is then left to do.
    fn leave_worktree(&mut self, project: &Path, tree: &Path) -> Option<String> {
        let chat = self.current?;
        self.drop_live();
        // Found first, as a failed removal can leave nothing to find it by.
        let copy = git::repository(tree).unwrap_or_else(|| tree.to_owned());
        let removed = guard::remove_worktree(project, tree);
        self.move_chat(chat, "");
        let error = removed.err()?;
        Some(format!(
            "couldn't remove the separate copy: {error:#}. Delete {} by hand.",
            copy.display()
        ))
    }

    pub fn discard_worktree(&mut self, cx: &mut Context<Self>) {
        self.confirm = Some(Confirm::Discard);
        cx.notify();
    }

    fn discard(&mut self, cx: &mut Context<Self>) {
        self.forget_missing_tree();
        if self.busy("Wait for the run to finish before discarding.", cx)
            || self.in_background("Wait for the background work before discarding.", cx)
        {
            return;
        }
        if let Some((tree, project)) = self.worktree_here().zip(self.folder()) {
            if let Some(left) = self.leave_worktree(&project, &tree) {
                self.error = Some(format!("This chat is back in the project, but {left}"));
            }
            self.warm(cx);
        }
    }

    pub fn toggle_isolation(&mut self, cx: &mut Context<Self>) {
        self.isolate_swarm = !self.isolate_swarm;
        self.save_setting("isolate-swarm", if self.isolate_swarm { "1" } else { "" });
        cx.notify();
    }

    /// A saved setting, or an empty string.
    fn setting(&self, key: &str) -> String {
        self.store.setting(key).ok().flatten().unwrap_or_default()
    }

    fn save_setting(&mut self, key: &str, value: &str) {
        let saved = self.store.set_setting(key, value);
        self.report(saved);
    }

    pub fn choose_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        let saved = self
            .store
            .set_setting(&self.model_setting(), model.as_deref().unwrap_or_default());
        self.report(saved);
        self.model = model;
        self.menu = None;
        self.warm(cx);
        cx.notify();
    }

    pub fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = (self.menu != Some(menu)).then_some(menu);
        cx.notify();
    }

    pub fn toggle_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        self.panel = (self.panel != Some(panel)).then_some(panel);
        cx.notify();
    }

    pub fn toggle_expanded(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(id) {
            self.expanded.insert(id.to_owned());
        }
        cx.notify();
    }

    /// The commands the list above the message box offers.
    pub fn suggestions(&self, cx: &App_) -> Vec<SlashCommand> {
        let value = self.input.read(cx).value();
        let typed = value
            .strip_prefix('/')
            .filter(|rest| !rest.contains(char::is_whitespace));
        let Some(wanted) = typed.or((self.menu == Some(Menu::Commands)).then_some("")) else {
            return Vec::new();
        };
        let wanted = wanted.to_lowercase();
        let mut found: Vec<_> = self
            .commands
            .iter()
            .filter(|command| command.name.to_lowercase().contains(&wanted))
            .cloned()
            .collect();
        found.sort_by_key(|command| !command.name.to_lowercase().starts_with(&wanted));
        found
    }

    pub fn pick_command(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = format!("/{name} ");
        self.menu = None;
        self.input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Whether the kept process still has background work going.
    fn background_work(&self) -> bool {
        self.live
            .as_ref()
            .and_then(|live| live.chat)
            .and_then(|chat| self.tasks.get(&chat))
            .is_some_and(|tasks| tasks.iter().any(|t| t.background && t.ok.is_none()))
    }

    fn live_fits(&self) -> bool {
        self.live.as_ref().is_some_and(|live| {
            !live.prompts.is_closed()
                && live.chat == self.current
                && Some(live.project) == self.project
                && live.mode == self.approval_mode
                && live.confirmed == (self.approval_mode == Approvals::FullAccess)
                && Some(&live.cwd) == self.cwd().as_ref()
                && live.model == self.model
                && live.agent == self.agent
        })
    }

    /// Starts the CLI for what is on screen before anything is sent.
    fn warm(&mut self, cx: &mut Context<Self>) {
        if self.running.is_none() && !self.live_fits() && !self.background_work() {
            self.start_live(cx);
        }
    }

    fn drop_live(&mut self) {
        if let Some(live) = self.live.take()
            && let Some(tasks) = live.chat.and_then(|chat| self.tasks.get_mut(&chat))
        {
            activity::stop(tasks);
        }
    }

    fn start_live(&mut self, cx: &mut Context<Self>) {
        self.drop_live();
        let Some(project) = self.project_of(self.project).cloned() else {
            return;
        };
        if installed(self.agent).is_none() {
            return;
        }
        let Some(cwd) = self.cwd() else { return };
        let confirmed = self.approval_mode == Approvals::FullAccess;
        let guard = SharedGuard::default();
        let request = RunRequest {
            cwd: cwd.clone(),
            prompt: String::new(),
            session_id: self.chat().and_then(|chat| chat.session_id.clone()),
            approvals: self.approval_mode,
            model: self.model.clone(),
            full_access_confirmed: confirmed,
            guard: guard.clone(),
        };
        let started = self.starter().and_then(|adapter| {
            let _inside = self.runtime.enter();
            adapter.start(request)
        });
        let Some(mut run) = self.report(started) else {
            return;
        };
        self.generation += 1;
        let generation = self.generation;
        self.live = Some(Live {
            generation,
            agent: self.agent,
            chat: self.current,
            project: project.id,
            mode: self.approval_mode,
            model: self.model.clone(),
            cwd,
            confirmed,
            guard,
            prompts: run.prompts,
            cancel: run.cancel,
            checkpoint: None,
        });
        cx.spawn(async move |this, cx| {
            while let Some(event) = run.events.recv().await {
                if this
                    .update(cx, |this, cx| this.on_event(generation, event, cx))
                    .is_err()
                {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| this.on_closed(generation, cx));
        })
        .detach();
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.input.read(cx).value().trim().to_owned();
        if prompt.is_empty() || self.running.is_some() {
            return;
        }
        if self.submit(prompt.clone(), cx) {
            // Buttons send their own messages, so keep what the user asked for.
            if let Some(id) = self.current {
                self.save_setting(&format!("task:{id}"), &prompt);
            }
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    /// Sends a message in the open chat. `false` if it couldn't be.
    fn submit(&mut self, prompt: String, cx: &mut Context<Self>) -> bool {
        self.submit_as(prompt.clone(), prompt, cx)
    }

    /// Like `submit`, but the transcript shows `shown` instead of the prompt.
    fn submit_as(&mut self, shown: String, mut prompt: String, cx: &mut Context<Self>) -> bool {
        if self.running.is_some() {
            return false;
        }
        if installed(self.agent).is_none() {
            self.error = Some(missing(self.agent));
            cx.notify();
            return false;
        }
        self.error = None;
        self.menu = None;
        self.confirm = None;
        if self.project_of(self.project).is_none() && !self.make_workspace(&prompt) {
            cx.notify();
            return false;
        }
        let Some(project) = self.project_of(self.project).cloned() else {
            return false;
        };
        self.forget_missing_tree();
        let new = self.current.is_none();
        let isolate = self.isolate_swarm
            && self.swarm != SwarmMode::Off
            && self.approval_mode != Approvals::Plan
            && self.worktree_here().is_none()
            && git::repository(&project.path).is_some();
        if !isolate && !self.live_fits() {
            self.start_live(cx);
        }
        let id = match self.current {
            Some(id) => id,
            None => {
                let title: String = prompt
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(60)
                    .collect();
                let added = self.store.add_chat(project.id, self.agent, &title);
                let Some(id) = self.report(added) else {
                    return false;
                };
                self.blocks.clear();
                self.current = Some(id);
                self.reload();
                // The new-chat screen's mode goes with the chat.
                self.full.remove(&None);
                self.set_mode(self.approval_mode);
                id
            }
        };
        let planned = self.planned.remove(&id);
        self.stale.remove(&id);
        if isolate {
            let had_plan = planned || !self.setting(&format!("plan-base:{id}")).is_empty();
            let plan = self.plan_text();
            let point = git::checkpoint(&project.path, &format!("chat-{id}"));
            let Some(Some(base)) = self.report(point) else {
                return false;
            };
            if !self.enter_worktree(id, &base) {
                return false;
            }
            if had_plan {
                prompt = format!("{prompt}\n\nThe plan agreed earlier:\n{plan}");
            }
            self.start_live(cx);
        }
        let Some(folder) = self.cwd() else {
            return false;
        };
        let name = match self.approval_mode {
            // Kept apart, so later checkpoints don't replace it.
            Approvals::Plan => format!("chat-{id}-plan"),
            _ => format!("chat-{id}"),
        };
        let Some(live) = &mut self.live else {
            return false;
        };
        if new {
            live.chat = Some(id);
        }
        let generation = live.generation;
        self.blocks.push(Block::User {
            text: shown.clone(),
        });
        self.save_open_chat();
        self.scroll.scroll_to_bottom();
        self.running = Some(self.turn(id, shown, None, false));
        cx.spawn(async move |this, cx| {
            let checkpoint = cx
                .background_executor()
                .spawn(async move { git::checkpoint(&folder, &name) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.deliver(generation, prompt, checkpoint, cx)
            });
        })
        .detach();
        cx.notify();
        true
    }

    fn turn(&self, chat: i64, task: String, checkpoint: Option<String>, sent: bool) -> Running {
        let live = self.live.as_ref();
        Running {
            mode: live.map_or(self.approval_mode, |live| live.mode),
            guard: live.map(|live| live.guard.clone()).unwrap_or_default(),
            chat,
            approvals: Vec::new(),
            started: Instant::now(),
            started_at: now(),
            task,
            model: String::new(),
            checkpoint,
            sent,
            cancelled: false,
        }
    }

    /// Hands the message over once the checkpoint is taken.
    fn deliver(
        &mut self,
        generation: u64,
        prompt: String,
        checkpoint: Result<Option<String>>,
        cx: &mut Context<Self>,
    ) {
        let (Some(running), Some(live)) = (&mut self.running, &mut self.live) else {
            return;
        };
        if live.generation != generation || running.sent {
            return;
        }
        match checkpoint.context("Couldn't take a git checkpoint") {
            Ok(commit) => {
                let chat = running.chat;
                let planned = match live.mode {
                    Approvals::Plan => None,
                    _ => self
                        .store
                        .setting(&format!("plan-base:{chat}"))
                        .ok()
                        .flatten()
                        .filter(|base| !base.is_empty()),
                };
                let guard = match planned.as_ref().or(commit.as_ref()) {
                    Some(base) => Guard::new(&live.cwd, base),
                    None => Ok(None),
                };
                let guard = match guard.context("Couldn't set up the stale check") {
                    Ok(guard) => guard,
                    Err(error) => return self.finish(failure(format!("{error:#}")), cx),
                };
                let unchecked = guard.is_none() && live.mode != Approvals::Plan;
                if let Ok(mut shared) = live.guard.lock() {
                    *shared = guard;
                }
                let noted = self
                    .blocks
                    .iter()
                    .any(|b| matches!(b, Block::Note { text, .. } if text == NO_GIT));
                if unchecked && !noted && self.current == Some(chat) {
                    self.blocks.push(Block::Note {
                        text: NO_GIT.into(),
                        error: false,
                    });
                }
                running.checkpoint.clone_from(&commit);
                running.sent = true;
                live.checkpoint = commit;
                if live.prompts.send(prompt).is_err() {
                    self.drop_live();
                    self.finish(
                        failure(format!("{} stopped. Try again.", self.agent.name())),
                        cx,
                    );
                }
            }
            // Without a checkpoint there is no undo, so don't run at all.
            Err(error) => self.finish(failure(format!("{error:#}")), cx),
        }
    }

    /// Makes and opens a folder for a chat started without one.
    fn make_workspace(&mut self, prompt: &str) -> bool {
        let base = workspaces().context("There is no home folder to make a workspace in");
        let added = base
            .and_then(|base| workspace::create(&base, prompt))
            .and_then(|folder| self.store.add_project(&folder));
        let Some(project) = self.report(added) else {
            return false;
        };
        self.reload();
        self.project = Some(project.id);
        true
    }

    fn on_event(&mut self, generation: u64, event: AgentEvent, cx: &mut Context<Self>) {
        let Some(live) = self.live.as_ref().filter(|l| l.generation == generation) else {
            return;
        };
        let (chat, checkpoint) = (live.chat, live.checkpoint.clone());
        if let AgentEvent::Catalog { commands, models } = event {
            self.commands = commands;
            self.models = models;
            cx.notify();
            return;
        }
        let Some(id) = chat else {
            // Nothing has been sent, so a failure here has no chat to show it in.
            if let AgentEvent::Finished(finished) = event {
                self.error = Some(finished.error);
                cx.notify();
            }
            return;
        };
        activity::apply(self.tasks.entry(id).or_default(), &event);
        // Claude starts a turn by itself when a background task ends.
        if self.running.is_none()
            && matches!(
                event,
                AgentEvent::TextDelta(_)
                    | AgentEvent::TextDone(_)
                    | AgentEvent::StepStarted { .. }
                    | AgentEvent::Approval(_)
            )
        {
            self.running = Some(self.turn(id, FOLLOW_UP.into(), checkpoint, true));
        }
        match event {
            AgentEvent::Approval(request) => {
                if let Some(running) = &mut self.running {
                    running.approvals.push(request);
                }
            }
            AgentEvent::Started { session_id, model } => {
                if let Some(running) = &mut self.running {
                    running.model = model;
                }
                if let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id) {
                    chat.session_id = Some(session_id);
                }
            }
            AgentEvent::Finished(finished) => return self.finish(finished, cx),
            event => {
                if let AgentEvent::Stale(stale) = &event {
                    let task = self.running.as_ref().map(|r| r.task.clone());
                    self.stale
                        .insert(id, (stale.clone(), task.unwrap_or_default()));
                }
                // Another chat may be open; then the running one is kept on disk.
                if self.current == Some(id) {
                    transcript::apply(&mut self.blocks, &event);
                } else if let Ok(mut blocks) = self.store.transcript(id)
                    && let Some(chat) = self.chats.iter().find(|chat| chat.id == id)
                {
                    transcript::apply(&mut blocks, &event);
                    let saved =
                        self.store
                            .save_chat(id, chat.session_id.as_deref(), chat.totals, &blocks);
                    self.report(saved);
                }
            }
        }
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    /// The process behind `generation` has gone.
    fn on_closed(&mut self, generation: u64, cx: &mut Context<Self>) {
        if self
            .live
            .as_ref()
            .is_none_or(|l| l.generation != generation)
        {
            return;
        }
        self.drop_live();
        if let Some(running) = &self.running {
            let why = if running.cancelled {
                "Cancelled"
            } else {
                "The agent stopped without a result"
            };
            self.finish(failure(why.into()), cx);
        }
        cx.notify();
    }

    fn finish(&mut self, finished: Finished, cx: &mut Context<Self>) {
        let Some(running) = self.running.take() else {
            return;
        };
        let id = running.chat;
        let Some(chat) = self.chats.iter().find(|chat| chat.id == id).cloned() else {
            return;
        };
        let mut blocks = if self.current == Some(id) {
            std::mem::take(&mut self.blocks)
        } else {
            self.store.transcript(id).unwrap_or_default()
        };
        let elapsed = running.started.elapsed();
        transcript::apply(&mut blocks, &AgentEvent::Finished(finished.clone()));
        blocks.push(Block::Note {
            text: format!("Worked for {}", duration(elapsed)),
            error: false,
        });
        // A follow-up must not write over the user's edits to the plan.
        if running.mode == Approvals::Plan && finished.ok && running.task != FOLLOW_UP {
            self.save_plan(
                &chat,
                &running.task,
                running.checkpoint.as_deref(),
                &mut blocks,
            );
        }
        let usage = finished.usage;
        let totals: Totals = usage.map_or(chat.totals, |used| chat.totals.plus(used));
        let saved = self
            .store
            .save_chat(id, chat.session_id.as_deref(), totals, &blocks)
            .and_then(|()| {
                self.store.add_run(&RunRecord {
                    chat_id: id,
                    agent: chat.agent,
                    model: running.model,
                    task: running.task,
                    started_at: running.started_at,
                    duration_ms: elapsed.as_millis() as u64,
                    ok: finished.ok,
                    usage,
                })
            });
        self.report(saved);
        if self.current == Some(id) {
            self.blocks = blocks;
        }
        let plan_base = format!("plan-base:{id}");
        // A run that never got the message leaves the base as it was.
        if running.sent
            && running.mode != Approvals::Plan
            && !self.stale.contains_key(&id)
            && !self.setting(&plan_base).is_empty()
        {
            // A run cut short keeps checking, with its own edits taken in.
            let base = match running.guard.lock() {
                Ok(guard) if !finished.ok => guard.as_ref().map(|g| g.base().to_owned()),
                _ => None,
            };
            self.save_setting(&plan_base, &base.unwrap_or_default());
        }
        self.reload();
        self.scroll.scroll_to_bottom();

        if let (Some(before), Some(folder)) = (running.checkpoint, self.chat_folder(&chat)) {
            self.record_changes(id, folder, before, cx);
        }
        cx.notify();
    }

    /// A chat's separate copy, or its project's folder.
    fn chat_folder(&self, chat: &Chat) -> Option<PathBuf> {
        let tree = self.tree(chat.id).map(|(folder, _)| folder);
        tree.or_else(|| {
            self.project_of(Some(chat.project_id))
                .map(|p| p.path.clone())
        })
    }

    /// Checkpoints the finished run, then lists what it changed.
    fn record_changes(
        &mut self,
        chat: i64,
        folder: PathBuf,
        before: String,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let root = folder.clone();
            let after = cx
                .background_executor()
                .spawn(async move { git::checkpoint(&root, &format!("chat-{chat}-after")) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // The chat may have moved to or from a separate copy since.
                let home = this.chats.iter().find(|c| c.id == chat);
                if home.and_then(|c| this.chat_folder(c)).as_ref() != Some(&folder) {
                    return;
                }
                if let Some(Some(after)) = this.report(after) {
                    let saved = this
                        .store
                        .set_setting(&format!("checkpoint:{chat}"), &format!("{before} {after}"));
                    this.report(saved);
                    this.read_changes(chat, folder, before, after, cx);
                }
            });
        })
        .detach();
    }

    fn read_changes(
        &mut self,
        chat: i64,
        folder: PathBuf,
        before: String,
        after: String,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let changes = cx
                .background_executor()
                .spawn(async move { git::changes(&folder, &before, &after) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(changes) = this.report(changes) {
                    if changes.is_empty() {
                        this.changes.remove(&chat);
                    } else {
                        this.changes.insert(chat, changes);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        if self.running.is_some() {
            self.error = Some("Wait for the run to finish before undoing.".into());
            cx.notify();
            return;
        }
        let Some((before, after)) = self.checkpoints(chat.id) else {
            return;
        };
        let Some(folder) = self.chat_folder(&chat) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let undone = cx
                .background_executor()
                .spawn(async move { git::undo(&folder, &before, &after) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(kept) = this.report(undone) {
                    this.changes.remove(&chat.id);
                    this.panel = None;
                    let saved = this
                        .store
                        .set_setting(&format!("checkpoint:{}", chat.id), "");
                    this.report(saved);
                    let text = if kept.is_empty() {
                        "Undid the last run's changes".to_owned()
                    } else {
                        format!(
                            "Undid the last run's changes, except files edited since: {}",
                            kept.join(", ")
                        )
                    };
                    // Another chat may have been opened while this ran.
                    if this.current == Some(chat.id) {
                        this.blocks.push(Block::Note { text, error: false });
                        this.save_open_chat();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Answers the request with this ID, and no other.
    pub fn answer(&mut self, id: &str, allow: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(running) = &mut self.running
            && let Some(at) = running.approvals.iter().position(|a| a.id == id)
        {
            let request = running.approvals.remove(at);
            let answer = if allow {
                Answer::Allow
            } else {
                Answer::Deny(self.feedback.read(cx).value().trim().to_owned())
            };
            let _ = request.reply.send(answer);
            self.feedback
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(running) = &mut self.running {
            running.approvals.clear();
            running.cancelled = true;
            if running.sent {
                if let Some(live) = &self.live {
                    live.cancel.cancel();
                }
            } else {
                self.drop_live();
                self.finish(failure("Cancelled".into()), cx);
            }
        }
        cx.notify();
    }
}

/// The changed files by name, or the new commits when no file differs.
fn changed(stale: &Stale) -> String {
    let files: Vec<_> = stale.files.iter().map(|f| f.path.as_str()).collect();
    if files.is_empty() {
        stale.commits.join(", ")
    } else {
        files.join(", ")
    }
}

/// The command that opens a terminal window in `folder`.
#[cfg(windows)]
fn terminal(folder: &Path) -> std::process::Command {
    let mut shell = std::process::Command::new("powershell");
    shell.current_dir(folder);
    std::os::windows::process::CommandExt::creation_flags(&mut shell, 0x10); // its own console
    shell
}

#[cfg(target_os = "macos")]
fn terminal(folder: &Path) -> std::process::Command {
    let mut open = std::process::Command::new("open");
    open.args(["-a", "Terminal"]).arg(folder);
    open
}

#[cfg(not(any(windows, target_os = "macos")))]
fn terminal(folder: &Path) -> std::process::Command {
    let mut shell = std::process::Command::new("x-terminal-emulator");
    shell.current_dir(folder);
    shell
}

/// Where folders are made for chats started without one.
fn workspaces() -> Option<PathBuf> {
    directories::UserDirs::new().map(|dirs| dirs.home_dir().join("MultiHarness"))
}

/// Whether the app made this folder.
pub fn is_workspace(folder: &Path) -> bool {
    workspaces().is_some_and(|base| folder.starts_with(base))
}

fn failure(error: String) -> Finished {
    Finished {
        ok: false,
        error,
        usage: None,
    }
}

pub fn duration(time: Duration) -> String {
    match time.as_secs() {
        seconds @ 0..60 => format!("{seconds}s"),
        seconds => format!("{}m {}s", seconds / 60, seconds % 60),
    }
}
