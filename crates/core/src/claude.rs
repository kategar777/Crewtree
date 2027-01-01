//! Claude Code, run headless with `claude -p`.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::mpsc;

use crate::agent::{
    Adapter, AgentEvent, AgentKind, ApprovalRequest, Approvals, Cancel, Finished, Model, Run,
    RunRequest, SlashCommand, StepKind, Totals,
};
use crate::approval::{Broker, Question, SERVER, TOOL};
use crate::process;

pub struct Claude {
    pub program: PathBuf,
    /// The program that answers as the approval tool when started with
    /// [`crate::approval::HELPER_FLAG`].
    pub helper: PathBuf,
    /// Extra environment variables.
    pub env: Vec<(String, String)>,
}

impl Adapter for Claude {
    fn kind(&self) -> AgentKind {
        AgentKind::Claude
    }

    fn start(&self, request: RunRequest) -> Result<Run> {
        let (events, receiver) = mpsc::unbounded_channel();
        let cancel = Cancel::default();
        let stop = cancel.clone();
        let (prompts, next) = mpsc::unbounded_channel();
        let (program, helper, env) = (self.program.clone(), self.helper.clone(), self.env.clone());
        tokio::spawn(async move {
            if let Err(error) = drive(program, helper, env, request, &events, next, stop).await {
                let _ = events.send(AgentEvent::Finished(Finished {
                    ok: false,
                    error: format!("{error:#}"),
                    usage: None,
                }));
            }
        });
        Ok(Run {
            events: receiver,
            cancel,
            prompts,
        })
    }
}

/// How long a process with nothing to do is kept for the next message.
const IDLE: Duration = Duration::from_secs(10 * 60);

fn user_message(prompt: &str) -> Value {
    json!({"type": "user", "message": {"role": "user", "content": prompt}})
}

async fn send(stdin: &mut ChildStdin, message: &Value) -> std::io::Result<()> {
    stdin.write_all(format!("{message}\n").as_bytes()).await?;
    stdin.flush().await
}

