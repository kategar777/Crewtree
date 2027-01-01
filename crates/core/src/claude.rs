//! Claude Code, run headless with `claude -p`.

use std::collections::HashSet;
use std::fmt::{Display, Write as _};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::agent::{
    Adapter, AgentEvent, AgentKind, Approvals, Cancel, Finished, Model, Run, RunRequest,
    SlashCommand, StepKind, Totals,
};
use crate::approval::{Broker, HELPER_FLAG, Kind, Question, SERVER, TOOL};
use crate::gate::{self, Call, Effect, Gate, Verdict};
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
    let gate = Gate::new(&request);
    let mode = request.mode();
    let read_only = matches!(mode, Approvals::Plan | Approvals::AlwaysDeny);
    command.args(["--permission-mode", "manual"]);
    let mut prompt = gate::instructions(mode).to_owned();
    // A repository's settings can run commands (`apiKeyHelper`), send the
    // user's token elsewhere (`env`) and start MCP servers, all before anything
    // is asked. Only Full access takes them; CLAUDE.md is then added by hand.
    if mode != Approvals::FullAccess {
        command.args(["--setting-sources", "user"]);
        prompt.push_str(&memory(&request.cwd));
    }
    // A file, because a command line can't hold much.
    let prompt = private_file(&prompt)?;
    command
        .arg("--append-system-prompt-file")
        .arg(prompt.path());
    // All live until the run ends. The configuration holds the token, so the
    // files are private to this user and it is never on a command line.
    let mut _hooked = None;
    if read_only {
        // Hooks, `!` lines and slash commands run outside the tool list, so
        // they are all switched off.
        let off = json!({ "disableAllHooks": true, "disableSkillShellExecution": true });
        command
            .arg("--settings")
            .arg(off.to_string())
            .arg("--disable-slash-commands")
            .args(["--permission-prompts", "none"])
            .args(["--tools", "Read,Glob,Grep"])
            .arg("--strict-mcp-config");
    } else {
        let broker = Broker::start(ask).await?;
        let config = private_file(&broker.mcp_config(&helper))?;
        let settings = private_file(&settings(&helper, config.path()))?;
        command.arg("--settings").arg(settings.path());
        command.arg("--mcp-config").arg(config.path());
        command
            .arg("--permission-prompt-tool")
            .arg(format!("mcp__{SERVER}__{TOOL}"));
        _hooked = Some((broker, config, settings));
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
    // Questions waiting on the gate. They end with this function.
    let mut asking = JoinSet::new();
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
                while asking.try_join_next().is_some() {}
                asking.spawn(respond(gate.clone(), question, request.cwd.clone(), events.clone()));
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
                // A subagent's results too, which `parse` leaves out: a call the
                // CLI itself refused gets no hook afterwards.
                for id in results(&value) {
                    gate.done(id).await;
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
                    if let AgentEvent::Finished(_) = event {
                        gate.finish_turn().await;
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

/// The calls that this line of `stream-json` output has results for.
fn results(line: &Value) -> impl Iterator<Item = &str> {
    let blocks = (line["type"] == "user").then(|| line["message"]["content"].as_array());
    blocks
        .flatten()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "tool_result")
        .filter_map(|block| block["tool_use_id"].as_str())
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

const MAX_MEMORY: u64 = 100_000;

/// The project's CLAUDE.md files and what they `@` import, read here because the
/// CLI skips them along with the project's settings. Only text is taken, and
/// only from files inside the project. The home folder is never the project, as
/// its `.claude` folder holds the login token.
fn memory(cwd: &Path) -> String {
    let dirs = directories::BaseDirs::new();
    memory_in(cwd, dirs.as_ref().map(directories::BaseDirs::home_dir))
}

fn memory_in(cwd: &Path, home: Option<&Path>) -> String {
    let Ok(cwd) = cwd.canonicalize() else {
        return String::new();
    };
    let home = home.and_then(|home| home.canonicalize().ok());
    let holds_home = |folder: &Path| home.as_ref().is_some_and(|home| home.starts_with(folder));
    if holds_home(&cwd) {
        return String::new();
    }
    let private = home.as_ref().map(|home| {
        let folder = home.join(".claude");
        folder.canonicalize().unwrap_or(folder)
    });
    let root = cwd
        .ancestors()
        .find(|folder| folder.join(".git").exists())
        .filter(|folder| !holds_home(folder))
        .unwrap_or(&cwd);
    let mut wanted: Vec<PathBuf> = cwd
        .ancestors()
        .take_while(|folder| folder.starts_with(root))
        .flat_map(|folder| {
            ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"].map(|name| folder.join(name))
        })
        .collect();
    // The outermost folder's come first, as in the CLI.
    wanted.reverse();
    let (mut text, mut read, mut next) = (String::new(), HashSet::new(), 0);
    let mut left = MAX_MEMORY;
    while let Some(path) = wanted.get(next) {
        next += 1;
        // Resolving links first keeps them from leading out of the project.
        let Ok(path) = path.canonicalize() else {
            continue;
        };
        if !path.starts_with(root)
            || private.as_ref().is_some_and(|p| path.starts_with(p))
            || !path.is_file()
            || !read.insert(path.clone())
        {
            continue;
        }
        let mut bytes = Vec::new();
        let file = std::fs::File::open(&path);
        if file
            .and_then(|file| file.take(left).read_to_end(&mut bytes))
            .is_err()
        {
            continue;
        }
        left -= bytes.len() as u64;
        // The cap can split a character, and not every file is UTF-8.
        let content = String::from_utf8_lossy(&bytes);
        let folder = path.parent().unwrap_or(root);
        let imports = content
            .split_whitespace()
            .filter_map(|w| w.strip_prefix('@'));
        wanted.extend(imports.map(|import| folder.join(import)));
        let _ = write!(
            text,
            "\n\nProject instructions from {}:\n{content}",
            path.display()
        );
        if left == 0 {
            break;
        }
    }
    text
}

/// A temporary file only this user can read.
fn private_file(content: &impl Display) -> Result<NamedTempFile> {
    let mut file = tempfile::Builder::new().suffix(".json").tempfile()?;
    write!(file, "{content}")?;
    file.flush()?;
    Ok(file)
}

/// Hooks see every call, including those the user's allow-rules would let run
/// without asking. If a hook fails, the `ask` rules still bring changes to the
/// prompt tool.
fn settings(helper: &Path, config: &Path) -> Value {
    let hooks = json!([{ "matcher": "*", "hooks": [{
        "type": "command",
        "command": helper,
        "args": [json!(HELPER_FLAG), json!("hook"), json!(config)],
        // A day, so that a person has time to answer.
        "timeout": 86400,
    }]}]);
    let ask = [
        "Bash",
        "PowerShell",
        "Edit",
        "Write",
        "NotebookEdit",
        "WebFetch",
        "WebSearch",
        "Monitor",
    ];
    json!({ "disableAllHooks": false, "disableSkillShellExecution": true,
        "permissions": { "ask": ask }, "hooks": {
        "PreToolUse": hooks,
        "PostToolUse": hooks,
        "PostToolUseFailure": hooks,
    }})
}

/// Takes one question to the gate and answers it.
async fn respond(
    gate: Arc<Gate>,
    question: Question,
    cwd: PathBuf,
    events: mpsc::UnboundedSender<AgentEvent>,
) {
    let verdict = match question.kind {
        Kind::After => {
            gate.done(&question.id).await;
            Verdict::Pass
        }
        kind => {
            let call = call(&question.tool, &question.input, question.id, &cwd);
            let prompted = kind == Kind::Prompt;
            match gate.decide(call, &events, prompted).await {
                // The CLI is waiting for a yes, and no opinion isn't one.
                Verdict::Pass if prompted => Verdict::Deny("Nothing approved this.".to_owned()),
                verdict => verdict,
            }
        }
    };
    let _ = question.reply.send(verdict);
}

/// Describes a tool call for the gate and the person approving it.
fn call(tool: &str, input: &Value, id: String, cwd: &Path) -> Call {
    let (kind, label) = step(tool, input, cwd);
    let verb = match kind {
        StepKind::Command => "Run",
        StepKind::Edit => "Edit",
        _ => "Use",
    };
    // Say which tool it is, unless the command or file already says it.
    let subject = match kind {
        StepKind::Command | StepKind::Edit => label,
        _ if label == tool => label,
        _ => format!("{tool} on {label}"),
    };
    Call {
        id,
        verb: verb.to_owned(),
        subject,
        detail: detail(tool, input),
        effect: effect(tool, input, cwd),
    }
}

/// Unknown tools count as commands, which could change anything.
fn effect(tool: &str, input: &Value, cwd: &Path) -> Effect {
    let file = |key: &str| match input[key].as_str() {
        Some(path) => Effect::Files(vec![cwd.join(path)]),
        // A write that names no file could go anywhere.
        None => Effect::Command,
    };
    match tool {
        "Read" | "Glob" | "Grep" | "LS" | "NotebookRead" | "TodoWrite" | "Task" | "Agent"
        | "TaskOutput" | "TaskStop" | "BashOutput" | "KillShell" | "ToolSearch" | "Skill"
        | "ExitPlanMode" | "AskUserQuestion" => Effect::Read,
        "Edit" | "Write" | "MultiEdit" => file("file_path"),
        "NotebookEdit" => file("notebook_path"),
        "WebFetch" | "WebSearch" => Effect::Outside,
        _ if tool.starts_with("mcp__multiharness__") => Effect::Read,
        _ => Effect::Command,
    }
}

const MAX_DETAIL: usize = 20_000;

/// The exact parameters of a call.
fn detail(tool: &str, input: &Value) -> String {
    let field = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let marked = |mark: &str, value: &Value| -> String {
        field(value)
            .lines()
            .map(|line| format!("\n{mark} {line}"))
            .collect()
    };
    let change =
        |edit: &Value| marked("-", &edit["old_string"]) + &marked("+", &edit["new_string"]);
    let every = |edit: &Value| {
        match edit["replace_all"] == true {
            true => "\nReplaces EVERY occurrence (replace_all)",
            false => "",
        }
        .to_owned()
    };
    let mut text = match tool {
        "Bash" | "PowerShell" => {
            let mut text = String::new();
            // First, so that a long command can't push it out of sight.
            if input["dangerouslyDisableSandbox"] == true {
                text.push_str("WARNING: dangerouslyDisableSandbox, runs outside the sandbox\n");
            }
            text.push_str(&field(&input["command"]));
            if let Some(description) = input["description"].as_str() {
                let _ = write!(text, "\n\nAgent's description: {description}");
            }
            text
        }
        "Edit" => field(&input["file_path"]) + &every(input) + &change(input),
        "MultiEdit" => {
            let edits = input["edits"].as_array().into_iter().flatten();
            let edits = edits.map(|edit| every(edit) + &change(edit));
            field(&input["file_path"]) + &edits.collect::<String>()
        }
        "Write" => field(&input["file_path"]) + &marked("+", &input["content"]),
        _ => format!("{input:#}"),
    };
    if let Some((end, _)) = text.char_indices().nth(MAX_DETAIL - 1) {
        let hidden = text[end..].chars().count();
        text.truncate(end);
        let _ = write!(text, "…\n[{hidden} more characters not shown]");
    }
    text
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
    fn a_subagents_results_are_counted() {
        let line = json!({ "type": "user", "parent_tool_use_id": "t1", "message": { "content":
            [{ "type": "tool_result", "tool_use_id": "t2", "is_error": true }] } });
        assert_eq!(results(&line).collect::<Vec<_>>(), ["t2"]);
        assert!(parse(&line, Path::new("/p")).is_empty());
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
    fn tools_are_sorted_by_what_they_can_touch() {
        let of = |tool: &str, input: Value| effect(tool, &input, Path::new("/p"));
        for tool in [
            "Read",
            "Grep",
            "Task",
            "Skill",
            "mcp__multiharness__approve",
        ] {
            assert_eq!(of(tool, json!({})), Effect::Read, "{tool}");
        }
        for tool in ["Bash", "PowerShell", "mcp__github__push", "SomethingNew"] {
            assert_eq!(of(tool, json!({})), Effect::Command, "{tool}");
        }
        for tool in ["WebFetch", "WebSearch"] {
            assert_eq!(of(tool, json!({})), Effect::Outside, "{tool}");
        }
        let a = Effect::Files(vec![Path::new("/p").join("a.rs")]);
        for tool in ["Edit", "Write", "MultiEdit"] {
            assert_eq!(of(tool, json!({ "file_path": "a.rs" })), a, "{tool}");
        }
        assert_eq!(of("NotebookEdit", json!({ "notebook_path": "a.rs" })), a);
        assert_eq!(of("Write", json!({})), Effect::Command);
    }

    #[test]
    fn the_detail_shows_exact_parameters() {
        let bash = json!({ "command": "ls -a", "description": "List" });
        assert_eq!(detail("Bash", &bash), "ls -a\n\nAgent's description: List");
        let unsandboxed = json!({ "command": "ls", "dangerouslyDisableSandbox": true });
        assert!(detail("Bash", &unsandboxed).starts_with("WARNING: dangerouslyDisableSandbox"));
        let all = json!({ "file_path": "/p/a", "old_string": "x", "new_string": "y",
            "replace_all": true });
        assert!(detail("Edit", &all).contains("EVERY occurrence"));
        let edit = json!({ "file_path": "/p/a", "old_string": "x\ny", "new_string": "z" });
        assert_eq!(detail("Edit", &edit), "/p/a\n- x\n- y\n+ z");
        let multi = json!({ "file_path": "/p/a", "edits": [
            { "old_string": "1", "new_string": "2" }, { "old_string": "3", "new_string": "4" }] });
        assert_eq!(detail("MultiEdit", &multi), "/p/a\n- 1\n+ 2\n- 3\n+ 4");
        let write = json!({ "file_path": "/p/a", "content": "x\ny\n" });
        assert_eq!(detail("Write", &write), "/p/a\n+ x\n+ y");
        assert!(detail("Other", &json!({ "k": 1 })).contains("\"k\": 1"));
        let long = json!({ "command": "é".repeat(MAX_DETAIL + 5) });
        let cut = detail("Bash", &long);
        assert!(
            cut.ends_with("…\n[6 more characters not shown]"),
            "{}",
            &cut[cut.len() - 40..]
        );
    }

    #[test]
    fn memory_follows_imports_only_inside_the_project() {
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret");
        std::fs::write(&secret, "hunter2").unwrap();
        let project = tempfile::tempdir().unwrap();
        let import = format!("@more.md @{}", secret.display());
        std::fs::write(project.path().join("CLAUDE.md"), import).unwrap();
        std::fs::write(project.path().join("more.md"), "kumquat @CLAUDE.md").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, project.path().join("CLAUDE.local.md")).unwrap();
        let text = memory(project.path());
        assert_eq!(text.matches("kumquat").count(), 1);
        assert!(!text.contains("hunter2"));
    }

    #[test]
    fn memory_never_takes_the_home_folder_as_the_root() {
        let above = tempfile::tempdir().unwrap();
        let home = above.path().join("home");
        let project = home.join("code/project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(home.join(".claude/.credentials.json"), "hunter2").unwrap();
        std::fs::write(home.join("CLAUDE.md"), "papaya").unwrap();
        let import = "kumquat @../../.claude/.credentials.json";
        std::fs::write(project.join("CLAUDE.md"), import).unwrap();
        for repository in [&home, &above.path().to_path_buf()] {
            std::fs::create_dir(repository.join(".git")).unwrap();
            let text = memory_in(&project, Some(&home));
            assert!(text.contains("kumquat"));
            assert!(!text.contains("hunter2"));
            assert!(!text.contains("papaya"));
            std::fs::remove_dir(repository.join(".git")).unwrap();
        }
        std::fs::write(home.join("CLAUDE.md"), "@.claude/.credentials.json").unwrap();
        for folder in [home.as_path(), above.path()] {
            assert_eq!(memory_in(folder, Some(&home)), "");
        }
    }

    #[test]
    fn memory_never_reads_the_home_claude_folder() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join(".claude");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("CLAUDE.md"), "hunter2").unwrap();
        assert_eq!(memory_in(&project, Some(home.path())), "");
    }

    #[test]
    fn memory_keeps_text_that_is_not_whole_utf8() {
        let project = tempfile::tempdir().unwrap();
        let mut long = "a".repeat(usize::try_from(MAX_MEMORY).unwrap() - 1);
        long.push('é');
        std::fs::write(project.path().join("CLAUDE.md"), long).unwrap();
        assert!(memory_in(project.path(), None).contains("aaaa"));
        std::fs::write(project.path().join("CLAUDE.md"), b"kumquat \xff").unwrap();
        assert!(memory_in(project.path(), None).contains("kumquat"));
    }

    #[test]
    fn monitor_is_asked_about() {
        let settings = settings(Path::new("helper"), Path::new("config"));
        let ask = settings["permissions"]["ask"].as_array().unwrap();
        assert!(ask.contains(&json!("Monitor")));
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
