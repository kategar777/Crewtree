//! Codex and Antigravity. Both are driven with JSON-RPC, one message a line:
//! Codex through `codex app-server`, Antigravity through `agy acp` (the Agent
//! Client Protocol). Their permission requests come to the window.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::agent::{
    Adapter, AgentEvent, AgentKind, Approvals, Cancel, Finished, Model, Run, RunRequest, StepKind,
    Totals,
};
use crate::gate::{self, Call, Effect, Gate, Verdict};
use crate::process;

/// How long a process with nothing to do is kept for the next message.
const IDLE: Duration = Duration::from_secs(10 * 60);

pub struct Codex {
    pub program: PathBuf,
}

pub struct Antigravity {
    pub program: PathBuf,
}

impl Adapter for Codex {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }

    fn start(&self, request: RunRequest) -> Result<Run> {
        Ok(run(AgentKind::Codex, self.program.clone(), request))
    }
}

impl Adapter for Antigravity {
    fn kind(&self) -> AgentKind {
        AgentKind::Antigravity
    }

    fn start(&self, request: RunRequest) -> Result<Run> {
        Ok(run(AgentKind::Antigravity, self.program.clone(), request))
    }
}

fn run(kind: AgentKind, program: PathBuf, request: RunRequest) -> Run {
    let (events, receiver) = mpsc::unbounded_channel();
    let (prompts, next) = mpsc::unbounded_channel();
    let cancel = Cancel::default();
    let stop = cancel.clone();
    tokio::spawn(async move {
        if let Err(error) = drive(kind, program, request, &events, next, stop).await {
            let _ = events.send(finished(false, &format!("{error:#}"), None));
        }
    });
    Run {
        events: receiver,
        cancel,
        prompts,
    }
}

fn finished(ok: bool, error: &str, usage: Option<Totals>) -> AgentEvent {
    AgentEvent::Finished(Finished {
        ok,
        error: error.to_owned(),
        usage,
    })
}

struct Peer {
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next: u64,
}

impl Peer {
    async fn write(&mut self, message: Value) -> Result<()> {
        self.stdin
            .write_all(format!("{message}\n").as_bytes())
            .await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next += 1;
        let id = self.next;
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        Ok(id)
    }

    async fn read(&mut self) -> Result<Value> {
        loop {
            let line = self
                .lines
                .next_line()
                .await?
                .context("The CLI closed unexpectedly. Check that it is signed in.")?;
            if let Ok(value) = serde_json::from_str(&line) {
                return Ok(value);
            }
        }
    }

    /// Asks and waits, ignoring anything else. For setting up.
    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.request(method, params).await?;
        loop {
            let reply = self.read().await?;
            // Nothing can be asked yet; silence would leave the CLI waiting.
            if let Some(refusal) = refusal(&reply) {
                self.write(refusal).await?;
                continue;
            }
            if reply["id"] == id && reply.get("method").is_none() {
                if let Some(error) = reply.get("error") {
                    anyhow::bail!("{}", text(&error["message"]));
                }
                return Ok(reply["result"].clone());
            }
        }
    }
}