async fn drive(
    program: PathBuf,
    helper: PathBuf,
    env: Vec<(String, String)>,
    request: RunRequest,
    events: &mpsc::UnboundedSender<AgentEvent>,
    mut prompts: mpsc::UnboundedReceiver<String>,
    cancel: Cancel,
) -> Result<()> {
    let mut command = Command::new(&program);
    command
        .args(["-p", "--output-format", "stream-json", "--verbose"])
        .args(["--input-format", "stream-json"])
        .arg("--include-partial-messages")
        .current_dir(&request.cwd)
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(session) = &request.session_id {
        command.arg("--resume").arg(session);
    }
    if let Some(model) = &request.model {
        command.arg("--model").arg(model);
    }

    let (ask, mut questions) = mpsc::unbounded_channel::<Question>();
    let mode = match request.approvals {
        Approvals::Plan => "plan",
        Approvals::AskFirst | Approvals::FullAccess | Approvals::AlwaysDeny => "manual",
    };
    command.args(["--permission-mode", mode]);
    // Both live until the run ends. The file holds the token, so it is private
    // to this user and never passed on a command line.
    let mut _broker = None;
    let mut _config = None;
    if request.approvals.answer() == Some(false) {
        command.args(["--permission-prompts", "none"]);
    } else {
        let broker = Broker::start(ask).await?;
        let mut file = tempfile::Builder::new().suffix(".json").tempfile()?;
        write!(file, "{}", broker.mcp_config(&helper))?;
        file.flush()?;
        command.arg("--mcp-config").arg(file.path());
        command
            .arg("--permission-prompt-tool")
            .arg(format!("mcp__{SERVER}__{TOOL}"));
        _broker = Some(broker);
        _config = Some(file);
    }

    let mut child =
        process::spawn(command).with_context(|| format!("Couldn't start {}", program.display()))?;
    let mut stdin = child.stdin().take().context("No input pipe")?;
    let stdout = child.stdout().take().context("No output pipe")?;
    let mut stderr = child.stderr().take().context("No error pipe")?;
    let hello = json!({"type": "control_request", "request_id": "init",
        "request": {"subtype": "initialize"}});
    send(&mut stdin, &hello).await?;
    // An empty prompt only starts the CLI, so the first message is quick.
    let mut busy = !request.prompt.is_empty();
    if busy {
        send(&mut stdin, &user_message(&request.prompt)).await?;
    }
    let errors = tokio::spawn(async move {
        let mut tail = Vec::new();
        let mut buffer = [0; 4096];
        while let Ok(read @ 1..) = stderr.read(&mut buffer).await {
            tail.extend_from_slice(&buffer[..read]);
            tail.drain(..tail.len().saturating_sub(2000));
        }
        String::from_utf8_lossy(&tail).trim().to_owned()
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut background = 0;
    // Whether this turn has shown any reply text.
    let mut spoke = false;
    // The CLI's totals are for the whole process, so each turn takes its share.
    let mut counted = Totals::default();
    let last = loop {
        tokio::select! {
            () = cancel.cancelled() => break busy.then(|| failed("Cancelled")),
            () = events.closed() => break None,
            next = prompts.recv() => {
                let Some(prompt) = next else { break None };
                busy = true;
                send(&mut stdin, &user_message(&prompt)).await?;
            }
            () = tokio::time::sleep(IDLE), if !busy && background == 0 => break None,
            Some(question) = questions.recv() => {
                let ask = approval(question, &request.cwd);
                match request.approvals.answer() {
                    Some(allowed) => {
                        let _ = ask.reply.send(allowed);
                    }
                    None => {
                        let _ = events.send(AgentEvent::Approval(ask));
                    }
                }
            }
            line = lines.next_line() => {
                let Some(line) = line? else {
                    if !busy {
                        break None;
                    }
                    let status = child.wait().await?;
                    let tail = tokio::time::timeout(Duration::from_secs(1), errors)
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or_default();
                    break Some(failed(&if tail.is_empty() {
                        format!("Claude Code stopped without a result ({status})")
                    } else {
                        tail
                    }));
                };
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if value["type"] == "system" && value["subtype"] == "background_tasks_changed" {
                    background = value["tasks"].as_array().map_or(0, Vec::len);
                }
                for mut event in parse(&value, &request.cwd) {
                    match &mut event {
                        // Claude can start a turn itself when a background task ends.
                        AgentEvent::Started { .. } => busy = true,
                        AgentEvent::TextDelta(_) | AgentEvent::TextDone(_) => spoke = true,
                        AgentEvent::Finished(finished) => {
                            // Some slash commands answer only in the result.
                            let reply = value["result"].as_str().unwrap_or_default();
                            if finished.ok && !spoke && !reply.is_empty() {
                                let _ = events.send(AgentEvent::TextDone(reply.to_owned()));
                            }
                            busy = false;
                            spoke = false;
                            if let Some(total) = finished.usage {
                                finished.usage = Some(total.since(counted));
                                counted = total;
                            }
                        }
                        _ => {}
                    }
                    let _ = events.send(event);
                }
            }
        }
    };

    drop(stdin);
    let _ = child.start_kill();
    let _ = child.wait().await;
    if let Some(finished) = last {
        let _ = events.send(AgentEvent::Finished(finished));
    }
    Ok(())
}

fn failed(error: &str) -> Finished {
    Finished {
        ok: false,
        error: error.to_owned(),
        usage: None,
    }
}

/// Turns one line of `stream-json` output into events.
fn parse(line: &Value, cwd: &Path) -> Vec<AgentEvent> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let blocks = || line["message"]["content"].as_array().into_iter().flatten();
    // Messages from subagents belong to the step that started them.
    if let Some(parent) = line["parent_tool_use_id"].as_str() {
        return blocks()
            .filter(|block| block["type"] == "tool_use")
            .map(|block| AgentEvent::TaskNote {
                id: parent.to_owned(),
                line: step(&text(&block["name"]), &block["input"], cwd).1,
            })
            .collect();
    }
    match line["type"].as_str() {
        Some("system") if line["subtype"] == "init" => vec![AgentEvent::Started {
            session_id: text(&line["session_id"]),
            model: text(&line["model"]),
        }],
        Some("stream_event") if line["event"]["delta"]["type"] == "text_delta" => {
            vec![AgentEvent::TextDelta(text(&line["event"]["delta"]["text"]))]
        }
        Some("assistant") => blocks()
            .filter_map(|block| match block["type"].as_str()? {
                "text" => Some(AgentEvent::TextDone(text(&block["text"]))),
                "tool_use" => {
                    let (kind, label) = step(&text(&block["name"]), &block["input"], cwd);
                    Some(AgentEvent::StepStarted {
                        id: text(&block["id"]),
                        kind,
                        label,
                    })
                }
                _ => None,
            })
            .collect(),
        Some("user") => blocks()
            .filter(|block| block["type"] == "tool_result")
            .map(|block| AgentEvent::StepDone {
                id: text(&block["tool_use_id"]),
                ok: block["is_error"] != true,
                output: output(&block["content"]),
            })
            .collect(),
        Some("system") if line["subtype"] == "task_started" => vec![AgentEvent::TaskStarted {
            id: text(&line["tool_use_id"]),
            label: text(&line["description"]),
            agent: line["subagent_type"].as_str().map(str::to_owned),
            background: line["is_backgrounded"] == true,
        }],
        Some("system") if line["subtype"] == "task_progress" => vec![AgentEvent::TaskNote {
            id: text(&line["tool_use_id"]),
            line: text(&line["description"]),
        }],
        Some("system") if line["subtype"] == "task_notification" => vec![AgentEvent::TaskDone {
            id: text(&line["tool_use_id"]),
            ok: line["status"] == "completed",
            summary: shorten(&text(&line["summary"])),
        }],
        Some("control_response") if line["response"]["request_id"] == "init" => {
            let body = &line["response"]["response"];
            let list = |key: &str| body[key].as_array().into_iter().flatten();
            vec![AgentEvent::Catalog {
                commands: list("commands")
                    .map(|command| SlashCommand {
                        name: text(&command["name"]),
                        description: text(&command["description"]),
                        hint: text(&command["argumentHint"]),
                    })
                    .collect(),
                models: list("models")
                    .map(|model| Model {
                        value: text(&model["value"]),
                        name: text(&model["displayName"]),
                    })
                    .collect(),
            }]
        }
        Some("result") => {
            let ok = line["is_error"] != true && line["subtype"] == "success";
            let error = if ok {
                String::new()
            } else {
                line["result"]
                    .as_str()
                    .or_else(|| line["subtype"].as_str())
                    .unwrap_or("The run failed")
                    .to_owned()
            };
            vec![AgentEvent::Finished(Finished {
                ok,
                error,
                usage: totals(line),
            })]
        }
        _ => Vec::new(),
    }
}

/// `modelUsage` and `total_cost_usd` cover everything this process has done.
fn totals(result: &Value) -> Option<Totals> {
    let models = result["modelUsage"].as_object()?;
    if models.is_empty() {
        return None;
    }
    let mut totals = Totals {
        cost: result["total_cost_usd"].as_f64(),
        ..Totals::default()
    };
    for model in models.values() {
        let count = |key: &str| model[key].as_u64().unwrap_or_default();
        totals.cached += count("cacheReadInputTokens");
        totals.input += count("inputTokens")
            + count("cacheReadInputTokens")
            + count("cacheCreationInputTokens");
        totals.output += count("outputTokens");
    }
    Some(totals)
}

fn shorten(text: &str) -> String {
    match text.char_indices().nth(4000) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// A tool result's text, cut to a readable length.
fn output(content: &Value) -> String {
    match content {
        Value::String(text) => shorten(text),
        Value::Array(parts) => shorten(
            &parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => String::new(),
    }
}

fn step(tool: &str, input: &Value, cwd: &Path) -> (StepKind, String) {
    let field = |key: &str| input[key].as_str().map(str::to_owned);
    let file = || field("file_path").map(|path| relative(&path, cwd));
    let (kind, label) = match tool {
        "Bash" | "PowerShell" => (StepKind::Command, field("command")),
        "Read" => (StepKind::Read, file()),
        "Edit" | "Write" => (StepKind::Edit, file()),
        "NotebookEdit" => (
            StepKind::Edit,
            field("notebook_path").map(|path| relative(&path, cwd)),
        ),
        "Grep" | "Glob" => (StepKind::Search, field("pattern")),
        "WebFetch" => (StepKind::Web, field("url")),
        "WebSearch" => (StepKind::Web, field("query")),
        "Task" | "Agent" => (StepKind::Agent, field("description")),
        _ if tool.starts_with("mcp__playwright") => (StepKind::Browser, None),
        _ => (StepKind::Other, None),
    };
    (kind, label.unwrap_or_else(|| tool.to_owned()))
}

fn relative(path: &str, cwd: &Path) -> String {
    Path::new(path)
        .strip_prefix(cwd)
        .map_or_else(|_| path.to_owned(), |rest| rest.display().to_string())
}

fn approval(question: Question, cwd: &Path) -> ApprovalRequest {
    let (kind, label) = step(&question.tool, &question.input, cwd);
    let verb = match kind {
        StepKind::Command => "Run",
        StepKind::Edit => "Edit",
        _ => "Use",
    };
    // Say which tool it is, unless the command or file already says it.
    let subject = match kind {
        StepKind::Command | StepKind::Edit => label,
        _ if label == question.tool => label,
        _ => format!("{} on {label}", question.tool),
    };
    ApprovalRequest {
        verb: verb.to_owned(),
        subject,
        reply: question.reply,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn totals_count_cached_tokens_as_input() {
        let result = json!({ "total_cost_usd": 0.5, "modelUsage": { "m": {
            "inputTokens": 10, "cacheReadInputTokens": 20,
            "cacheCreationInputTokens": 5, "outputTokens": 7 } } });
        let totals = totals(&result).unwrap();
        assert_eq!((totals.input, totals.cached, totals.output), (35, 20, 7));
        assert_eq!(totals.cost, Some(0.5));
    }

    #[test]
    fn a_result_without_usage_has_no_totals() {
        assert_eq!(totals(&json!({ "modelUsage": {} })), None);
    }

    #[test]
    fn subagent_messages_are_left_out() {
        let line = json!({ "type": "assistant", "parent_tool_use_id": "t1",
            "message": { "content": [{ "type": "text", "text": "inside" }] } });
        assert!(parse(&line, Path::new("/p")).is_empty());
    }

    #[test]
    fn reads_the_catalog_and_tasks() {
        let line = json!({ "type": "control_response", "response": { "request_id": "init",
            "response": { "commands": [{ "name": "compact", "description": "d", "argumentHint": "" }],
                          "models": [{ "value": "opus", "displayName": "Opus" }] } } });
        assert!(matches!(&parse(&line, Path::new("/p"))[..],
            [AgentEvent::Catalog { commands, models }] if commands[0].name == "compact" && models[0].value == "opus"));
        let line = json!({ "type": "system", "subtype": "task_started", "tool_use_id": "t1",
            "description": "count files", "subagent_type": "general-purpose" });
        assert!(matches!(
            &parse(&line, Path::new("/p"))[..],
            [AgentEvent::TaskStarted {
                agent: Some(_),
                background: false,
                ..
            }]
        ));
        let line = json!({ "type": "assistant", "parent_tool_use_id": "t1", "message": { "content":
            [{ "type": "tool_use", "name": "Bash", "input": { "command": "ls" } }] } });
        assert!(matches!(&parse(&line, Path::new("/p"))[..],
            [AgentEvent::TaskNote { line, .. }] if line == "ls"));
    }

    #[test]
    fn file_paths_are_shown_from_the_project_folder() {
        let (kind, label) = step(
            "Edit",
            &json!({ "file_path": "/p/src/a.rs" }),
            Path::new("/p"),
        );
        assert_eq!(kind, StepKind::Edit);
        assert_eq!(label, Path::new("src/a.rs").display().to_string());
    }
}
