//! The window's state and what each action does. Drawing is in `views`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::*;
use switchyard_core::agent::{
    Adapter, AgentEvent, AgentKind, ApprovalRequest, Approvals, Cancel, Finished, RunRequest,
    Totals,
};
use switchyard_core::claude::Claude;
use switchyard_core::git::{self, Change};
use switchyard_core::process;
use switchyard_core::store::{Chat, Project, RunRecord, Store, now};
use switchyard_core::transcript::{self, Block};

pub fn open_store() -> Result<Store> {
    let folder = match std::env::var_os("SWITCHYARD_DATA") {
        Some(folder) => PathBuf::from(folder),
        None => directories::ProjectDirs::from("", "", "Switchyard")
            .context("There is no home folder to keep history in")?
            .data_dir()
            .to_owned(),
    };
    Store::open(&folder.join("history.db"))
}

pub struct Running {
    pub chat: i64,
    pub cancel: Cancel,
    pub approvals: Vec<ApprovalRequest>,
    pub started: Instant,
    started_at: i64,
    task: String,
    model: String,
    checkpoint: Option<String>,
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
    pub approval_mode: Approvals,
    pub sidebar: bool,
    pub changes_open: bool,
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
                .placeholder("Describe a task")
        });
        let enter = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.send(window, cx);
            }
        });
        // Give the CLI a moment to stop before the program ends.
        let quit = cx.on_app_quit(|this, cx| {
            let stopping = this.running.as_ref().map(|running| running.cancel.clone());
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
            approval_mode: Approvals::default(),
            sidebar: true,
            changes_open: false,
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
        app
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

    pub fn new_chat(&mut self, project: Option<i64>, window: &mut Window, cx: &mut Context<Self>) {
        self.current = None;
        self.blocks.clear();
        self.changes_open = false;
        self.project = project.or(self.project);
        self.input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    pub fn open_chat(&mut self, id: i64, cx: &mut Context<Self>) {
        // The running chat's newest blocks are only in memory, so keep them.
        self.save_open_chat();
        match self.store.transcript(id) {
            Ok(blocks) => {
                self.blocks = blocks;
                self.current = Some(id);
                self.project = self.chat().map(|chat| chat.project_id);
                self.scroll.scroll_to_bottom();
                if let Some((before, after)) = self.checkpoints(id)
                    && let Some(folder) = self.project_of(self.project).map(|p| p.path.clone())
                {
                    self.read_changes(id, folder, before, after, cx);
                }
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
        cx.notify();
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.input.read(cx).value().trim().to_owned();
        if prompt.is_empty() || self.running.is_some() {
            return;
        }
        let Some(project) = self.project_of(self.project).cloned() else {
            self.error = Some("Add a project folder first.".into());
            cx.notify();
            return;
        };
        let Some(program) = process::find_program("claude") else {
            self.error = Some("Claude Code isn't installed, or isn't on your PATH.".into());
            cx.notify();
            return;
        };
        self.error = None;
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
                let added = self.store.add_chat(project.id, AgentKind::Claude, &title);
                let Some(id) = self.report(added) else { return };
                self.blocks.clear();
                self.current = Some(id);
                self.reload();
                id
            }
        };
        self.blocks.push(Block::User {
            text: prompt.clone(),
        });
        self.save_open_chat();
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.scroll.scroll_to_bottom();

        let cancel = Cancel::default();
        self.running = Some(Running {
            chat: id,
            cancel: cancel.clone(),
            approvals: Vec::new(),
            started: Instant::now(),
            started_at: now(),
            task: prompt.clone(),
            model: String::new(),
            checkpoint: None,
        });
        let request = RunRequest {
            cwd: project.path.clone(),
            prompt,
            session_id: self.chat().and_then(|chat| chat.session_id.clone()),
            approvals: self.approval_mode,
        };
        cx.spawn(async move |this, cx| Self::drive(this, cx, program, request, id, cancel).await)
            .detach();
        cx.notify();
    }

    async fn drive(
        this: WeakEntity<Self>,
        cx: &mut AsyncApp,
        program: PathBuf,
        request: RunRequest,
        chat: i64,
        cancel: Cancel,
    ) {
        let folder = request.cwd.clone();
        let checkpoint = cx
            .background_executor()
            .spawn(async move { git::checkpoint(&folder, &format!("chat-{chat}")) })
            .await;
        let started = this.update(cx, |this, _| {
            // Without a checkpoint there is no undo, so don't run at all.
            let checkpoint = checkpoint.context("Couldn't take a git checkpoint")?;
            if let Some(running) = &mut this.running {
                running.checkpoint = checkpoint;
            }
            let claude = Claude {
                program,
                helper: std::env::current_exe()?,
                env: Vec::new(),
            };
            let _inside = this.runtime.enter();
            claude.start(request)
        });
        let mut run = match started {
            Ok(Ok(run)) => run,
            Ok(Err(error)) => {
                let _ = this.update(cx, |this, cx| {
                    this.finish(failure(format!("{error:#}")), cx)
                });
                return;
            }
            Err(_) => return,
        };
        let inner = run.cancel.clone();
        let forward = cx.background_executor().spawn(async move {
            cancel.cancelled().await;
            inner.cancel();
        });
        while let Some(event) = run.events.recv().await {
            let done = matches!(event, AgentEvent::Finished(_));
            if this
                .update(cx, |this, cx| this.on_event(event, cx))
                .is_err()
                || done
            {
                break;
            }
        }
        drop(forward);
    }

    fn on_event(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        let Some(running) = &mut self.running else {
            return;
        };
        let id = running.chat;
        match event {
            AgentEvent::Approval(request) => running.approvals.push(request),
            AgentEvent::Started { session_id, model } => {
                running.model = model;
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
        let usage = finished
            .session_totals
            .map(|totals| totals.since(chat.totals));
        let totals: Totals = finished.session_totals.unwrap_or(chat.totals);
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
                    this.changes_open = false;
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
            running.cancel.cancel();
        }
        cx.notify();
    }
}

fn failure(error: String) -> Finished {
    Finished {
        ok: false,
        error,
        session_totals: None,
    }
}

pub fn duration(time: Duration) -> String {
    match time.as_secs() {
        seconds @ 0..60 => format!("{seconds}s"),
        seconds => format!("{}m {}s", seconds / 60, seconds % 60),
    }
}