/// The answer to a request from the CLI that can't be served.
fn refusal(message: &Value) -> Option<Value> {
    message.get("method")?;
    let id = message.get("id")?;
    let error = json!({"code": -32601, "message": "Not supported"});
    Some(json!({"jsonrpc": "2.0", "id": id, "error": error}))
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn models(list: &Value, value: &str, name: &str) -> Vec<Model> {
    list.as_array()
        .into_iter()
        .flatten()
        .map(|m| Model {
            value: text(&m[value]),
            name: text(&m[name]),
        })
        .collect()
}

/// The most of one call's parameters or diff that is kept.
const DETAIL: usize = 20_000;

/// Marks a refusal that carries what the user wants done instead.
const FEEDBACK: &str = " They said: ";

/// Opens or resumes the conversation. Returns its ID and the model in use.
async fn open(
    kind: AgentKind,
    peer: &mut Peer,
    request: &RunRequest,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> Result<(String, String)> {
    let cwd = request.cwd.to_string_lossy();
    let catalog = |list| {
        let _ = events.send(AgentEvent::Catalog {
            commands: Vec::new(),
            models: list,
        });
    };
    if kind == AgentKind::Codex {
        let info = json!({"name": "multiharness", "version": env!("CARGO_PKG_VERSION")});
        peer.call("initialize", json!({"clientInfo": info})).await?;
        peer.write(json!({"method": "initialized"})).await?;
        let listed = peer.call("model/list", json!({})).await?;
        catalog(models(&listed["data"], "model", "displayName"));
        let config = peer.call("config/read", json!({"cwd": cwd})).await?;
        let mut params = thread_params(request.mode(), &config["config"]["mcp_servers"]);
        params["cwd"] = json!(cwd);
        if let Some(model) = &request.model {
            params["model"] = json!(model);
        }
        let method = match &request.session_id {
            Some(id) => {
                params["threadId"] = json!(id);
                "thread/resume"
            }
            None => "thread/start",
        };
        let thread = peer.call(method, params).await?;
        let locked = matches!(request.mode(), Approvals::Plan | Approvals::AlwaysDeny);
        if locked && thread["sandbox"]["type"] != "readOnly" {
            anyhow::bail!("Codex didn't start read-only, so nothing was sent to it.");
        }
        return Ok((text(&thread["thread"]["id"]), text(&thread["model"])));
    }
    peer.call(
        "initialize",
        json!({"protocolVersion": 1, "clientCapabilities": {}}),
    )
    .await?;
    let mut params = json!({"cwd": cwd, "mcpServers": []});
    let (session, opened) = match &request.session_id {
        Some(id) => {
            params["sessionId"] = json!(id);
            (id.clone(), peer.call("session/resume", params).await?)
        }
        None => {
            let opened = peer.call("session/new", params).await?;
            (text(&opened["sessionId"]), opened)
        }
    };
    catalog(models(
        &opened["models"]["availableModels"],
        "modelId",
        "name",
    ));
    let mut model = text(&opened["models"]["currentModelId"]);
    if let Some(chosen) = &request.model {
        let params = json!({"sessionId": session, "modelId": chosen});
        peer.call("session/set_model", params).await?;
        model.clone_from(chosen);
    }
    if let Some(mode) = acp_mode(request.mode(), &opened["modes"])? {
        let params = json!({"sessionId": session, "modeId": mode});
        peer.call("session/set_mode", params).await?;
    }
    Ok((session, model))
}

/// A permissions profile of our own. Because it denies reading one path (which
/// doesn't exist), Codex keeps every command in the sandbox, even one that an
/// `allow` rule of the user's would otherwise run outside it.
const LOCKED: &str = "multiharness-readonly";

/// What a Codex thread is opened with. `servers` are the user's MCP servers.
fn thread_params(mode: Approvals, servers: &Value) -> Value {
    let servers = servers.as_object().into_iter().flatten();
    // Plugins and apps bring tools that can't be listed here, so they are off.
    let mut config = json!({"features.plugins": false, "features.apps": false});
    match mode {
        Approvals::Plan | Approvals::AlwaysDeny => {
            let missing = std::env::temp_dir().join("multiharness-no-such-path");
            let mut files = json!({":root": "read"});
            files[missing.to_string_lossy().as_ref()] = json!("deny");
            config["default_permissions"] = json!(LOCKED);
            config[format!("permissions.{LOCKED}.filesystem")] = files;
            config["features.hooks"] = json!(false);
            config["notify"] = json!([]);
            config["web_search"] = json!("disabled");
            for (name, _) in servers {
                config["mcp_servers"][name] = json!({"enabled": false});
            }
            // No "sandbox": it would replace the profile.
            json!({"approvalPolicy": "never", "config": config})
        }
        Approvals::AskFirst => {
            for (name, server) in servers {
                let mut asking = json!({"default_tools_approval_mode": "prompt"});
                for (tool, _) in server["tools"].as_object().into_iter().flatten() {
                    asking["tools"][tool] = json!({"approval_mode": "prompt"});
                }
                config["mcp_servers"][name] = asking;
            }
            // "untrusted" makes anything but safe reading ask the user.
            json!({
                "approvalPolicy": "untrusted",
                "approvalsReviewer": "user",
                "sandbox": "read-only",
                "config": config,
            })
        }
        Approvals::FullAccess => {
            json!({"approvalPolicy": "untrusted", "sandbox": "read-only"})
        }
    }
}

/// The Antigravity mode to switch to, if the session isn't in the right one.
fn acp_mode(mode: Approvals, modes: &Value) -> Result<Option<String>> {
    if matches!(mode, Approvals::Plan | Approvals::AlwaysDeny) {
        return Ok(Some("plan".to_owned()));
    }
    let Some(offered) = modes["availableModes"].as_array() else {
        return Ok(None);
    };
    let ids: Vec<String> = offered.iter().map(|m| text(&m["id"])).collect();
    let loose = ["plan", "auto", "yolo", "bypass", "accept", "full"];
    let asking = ["default", "ask", "normal"]
        .into_iter()
        .find_map(|name| ids.iter().find(|id| id.eq_ignore_ascii_case(name)))
        .or_else(|| {
            ids.iter().find(|id| {
                let id = id.to_lowercase();
                !loose.iter().any(|word| id.contains(word))
            })
        })
        .context("Antigravity offers no mode that asks before it acts.")?;
    Ok((modes["currentModeId"] != asking.as_str()).then(|| asking.clone()))
}

/// What is gathered while one message is answered.
#[derive(Default)]
struct Turn {
    /// The request whose reply ends an Antigravity turn.
    id: Option<u64>,
    reply: String,
    usage: Option<Totals>,
}

impl Turn {
    fn flush(&mut self, events: &mpsc::UnboundedSender<AgentEvent>) {
        if !self.reply.is_empty() {
            let reply = std::mem::take(&mut self.reply);
            let _ = events.send(AgentEvent::TextDone(reply));
        }
    }
}

async fn drive(
    kind: AgentKind,
    program: PathBuf,
    request: RunRequest,
    events: &mpsc::UnboundedSender<AgentEvent>,
    mut prompts: mpsc::UnboundedReceiver<String>,
    cancel: Cancel,
) -> Result<()> {
    let mut command = Command::new(&program);
    command
        .arg(if kind == AgentKind::Codex {
            "app-server"
        } else {
            "acp"
        })
        .current_dir(&request.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child =
        process::spawn(command).with_context(|| format!("Couldn't start {}", program.display()))?;
    let mut peer = Peer {
        stdin: child.stdin().take().context("No input pipe")?,
        lines: BufReader::new(child.stdout().take().context("No output pipe")?).lines(),
        next: 0,
    };
    let (session, model) = tokio::select! {
        () = cancel.cancelled() => return Ok(()),
        opened = open(kind, &mut peer, &request, events) => opened?,
    };
    let gate = Gate::new(&request);
    // Permission questions being decided. Dropped, and so stopped, with the run.
    let mut asks = JoinSet::<Reply>::new();
    // What is known of the tool calls under way, by ID.
    let mut items = HashMap::<String, Item>::new();
    let mut calls = HashMap::<String, Value>::new();
    // What the user said when refusing a call in this turn.
    let mut refused: Vec<String> = Vec::new();
    let mut turn: Option<Turn> = None;
    let mut first = Some(request.prompt.clone()).filter(|p| !p.is_empty());
    loop {
        if let Some(prompt) = first.take() {
            let _ = events.send(AgentEvent::Started {
                session_id: session.clone(),
                model: model.clone(),
            });
            let prompt = instructed(request.mode(), prompt);
            refused.clear();
            turn = Some(Turn {
                id: Some(send_turn(kind, &mut peer, &session, &prompt).await?),
                ..Turn::default()
            });
        }
        tokio::select! {
            () = cancel.cancelled() => {
                if turn.is_some() {
                    let _ = events.send(finished(false, "Cancelled", None));
                }
                return Ok(());
            }
            () = events.closed() => return Ok(()),
            next = prompts.recv() => {
                let Some(prompt) = next else { return Ok(()) };
                first = Some(prompt);
            }
            () = tokio::time::sleep(IDLE), if turn.is_none() => return Ok(()),
            Some(decided) = asks.join_next() => {
                let (reply, feedback) = decided?;
                peer.write(reply).await?;
                refused.extend(feedback.filter(|_| turn.is_some()));
            }
            message = peer.read() => {
                let message = message?;
                let method = message["method"].as_str().unwrap_or_default();
                let mut ended = None;
                if method.is_empty() {
                    let Some(current) = turn.as_mut().filter(|t| message["id"] == t.id.unwrap_or(0)) else {
                        continue;
                    };
                    if let Some(error) = message.get("error") {
                        ended = Some((false, text(&error["message"])));
                    } else if kind == AgentKind::Antigravity {
                        current.flush(events);
                        if let Some(usage) = acp_usage(&message["result"]) {
                            current.usage = Some(current.usage.map_or(usage, |u| u.plus(usage)));
                        }
                        let reason = text(&message["result"]["stopReason"]);
                        let ok = reason != "refusal" && reason != "cancelled";
                        ended = Some((ok, if ok { String::new() } else { reason }));
                    }
                } else if let Some(id) = message.get("id") {
                    let params = &message["params"];
                    let call = if method == ELICIT {
                        mcp_permission(id, params, &items)
                    } else {
                        permission(method, params, &request.cwd, &items, &calls)
                    };
                    match call {
                        Some(call) => {
                            let answerer = Answerer::new(id, method, params);
                            ask(&mut asks, gate.clone(), call, events.clone(), answerer);
                        }
                        None => peer.write(refusal(&message).unwrap_or_default()).await?,
                    }
                } else if kind == AgentKind::Codex {
                    let item = &message["params"]["item"];
                    let id = text(&item["id"]);
                    if method == "item/started" {
                        if let Some(known) = codex_item(item, &request.cwd) {
                            items.insert(id, known);
                        }
                    } else if method == "item/completed" {
                        items.remove(&id);
                        gate.done(&id).await;
                    }
                    let elsewhere = method == "turn/completed"
                        && message["params"]["threadId"] != session.as_str();
                    if let Some(current) = turn.as_mut().filter(|_| !elsewhere) {
                        ended = codex_event(method, &message["params"], current, events);
                    }
                } else if method == "session/update" {
                    let update = &message["params"]["update"];
                    if let Some(id) = track(&mut calls, update) {
                        gate.done(&id).await;
                    }
                    if let Some(current) = turn.as_mut() {
                        acp_event(update, current, events);
                    }
                }
                let Some((ok, error)) = ended else { continue };
                let usage = turn.take().and_then(|t| t.usage);
                gate.finish_turn().await;
                if ok && !refused.is_empty() {
                    // A refusal carries no text here, so it is said as a message.
                    let prompt = format!("The user refused a call. {}", refused.join(" "));
                    refused.clear();
                    turn = Some(Turn {
                        id: Some(send_turn(kind, &mut peer, &session, &prompt).await?),
                        usage,
                        ..Turn::default()
                    });
                } else {
                    let _ = events.send(finished(ok, &error, usage));
                }
            }
        }
    }
}

/// The prompt with what the mode allows said before it.
fn instructed(mode: Approvals, prompt: String) -> String {
    match gate::instructions(mode) {
        "" => prompt,
        rules => format!("{rules}\n\n{prompt}"),
    }
}

/// Sends one message. Returns the request's ID.
async fn send_turn(kind: AgentKind, peer: &mut Peer, session: &str, prompt: &str) -> Result<u64> {
    let input = json!([{"type": "text", "text": prompt}]);
    if kind == AgentKind::Codex {
        let params = json!({"threadId": session, "input": input});
        peer.request("turn/start", params).await
    } else {
        let params = json!({"sessionId": session, "prompt": input});
        peer.request("session/prompt", params).await
    }
}

/// What a Codex tool item does, kept for when it asks to run.
struct Item {
    effect: Effect,
    subject: String,
    detail: String,
    /// A command's working folder; empty for anything else.
    folder: String,
}

fn capped(text: &str) -> String {
    text.chars().take(DETAIL).collect()
}

/// The first of these that isn't blank.
fn named(choices: &[&str]) -> String {
    let found = choices.iter().find(|choice| !choice.trim().is_empty());
    found.copied().unwrap_or_default().to_owned()
}

fn codex_item(item: &Value, cwd: &Path) -> Option<Item> {
    match item["type"].as_str()? {
        "commandExecution" => {
            let command = text(&item["command"]);
            Some(Item {
                effect: Effect::Command,
                detail: capped(&command),
                subject: command,
                folder: text(&item["cwd"]),
            })
        }
        "fileChange" => {
            let (mut paths, mut names, mut detail) = (Vec::new(), Vec::new(), Vec::new());
            for change in item["changes"].as_array().into_iter().flatten() {
                let path = text(&change["path"]);
                let mut name = path.clone();
                paths.push(cwd.join(&path));
                // A rename writes to where the file goes, too.
                if let Some(to) = change["kind"]["move_path"].as_str() {
                    paths.push(cwd.join(to));
                    name = format!("{path} -> {to}");
                }
                detail.push(format!("{name}\n{}", text(&change["diff"])));
                names.push(name);
            }
            Some(Item {
                effect: if paths.is_empty() {
                    Effect::Command
                } else {
                    Effect::Files(paths)
                },
                subject: names.join(", "),
                folder: String::new(),
                detail: capped(&detail.join("\n")),
            })
        }
        "mcpToolCall" => {
            let subject = mcp_name(&text(&item["server"]), &text(&item["tool"]));
            Some(Item {
                effect: Effect::Outside,
                detail: capped(&item["arguments"].to_string()),
                subject,
                folder: String::new(),
            })
        }
        _ => None,
    }
}

fn mcp_name(server: &str, tool: &str) -> String {
    format!("{server}: {tool}")
}

/// Codex asks about an MCP tool with an elicitation, which names no item.
fn mcp_permission(id: &Value, params: &Value, items: &HashMap<String, Item>) -> Option<Call> {
    let meta = &params["_meta"];
    if meta["codex_approval_kind"] != "mcp_tool_call" {
        return None;
    }
    let tool = named(&[&text(&meta["tool_name"]), &text(&params["message"])]);
    let subject = mcp_name(&text(&params["serverName"]), &tool);
    let item = items.iter().find(|(_, item)| item.subject == subject);
    let detail = if meta["tool_params"].is_null() {
        subject.clone()
    } else {
        meta["tool_params"].to_string()
    };
    Some(Call {
        id: item.map_or_else(|| format!("mcp-{id}"), |(id, _)| id.clone()),
        verb: "Use".to_owned(),
        detail: capped(&detail),
        subject,
        effect: Effect::Outside,
    })
}

/// Keeps what an Antigravity tool call has said about itself. Returns its ID
/// once it has finished.
fn track(calls: &mut HashMap<String, Value>, update: &Value) -> Option<String> {
    let kind = update["sessionUpdate"].as_str()?;
    if kind != "tool_call" && kind != "tool_call_update" {
        return None;
    }
    let id = text(&update["toolCallId"]);
    if matches!(update["status"].as_str(), Some("completed" | "failed")) {
        calls.remove(&id);
        return Some(id);
    }
    merge(calls.entry(id).or_insert_with(|| json!({})), update);
    None
}

fn merge(into: &mut Value, from: &Value) {
    for (key, value) in from.as_object().into_iter().flatten() {
        if !value.is_null() {
            into[key.as_str()] = value.clone();
        }
    }
}

/// Whether there is at least one place named, all inside the working folder.
fn all_local(names: &[&str], cwd: &Path) -> bool {
    !names.is_empty()
        && names.iter().all(|name| {
            let path = cwd.join(name);
            !name.contains("://")
                && !path.components().any(|part| part == Component::ParentDir)
                && path.starts_with(cwd)
        })
}

fn has_url(tool: &Value) -> bool {
    ["title", "rawInput", "locations"]
        .iter()
        .any(|key| tool[*key].to_string().contains("://"))
}

/// An Antigravity tool call as the gate sees it.
fn acp_call(tool: &Value, cwd: &Path) -> Call {
    let list = |key: &str| tool[key].as_array().into_iter().flatten();
    let diffs = || list("content").filter(|c| c["type"] == "diff");
    let mut names: Vec<&str> = Vec::new();
    for entry in list("locations").chain(diffs()) {
        if let Some(path) = entry["path"].as_str()
            && !names.contains(&path)
        {
            names.push(path);
        }
    }
    let kind = tool["kind"].as_str().unwrap_or_default();
    let (verb, effect) = match kind {
        // A search can be a web search, so it must name somewhere local.
        "search" | "think" if all_local(&names, cwd) => ("Use", Effect::Read),
        "read" if all_local(&names, cwd) || !has_url(tool) => ("Use", Effect::Read),
        "read" | "search" | "think" => ("Use", Effect::Outside),
        "edit" | "delete" | "move" if !names.is_empty() => {
            let paths = names.iter().map(|name| cwd.join(name)).collect();
            ("Edit", Effect::Files(paths))
        }
        "fetch" => ("Use", Effect::Outside),
        "execute" => ("Run", Effect::Command),
        _ => ("Use", Effect::Command),
    };
    let changes: Vec<String> = diffs()
        .map(|c| {
            let lines = |key: &str, sign: char| {
                let text = c[key].as_str().unwrap_or_default();
                text.lines()
                    .map(|line| format!("{sign}{line}\n"))
                    .collect::<String>()
            };
            let (old, new) = (lines("oldText", '-'), lines("newText", '+'));
            format!("{}\n{old}{new}", text(&c["path"]))
        })
        .collect();
    let detail = if !changes.is_empty() {
        changes.join("\n")
    } else if tool["rawInput"].is_null() {
        String::new()
    } else {
        serde_json::to_string_pretty(&tool["rawInput"]).unwrap_or_default()
    };
    // Only the ID is sure to be there.
    let id = text(&tool["toolCallId"]);
    let subject = match &effect {
        Effect::Files(_) => names.join(", "),
        _ => named(&[&text(&tool["title"]), kind, &id]),
    };
    let detail = capped(&named(&[&detail, &subject]));
    Call {
        id,
        verb: verb.to_owned(),
        subject,
        detail,
        effect,
    }
}

/// Everything besides the command or diff that changes what a yes allows.
/// It goes first so that a long command can't cut it off.
fn context(params: &Value, folder: &str) -> String {
    let network = &params["networkApprovalContext"];
    let network = match network["host"].as_str() {
        Some(host) => format!("{host} ({})", text(&network["protocol"])),
        None => String::new(),
    };
    let more = &params["additionalPermissions"];
    let more = if more.is_null() {
        String::new()
    } else {
        more.to_string()
    };
    [
        ("Working folder", named(&[&text(&params["cwd"]), folder])),
        ("Network access to", network),
        ("Extra permissions", more),
        ("Environment", text(&params["environmentId"])),
        (
            "Kind",
            Some(text(&params["kind"]))
                .filter(|k| k != "command")
                .unwrap_or_default(),
        ),
        ("Write access to", text(&params["grantRoot"])),
        ("Reason", text(&params["reason"])),
    ]
    .iter()
    .filter(|(_, value)| !value.trim().is_empty())
    .map(|(label, value)| format!("{label}: {value}\n"))
    .collect()
}

/// The call a permission request is about; `None` for any other request.
fn permission(
    method: &str,
    params: &Value,
    cwd: &Path,
    items: &HashMap<String, Item>,
    calls: &HashMap<String, Value>,
) -> Option<Call> {
    let (verb, what) = match method {
        "item/commandExecution/requestApproval" => ("Run", "command"),
        "item/fileChange/requestApproval" => ("Edit", "file change"),
        "session/request_permission" => {
            let asked = &params["toolCall"];
            // The request may leave out what the call already announced.
            let mut tool = calls
                .get(&text(&asked["toolCallId"]))
                .cloned()
                .unwrap_or_else(|| json!({}));
            merge(&mut tool, asked);
            return Some(acp_call(&tool, cwd));
        }
        _ => return None,
    };
    let id = text(&params["itemId"]);
    let item = items.get(&id);
    let command = params["command"].as_str().unwrap_or_default();
    let known = item.map_or("", |item| item.subject.as_str());
    // What is asked about can be one part of the item's command.
    let subject = named(&[command, known, &format!("{what} {id}")]);
    let known = item.map_or("", |item| item.detail.as_str());
    let body = named(&[command, known, &subject]);
    let folder = item.map_or("", |item| item.folder.as_str());
    let detail = context(params, folder) + &body;
    Some(Call {
        id,
        verb: verb.to_owned(),
        subject,
        detail: capped(&detail),
        effect: item.map_or(Effect::Command, |item| item.effect.clone()),
    })
}

const ELICIT: &str = "mcpServer/elicitation/request";

/// How to answer one permission request.
struct Answerer {
    id: Value,
    acp: bool,
    mcp: bool,
    options: Value,
}

impl Answerer {
    fn new(id: &Value, method: &str, params: &Value) -> Self {
        Self {
            id: id.clone(),
            acp: method == "session/request_permission",
            mcp: method == ELICIT,
            options: params["options"].clone(),
        }
    }

    fn reply(&self, allowed: bool) -> Value {
        let result = if self.mcp {
            if allowed {
                json!({"action": "accept", "content": {}})
            } else {
                json!({"action": "decline"})
            }
        } else if self.acp {
            let wanted = if allowed { "allow_once" } else { "reject_once" };
            let option = self
                .options
                .as_array()
                .into_iter()
                .flatten()
                .find(|o| o["kind"] == wanted);
            match option {
                Some(o) => {
                    json!({"outcome": {"outcome": "selected", "optionId": o["optionId"]}})
                }
                None => json!({"outcome": {"outcome": "cancelled"}}),
            }
        } else {
            json!({"decision": if allowed { "accept" } else { "decline" }})
        };
        json!({"jsonrpc": "2.0", "id": self.id, "result": result})
    }
}

/// The reply to write, and what the user said if they refused with a reason.
type Reply = (Value, Option<String>);

/// Asks the gate and turns its verdict into the CLI's answer.
fn ask(
    asks: &mut JoinSet<Reply>,
    gate: Arc<Gate>,
    call: Call,
    events: mpsc::UnboundedSender<AgentEvent>,
    answerer: Answerer,
) {
    asks.spawn(async move {
        let verdict = gate.decide(call, &events, true).await;
        let reply = answerer.reply(verdict == Verdict::Allow);
        let feedback = match verdict {
            Verdict::Deny(reason) if reason.contains(FEEDBACK) => Some(reason),
            _ => None,
        };
        (reply, feedback)
    });
}

/// Returns how the turn ended, once it has.
fn codex_event(
    method: &str,
    params: &Value,
    turn: &mut Turn,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> Option<(bool, String)> {
    let item = &params["item"];
    let id = text(&item["id"]);
    let step = match item["type"].as_str().unwrap_or_default() {
        "commandExecution" => Some((StepKind::Command, text(&item["command"]))),
        "fileChange" => Some((
            StepKind::Edit,
            item["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| text(&c["path"]))
                .collect::<Vec<_>>()
                .join(", "),
        )),
        "webSearch" => Some((StepKind::Web, text(&item["query"]))),
        "mcpToolCall" => Some((StepKind::Other, text(&item["tool"]))),
        "collabAgentToolCall" => Some((StepKind::Agent, text(&item["prompt"]))),
        _ => None,
    };
    match method {
        "item/agentMessage/delta" => {
            let _ = events.send(AgentEvent::TextDelta(text(&params["delta"])));
        }
        "item/started" => {
            if let Some((kind, label)) = step {
                let _ = events.send(AgentEvent::StepStarted { id, kind, label });
            }
        }
        "item/completed" if item["type"] == "agentMessage" => {
            let _ = events.send(AgentEvent::TextDone(text(&item["text"])));
        }
        "item/completed" if step.is_some() => {
            let status = text(&item["status"]);
            let _ = events.send(AgentEvent::StepDone {
                id,
                ok: status != "failed" && status != "declined",
                output: text(&item["aggregatedOutput"]),
            });
        }
        "thread/tokenUsage/updated" => {
            // "last" is one call to the model; a turn can make several.
            let last = &params["tokenUsage"]["last"];
            let number = |key: &str| last[key].as_u64().unwrap_or(0);
            let call = Totals {
                input: number("inputTokens"),
                cached: number("cachedInputTokens"),
                output: number("outputTokens"),
                cost: None,
            };
            turn.usage = Some(turn.usage.unwrap_or_default().plus(call));
        }
        "turn/completed" => {
            let status = text(&params["turn"]["status"]);
            let mut error = text(&params["turn"]["error"]["message"]);
            if error.is_empty() && status != "completed" {
                error = status.clone();
            }
            return Some((status == "completed", error));
        }
        _ => {}
    }
    None
}

fn acp_event(update: &Value, turn: &mut Turn, events: &mpsc::UnboundedSender<AgentEvent>) {
    let id = text(&update["toolCallId"]);
    match update["sessionUpdate"].as_str().unwrap_or_default() {
        "agent_message_chunk" => {
            let piece = text(&update["content"]["text"]);
            turn.reply.push_str(&piece);
            let _ = events.send(AgentEvent::TextDelta(piece));
        }
        "tool_call" => {
            turn.flush(events);
            let kind = match update["kind"].as_str().unwrap_or_default() {
                "execute" => StepKind::Command,
                "read" => StepKind::Read,
                "edit" | "delete" | "move" => StepKind::Edit,
                "search" => StepKind::Search,
                "fetch" => StepKind::Web,
                _ => StepKind::Other,
            };
            let label = text(&update["title"]);
            let _ = events.send(AgentEvent::StepStarted { id, kind, label });
        }
        "tool_call_update" => {
            let status = text(&update["status"]);
            if status == "completed" || status == "failed" {
                let output = update["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["content"]["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let _ = events.send(AgentEvent::StepDone {
                    id,
                    ok: status == "completed",
                    output,
                });
            }
        }
        _ => {}
    }
}

/// `None` when the reply carries no token counts.
fn acp_usage(result: &Value) -> Option<Totals> {
    let usage = [
        &result["usage"],
        &result["_meta"]["usage"],
        &result["_meta"]["turnUsage"],
    ]
    .into_iter()
    .find(|u| u["inputTokens"].is_u64())?;
    let number = |key: &str| usage[key].as_u64().unwrap_or(0);
    let cached = number("cachedReadTokens");
    Some(Totals {
        input: number("inputTokens") + cached,
        cached,
        output: number("outputTokens"),
        cost: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACP: &str = "session/request_permission";

    #[test]
    fn codex_items_say_what_they_touch() {
        let cwd = Path::new("/work");
        let command = json!({"type": "commandExecution", "command": "ls"});
        assert_eq!(codex_item(&command, cwd).unwrap().effect, Effect::Command);
        let change = json!({"type": "fileChange", "changes": [
            {"path": "a.txt", "diff": "+one"},
            {"path": "/else/b", "kind": {"type": "update", "move_path": "c"}, "diff": ""},
        ]});
        let item = codex_item(&change, cwd).unwrap();
        let paths = ["/work/a.txt", "/else/b", "/work/c"].map(PathBuf::from);
        assert_eq!(item.effect, Effect::Files(paths.to_vec()));
        assert_eq!(item.subject, "a.txt, /else/b -> c");
        assert!(item.detail.contains("+one"));
        assert!(codex_item(&json!({"type": "agentMessage"}), cwd).is_none());
    }

    #[test]
    fn antigravity_kinds_map_to_effects() {
        let cwd = Path::new("/work");
        let effect = |tool| acp_call(&tool, cwd).effect;
        assert_eq!(effect(json!({"kind": "read"})), Effect::Read);
        assert_eq!(effect(json!({"kind": "fetch"})), Effect::Outside);
        assert_eq!(effect(json!({"kind": "execute"})), Effect::Command);
        assert_eq!(effect(json!({"kind": "edit"})), Effect::Command);
        assert_eq!(effect(json!({})), Effect::Command);
        let edit = json!({"kind": "edit", "locations": [{"path": "a"}],
            "content": [{"type": "diff", "path": "a", "oldText": "x", "newText": "y"}]});
        let call = acp_call(&edit, cwd);
        assert_eq!(call.effect, Effect::Files(vec![PathBuf::from("/work/a")]));
        assert_eq!(
            (call.subject.as_str(), call.detail.as_str()),
            ("a", "a\n-x\n+y\n")
        );
    }

    #[test]
    fn only_a_local_search_is_reading() {
        let effect = |tool| acp_call(&tool, Path::new("/work")).effect;
        let at = |kind: &str, path: &str| json!({"kind": kind, "locations": [{"path": path}]});
        for kind in ["search", "think"] {
            assert_eq!(effect(json!({"kind": kind})), Effect::Outside);
            assert_eq!(effect(at(kind, "src")), Effect::Read);
            for path in ["/etc", "../x", "https://a.b"] {
                assert_eq!(effect(at(kind, path)), Effect::Outside);
            }
        }
        assert_eq!(effect(at("read", "/etc/hosts")), Effect::Read);
        let web = json!({"kind": "read", "rawInput": {"url": "https://a.b"}});
        assert_eq!(effect(web), Effect::Outside);
    }

    #[test]
    fn plan_locks_codex_down_and_limited_asks() {
        let servers = json!({"a.b": {"tools": {"poke": {"approval_mode": "approve"}}}});
        for mode in [Approvals::Plan, Approvals::AlwaysDeny] {
            let params = thread_params(mode, &servers);
            assert_eq!(params["config"]["default_permissions"], LOCKED);
            assert_eq!(params["config"]["mcp_servers"]["a.b"]["enabled"], false);
            assert!(params.get("sandbox").is_none());
        }
        let params = thread_params(Approvals::AskFirst, &servers);
        let server = &params["config"]["mcp_servers"]["a.b"];
        assert_eq!(server["default_tools_approval_mode"], "prompt");
        assert_eq!(server["tools"]["poke"]["approval_mode"], "prompt");
        assert_eq!(params["approvalsReviewer"], "user");
    }

    #[test]
    fn antigravity_is_put_in_the_intended_mode() {
        let modes = |current| {
            let list = json!([{"id": "yolo"}, {"id": "plan"}, {"id": "default"}]);
            json!({"currentModeId": current, "availableModes": list})
        };
        let pick = |mode, modes: &Value| acp_mode(mode, modes).unwrap();
        for current in ["plan", "yolo"] {
            let picked = pick(Approvals::AskFirst, &modes(current));
            assert_eq!(picked.as_deref(), Some("default"));
        }
        assert_eq!(pick(Approvals::FullAccess, &modes("default")), None);
        assert_eq!(pick(Approvals::AskFirst, &Value::Null), None);
        assert_eq!(pick(Approvals::Plan, &Value::Null).as_deref(), Some("plan"));
        let only = json!({"availableModes": [{"id": "autoEdit"}]});
        assert!(acp_mode(Approvals::AskFirst, &only).is_err());
    }

    #[test]
    fn requests_during_setup_get_an_error() {
        let asked = json!({"id": 3, "method": "x"});
        assert_eq!(refusal(&asked).unwrap()["id"], 3);
        assert!(refusal(&json!({"id": 3, "result": {}})).is_none());
        assert!(refusal(&json!({"method": "x"})).is_none());
    }

    #[test]
    fn a_command_approval_shows_where_and_what_it_opens() {
        let item = json!({"type": "commandExecution", "command": "a && b", "cwd": "/item"});
        let item = codex_item(&item, Path::new("/work")).unwrap();
        let items = HashMap::from([("1".to_owned(), item)]);
        let method = "item/commandExecution/requestApproval";
        let ask = |params| {
            let calls = HashMap::new();
            permission(method, &params, Path::new("/work"), &items, &calls).unwrap()
        };
        let call = ask(json!({"itemId": "1", "command": "b", "cwd": "/else",
            "networkApprovalContext": {"host": "a.example", "protocol": "https"},
            "additionalPermissions": {"network": {"enabled": true}}}));
        assert_eq!(call.subject, "b");
        for line in [
            "Working folder: /else\n",
            "Network access to: a.example (https)\n",
            "Extra permissions: {",
        ] {
            assert!(call.detail.contains(line), "{}", call.detail);
        }
        let call = ask(json!({"itemId": "1"}));
        assert_eq!(call.detail, "Working folder: /item\na && b");
    }

    #[test]
    fn a_bare_request_is_still_named() {
        let (items, calls) = (HashMap::new(), HashMap::new());
        let ask = |method, params| {
            permission(method, &params, Path::new("/work"), &items, &calls).unwrap()
        };
        let params = json!({"itemId": "7", "reason": "network", "grantRoot": "/x"});
        let call = ask("item/fileChange/requestApproval", params);
        assert_eq!(call.subject, "file change 7");
        assert!(call.detail.contains("network") && call.detail.contains("/x"));
        let call = ask(ACP, json!({"toolCall": {"toolCallId": "9"}}));
        assert_eq!((call.subject.as_str(), call.detail.as_str()), ("9", "9"));
    }

    #[test]
    fn a_permission_request_uses_what_was_announced() {
        let mut calls = HashMap::new();
        let announced = json!({"sessionUpdate": "tool_call", "toolCallId": "1",
            "kind": "delete", "locations": [{"path": "a"}]});
        assert_eq!(track(&mut calls, &announced), None);
        let params = json!({"toolCall": {"toolCallId": "1"}});
        let cwd = Path::new("/work");
        let call = permission(ACP, &params, cwd, &HashMap::new(), &calls).unwrap();
        assert_eq!(call.effect, Effect::Files(vec![PathBuf::from("/work/a")]));
        let done = json!({"sessionUpdate": "tool_call_update", "toolCallId": "1",
            "status": "completed"});
        assert_eq!(track(&mut calls, &done), Some("1".to_owned()));
        assert!(calls.is_empty());
    }
}
