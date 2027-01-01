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
    Adapter, AgentEvent, AgentKind, ApprovalRequest, Approvals, Cancel, Finished, Model,
    RunRequest, SlashCommand, Totals,
};
use multiharness_core::claude::Claude;
use multiharness_core::git::{self, Change};
use multiharness_core::process;
use multiharness_core::rpc::{Antigravity, Codex};
use multiharness_core::store::{Chat, Project, RunRecord, Store, now};
use multiharness_core::swarm::Swarm;
use multiharness_core::transcript::{self, Block};
use multiharness_core::update::{self, Install, Update};
use multiharness_core::workspace;
use tokio::sync::mpsc::UnboundedSender;

pub fn open_store() -> Result<Store> {
    let folder = match std::env::var_os("MULTIHARNESS_DATA") {
        Some(folder) => PathBuf::from(folder),
        None => directories::ProjectDirs::from("", "", "MultiHarness")
            .context("There is no home folder to keep history in")?
            .data_dir()
            .to_owned(),
    };
    Store::open(&folder.join("history.db"))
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
        if let Ok(Some(name)) = app.store.setting("approvals") {
            app.approval_mode = Approvals::from_name(&name).unwrap_or_default();
        }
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
            self.switch_agent(kind);
            let saved = self.store.set_setting("agent", kind.id());
            self.report(saved);
            self.warm(cx);
        }
        cx.notify();
    }

    pub fn choose_swarm(&mut self, mode: SwarmMode, cx: &mut Context<Self>) {
        self.menu = None;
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
                self.project = self.chat().map(|chat| chat.project_id);
                if let Some(kind) = self.chat().map(|chat| chat.agent) {
                    self.switch_agent(kind);
                }
                self.scroll.scroll_to_bottom();
                if let Some((before, after)) = self.checkpoints(id)
                    && let Some(folder) = self.project_of(self.project).map(|p| p.path.clone())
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

    pub fn cycle_approvals(&mut self, cx: &mut Context<Self>) {
        let at = Approvals::ALL
            .iter()
            .position(|mode| *mode == self.approval_mode)
            .unwrap_or_default();
        self.approval_mode = Approvals::ALL[(at + 1) % Approvals::ALL.len()];
        let saved = self
            .store
            .set_setting("approvals", self.approval_mode.name());
        self.report(saved);
        self.warm(cx);
        cx.notify();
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
        let request = RunRequest {
            cwd: project.path,
            prompt: String::new(),
            session_id: self.chat().and_then(|chat| chat.session_id.clone()),
            approvals: self.approval_mode,
            model: self.model.clone(),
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
        if installed(self.agent).is_none() {
            self.error = Some(missing(self.agent));
            cx.notify();
            return;
        }
        self.error = None;
        self.menu = None;
        if self.project_of(self.project).is_none() && !self.make_workspace(&prompt) {
            cx.notify();
            return;
        }
        let Some(project) = self.project_of(self.project).cloned() else {
            return;
        };
        let new = self.current.is_none();
        if !self.live_fits() {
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
                let Some(id) = self.report(added) else { return };
                self.blocks.clear();
                self.current = Some(id);
                self.reload();
                id
            }
        };
        let Some(live) = &mut self.live else {
            return;
        };
        if new {
            live.chat = Some(id);
        }
        let generation = live.generation;
        self.blocks.push(Block::User {
            text: prompt.clone(),
        });
        self.save_open_chat();
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.scroll.scroll_to_bottom();
        self.running = Some(self.turn(id, prompt.clone(), None, false));
        cx.spawn(async move |this, cx| {
            let folder = project.path;
            let checkpoint = cx
                .background_executor()
                .spawn(async move { git::checkpoint(&folder, &format!("chat-{id}")) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.deliver(generation, prompt, checkpoint, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn turn(&self, chat: i64, task: String, checkpoint: Option<String>, sent: bool) -> Running {
        Running {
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
            self.running = Some(self.turn(id, "Background follow-up".into(), checkpoint, true));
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
        self.reload();
        self.scroll.scroll_to_bottom();

        if let (Some(before), Some(project)) =
            (running.checkpoint, self.project_of(Some(chat.project_id)))
        {
            self.record_changes(id, project.path.clone(), before, cx);
        }
        cx.notify();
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
        let Some(folder) = self
            .project_of(Some(chat.project_id))
            .map(|p| p.path.clone())
        else {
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

    pub fn answer(&mut self, allow: bool, cx: &mut Context<Self>) {
        if let Some(running) = &mut self.running
            && !running.approvals.is_empty()
        {
            let request = running.approvals.remove(0);
            let _ = request.reply.send(allow);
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
