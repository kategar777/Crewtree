//! Codex and Antigravity. Both are driven with JSON-RPC, one message a line:
//! Codex through `codex app-server`, Antigravity through `agy acp` (the Agent
//! Client Protocol). Their permission requests come to the window.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot};

use crate::agent::{
    Adapter, AgentEvent, AgentKind, ApprovalRequest, Approvals, Cancel, Finished, Model, Run,
    RunRequest, StepKind, Totals,
};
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
            if reply["id"] == id && reply.get("method").is_none() {
                if let Some(error) = reply.get("error") {
                    anyhow::bail!("{}", text(&error["message"]));
                }
                return Ok(reply["result"].clone());
            }
        }
    }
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

const PLAN_ONLY: &str = "Plan only. Do not create, change or delete any file. \
    Read what you need, then reply with a plan.";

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
        // Read-only with "untrusted" makes anything but safe reading ask first.
        let (policy, sandbox) = match request.approvals {
            // Nothing to ask about: the sandbox stops any writing.
            Approvals::Plan => ("never", "read-only"),
            Approvals::AskFirst | Approvals::FullAccess | Approvals::AlwaysDeny => {
                ("untrusted", "read-only")
            }
        };
        let mut params = json!({"cwd": cwd, "approvalPolicy": policy, "sandbox": sandbox});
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
    if request.approvals == Approvals::Plan {
        let params = json!({"sessionId": session, "modeId": "plan"});
        peer.call("session/set_mode", params).await?;
    }
    Ok((session, model))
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
    // Approval answers come back here, as replies ready to write.
    let (answer, mut answers) = mpsc::unbounded_channel::<Value>();
    let mut turn: Option<Turn> = None;
    let mut first = Some(request.prompt.clone()).filter(|p| !p.is_empty());
    loop {
        if let Some(prompt) = first.take() {
            let _ = events.send(AgentEvent::Started {
                session_id: session.clone(),
                model: model.clone(),
            });
            // Codex has no plan mode to switch on, so it is also told.
            let prompt = if kind == AgentKind::Codex && request.approvals == Approvals::Plan {
                format!("{PLAN_ONLY}\n\n{prompt}")
            } else {
                prompt
            };
            let input = json!([{"type": "text", "text": prompt}]);
            let id = if kind == AgentKind::Codex {
                let params = json!({"threadId": session, "input": input});
                peer.request("turn/start", params).await?
            } else {
                let params = json!({"sessionId": session, "prompt": input});
                peer.request("session/prompt", params).await?
            };
            turn = Some(Turn {
                id: Some(id),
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
            Some(reply) = answers.recv() => peer.write(reply).await?,
            message = peer.read() => {
                let message = message?;
                let method = message["method"].as_str().unwrap_or_default();
                if method.is_empty() {
                    let Some(current) = turn.as_mut().filter(|t| message["id"] == t.id.unwrap_or(0)) else {
                        continue;
                    };
                    if let Some(error) = message.get("error") {
                        let _ = events.send(finished(false, &text(&error["message"]), None));
                        turn = None;
                    } else if kind == AgentKind::Antigravity {
                        current.flush(events);
                        let usage = acp_usage(&message["result"]);
                        let reason = text(&message["result"]["stopReason"]);
                        let ok = reason != "refusal" && reason != "cancelled";
                        let _ = events.send(finished(ok, if ok { "" } else { &reason }, usage));
                        turn = None;
                    }
                    continue;
                }
                if let Some(id) = message.get("id") {
                    ask(id, method, &message["params"], request.approvals, events, &answer);
                    continue;
                }
                let Some(current) = turn.as_mut() else { continue };
                if kind == AgentKind::Codex {
                    if codex_event(method, &message["params"], current, events) {
                        turn = None;
                    }
                } else if method == "session/update" {
                    acp_event(&message["params"]["update"], current, events);
                }
            }
        }
    }
}

/// Passes a permission request to the window and answers with what it says.
fn ask(
    id: &Value,
    method: &str,
    params: &Value,
    approvals: Approvals,
    events: &mpsc::UnboundedSender<AgentEvent>,
    answer: &mpsc::UnboundedSender<Value>,
) {
    let id = id.clone();
    let command = params["command"].as_str().unwrap_or_default();
    let (verb, subject) = match method {
        "item/commandExecution/requestApproval" => ("Run", command.to_owned()),
        "item/fileChange/requestApproval" => ("Edit", "the files shown above".to_owned()),
        "session/request_permission" => ("Use", text(&params["toolCall"]["title"])),
        _ => {
            let error = json!({"code": -32601, "message": "Not supported"});
            let _ = answer.send(json!({"jsonrpc": "2.0", "id": id, "error": error}));
            return;
        }
    };
    let options = params["options"].clone();
    let acp = method == "session/request_permission";
    let reply = move |allowed: bool| {
        let result = if acp {
            let wanted = if allowed { "allow_once" } else { "reject_once" };
            let option = options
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
        json!({"jsonrpc": "2.0", "id": id, "result": result})
    };
    if let Some(allowed) = approvals.answer() {
        let _ = answer.send(reply(allowed));
        return;
    }
    let (send, wait) = oneshot::channel();
    let _ = events.send(AgentEvent::Approval(ApprovalRequest {
        verb: verb.to_owned(),
        subject,
        reply: send,
    }));
    let answer = answer.clone();
    tokio::spawn(async move {
        let allowed = wait.await.unwrap_or(false);
        let _ = answer.send(reply(allowed));
    });
}

/// Returns whether the turn is over.
fn codex_event(
    method: &str,
    params: &Value,
    turn: &mut Turn,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> bool {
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
            let _ = events.send(finished(status == "completed", &error, turn.usage));
            return true;
        }
        _ => {}
    }
    false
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
