//! Brings a CLI's permission prompts and tool hooks into the window.
//!
//! Claude Code asks an MCP tool for permission. MultiHarness starts itself a
//! second time as that tool (`multiharness --approval-helper`). The helper passes
//! each question to the window over a loopback connection that needs a
//! one-time token, and answers "no" if the window can't be reached.
//!
//! The same program is also Claude Code's tool hook (`--approval-helper hook
//! <mcp config>`), which sees the calls that allow-rules keep from the tool.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::gate::Verdict;

pub const HELPER_FLAG: &str = "--approval-helper";
pub const SERVER: &str = "multiharness";
pub const TOOL: &str = "approve";
const ADDRESS: &str = "MULTIHARNESS_APPROVAL_ADDRESS";
const TOKEN: &str = "MULTIHARNESS_APPROVAL_TOKEN";
const MAX_QUESTION: u64 = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Wire {
    token: String,
    kind: Kind,
    tool: String,
    input: Value,
    id: String,
}

/// Why the CLI is calling.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    /// The CLI's own permission prompt.
    Prompt,
    /// A hook, before a tool runs.
    Before,
    /// A hook, after a tool ran.
    After,
}

#[derive(Debug)]
pub struct Question {
    pub kind: Kind,
    pub tool: String,
    pub input: Value,
    /// The CLI's `tool_use_id`, or empty if it isn't known.
    pub id: String,
    pub reply: oneshot::Sender<Verdict>,
}

/// The window's end. Dropping it refuses anything still waiting.
pub struct Broker {
    address: String,
    token: String,
    task: JoinHandle<()>,
}

impl Broker {
    pub async fn start(questions: mpsc::UnboundedSender<Question>) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let address = listener.local_addr()?.to_string();
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let expected = token.clone();
        let task = tokio::spawn(async move {
            // Owned here, so that dropping the broker ends every open question.
            let mut open = tokio::task::JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                while open.try_join_next().is_some() {}
                open.spawn(answer(stream, expected.clone(), questions.clone()));
            }
        });
        Ok(Self {
            address,
            token,
            task,
        })
    }

    /// The MCP configuration that makes a CLI start the helper.
    pub fn mcp_config(&self, helper: &Path) -> Value {
        json!({ "mcpServers": { SERVER: {
            "type": "stdio",
            "command": helper,
            "args": [HELPER_FLAG],
            "env": { ADDRESS: self.address, TOKEN: self.token },
        }}})
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn answer(
    stream: tokio::net::TcpStream,
    token: String,
    questions: mpsc::UnboundedSender<Question>,
) {
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    let mut read = tokio::io::BufReader::new(read.take(MAX_QUESTION));
    if read.read_line(&mut line).await.is_err() {
        return;
    }
    let Ok(wire) = serde_json::from_str::<Wire>(&line) else {
        return;
    };
    if wire.token != token {
        return;
    }
    let (reply, answer) = oneshot::channel();
    let question = Question {
        kind: wire.kind,
        tool: wire.tool,
        input: wire.input,
        id: wire.id,
        reply,
    };
    if questions.send(question).is_err() {
        return;
    }
    let verdict = answer
        .await
        .unwrap_or_else(|_| Verdict::Deny("MultiHarness stopped waiting.".to_owned()));
    let line = format!("{}\n", encode(&verdict));
    let _ = write.write_all(line.as_bytes()).await;
}

fn encode(verdict: &Verdict) -> Value {
    let (decision, reason) = match verdict {
        Verdict::Pass => ("pass", ""),
        Verdict::Allow => ("allow", ""),
        Verdict::Deny(reason) => ("deny", reason.as_str()),
    };
    json!({ "decision": decision, "reason": reason })
}

/// Anything but a clear answer is an error, which callers treat as "no".
fn decode(line: &str) -> Result<Verdict> {
    let value: Value = serde_json::from_str(line).context("No answer from the window")?;
    match value["decision"].as_str() {
        Some("pass") => Ok(Verdict::Pass),
        Some("allow") => Ok(Verdict::Allow),
        Some("deny") => Ok(Verdict::Deny(
            value["reason"].as_str().unwrap_or_default().to_owned(),
        )),
        _ => anyhow::bail!("The window's answer made no sense"),
    }
}

/// Runs the helper until the CLI closes it. With `hook <mcp config>` after the
/// flag it handles one hook call instead.
pub fn run_helper() -> Result<()> {
    let mut args = std::env::args_os().skip_while(|arg| arg != HELPER_FLAG);
    args.next();
    if args.next().is_some_and(|arg| arg == "hook") {
        run_hook(args.next().as_deref().map(Path::new));
        return Ok(());
    }
    let address = std::env::var(ADDRESS).context("The approval helper needs an address")?;
    let token = std::env::var(TOKEN).context("The approval helper needs a token")?;
    let ask = move |question: Asked| ask_window(&address, &token, question);
    serve(io::stdin().lock(), io::stdout(), Arc::new(ask))
}

/// Fails closed: only exit code 2 makes the CLI block the call.
fn run_hook(config: Option<&Path>) {
    let result = std::panic::catch_unwind(|| -> Result<()> {
        let config = config.context("The hook needs the MCP configuration")?;
        let (address, token) = credentials(&std::fs::read_to_string(config)?)?;
        let mut input = String::new();
        io::stdin().read_to_string(&mut input)?;
        let output = hook(&input, &|question| ask_window(&address, &token, question))?;
        if let Some(output) = output {
            let mut stdout = io::stdout();
            writeln!(stdout, "{output}")?;
            stdout.flush()?;
        }
        Ok(())
    });
    let error = match result {
        Ok(Ok(())) => return,
        Ok(Err(error)) => format!("{error:#}"),
        Err(_) => "the hook crashed".to_owned(),
    };
    let _ = writeln!(io::stderr(), "MultiHarness blocked this: {error}");
    std::process::exit(2);
}

/// The window's address and token, from the MCP configuration.
fn credentials(config: &str) -> Result<(String, String)> {
    let config: Value = serde_json::from_str(config)?;
    let env = &config["mcpServers"][SERVER]["env"];
    let get = |key: &str| {
        env[key]
            .as_str()
            .map(str::to_owned)
            .with_context(|| format!("The MCP configuration has no {key}"))
    };
    Ok((get(ADDRESS)?, get(TOKEN)?))
}

/// What to print for one hook call, if anything.
fn hook(input: &str, ask: &Ask) -> Result<Option<Value>> {
    let call: Value = serde_json::from_str(input).context("The hook input isn't JSON")?;
    let kind = match call["hook_event_name"].as_str() {
        Some("PreToolUse") => Kind::Before,
        Some("PostToolUse" | "PostToolUseFailure") => Kind::After,
        _ => anyhow::bail!("Unknown hook event"),
    };
    let verdict = ask(Asked {
        kind,
        tool: call["tool_name"]
            .as_str()
            .context("The hook input names no tool")?
            .to_owned(),
        // After a call only the ID matters, so its input isn't sent again.
        input: match kind {
            Kind::After => Value::Null,
            _ => call["tool_input"].clone(),
        },
        id: call["tool_use_id"].as_str().unwrap_or_default().to_owned(),
    })?;
    if kind == Kind::After {
        return Ok(None);
    }
    let (decision, reason) = match verdict {
        Verdict::Pass => return Ok(None),
        Verdict::Allow => ("allow", String::new()),
        Verdict::Deny(reason) => ("deny", reason),
    };
    Ok(Some(json!({ "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": decision,
        "permissionDecisionReason": reason,
    }})))
}

/// A question on its way to the window.
struct Asked {
    kind: Kind,
    tool: String,
    input: Value,
    id: String,
}

fn ask_window(address: &str, token: &str, question: Asked) -> Result<Verdict> {
    let mut stream = TcpStream::connect(address)?;
    let wire = Wire {
        token: token.to_owned(),
        kind: question.kind,
        tool: question.tool,
        input: question.input,
        id: question.id,
    };
    writeln!(stream, "{}", serde_json::to_string(&wire)?)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    decode(&line)
}

type Ask<'a> = dyn Fn(Asked) -> Result<Verdict> + Send + Sync + 'a;

fn serve(
    input: impl BufRead,
    output: impl Write + Send + 'static,
    ask: Arc<Ask<'static>>,
) -> Result<()> {
    let output = Arc::new(Mutex::new(output));
    for line in input.lines() {
        let Ok(message) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        // Notifications have no ID and need no answer.
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        let method = message["method"].as_str().unwrap_or_default();
        if method == "tools/call" {
            let arguments = message["params"]["arguments"].clone();
            let (output, ask) = (output.clone(), ask.clone());
            // A thread each, because agents can ask about several tools at once.
            std::thread::spawn(move || {
                let text = decide(&arguments, &*ask).to_string();
                let result = json!({ "content": [{ "type": "text", "text": text }] });
                reply(
                    &output,
                    json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                );
            });
            continue;
        }
        let mut answer = match method {
            "initialize" => json!({ "result": {
                "protocolVersion": message["params"]["protocolVersion"],
                "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER, "version": env!("CARGO_PKG_VERSION") },
            }}),
            "tools/list" => json!({ "result": { "tools": [{
                "name": TOOL,
                "description": "Asks the person at the MultiHarness window to approve a tool call.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "tool_name": { "type": "string" }, "input": { "type": "object" } },
                    "required": ["tool_name", "input"],
                },
            }]}}),
            "ping" => json!({ "result": {} }),
            _ => json!({ "error": { "code": -32601, "message": "Method not found" } }),
        };
        answer["jsonrpc"] = json!("2.0");
        answer["id"] = id;
        reply(&output, answer);
    }
    Ok(())
}

fn decide(arguments: &Value, ask: &Ask) -> Value {
    let input = arguments["input"].clone();
    let verdict = ask(Asked {
        kind: Kind::Prompt,
        tool: arguments["tool_name"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        input: input.clone(),
        id: arguments["tool_use_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    });
    let message = match verdict {
        Ok(Verdict::Allow) => return json!({ "behavior": "allow", "updatedInput": input }),
        Ok(Verdict::Deny(reason)) if !reason.is_empty() => reason,
        Ok(_) => "The user said no to this.".to_owned(),
        Err(_) => "MultiHarness's window could not be reached to ask.".to_owned(),
    };
    json!({ "behavior": "deny", "message": message })
}

fn reply(output: &Mutex<impl Write>, message: Value) {
    if let Ok(mut output) = output.lock() {
        let _ = writeln!(output, "{message}");
        let _ = output.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(tool: &str, input: Value) -> Asked {
        Asked {
            kind: Kind::Before,
            tool: tool.to_owned(),
            input,
            id: "t1".to_owned(),
        }
    }

    fn event(name: &str) -> String {
        json!({ "hook_event_name": name, "tool_name": "Bash",
            "tool_input": { "command": "ls" }, "tool_use_id": "t1" })
        .to_string()
    }

    #[test]
    fn an_unreachable_window_means_no() {
        let call = json!({ "tool_name": "Bash", "input": { "command": "ls" } });
        let answer = decide(&call, &|_| anyhow::bail!("closed"));
        assert_eq!(answer["behavior"], "deny");
    }

    #[test]
    fn allowing_passes_the_input_back_unchanged() {
        let call = json!({ "tool_name": "Bash", "input": { "command": "ls" },
            "tool_use_id": "t1" });
        let answer = decide(&call, &|question| {
            assert_eq!(question.id, "t1");
            Ok(Verdict::Allow)
        });
        assert_eq!(answer["behavior"], "allow");
        assert_eq!(answer["updatedInput"], call["input"]);
        assert_eq!(decide(&call, &|_| Ok(Verdict::Pass))["behavior"], "deny");
    }

    #[test]
    fn the_hook_prints_the_decision() {
        let pre = event("PreToolUse");
        let deny = |_: Asked| Ok(Verdict::Deny("read-only".to_owned()));
        let output = hook(&pre, &deny).unwrap().unwrap();
        let output = &output["hookSpecificOutput"];
        assert_eq!(output["permissionDecision"], "deny");
        assert_eq!(output["permissionDecisionReason"], "read-only");
        let output = hook(&pre, &|_| Ok(Verdict::Allow)).unwrap().unwrap();
        assert_eq!(output["hookSpecificOutput"]["permissionDecision"], "allow");
        assert_eq!(hook(&pre, &|_| Ok(Verdict::Pass)).unwrap(), None);
        for name in ["PostToolUse", "PostToolUseFailure"] {
            let output = hook(&event(name), &|question| {
                assert_eq!(question.kind, Kind::After);
                Ok(Verdict::Pass)
            });
            assert_eq!(output.unwrap(), None);
        }
    }

    #[test]
    fn the_hook_fails_closed() {
        assert!(hook(&event("PreToolUse"), &|_| anyhow::bail!("closed")).is_err());
        assert!(hook("not json", &|_| Ok(Verdict::Allow)).is_err());
        assert!(hook(&event("Other"), &|_| Ok(Verdict::Allow)).is_err());
        assert!(decode("").is_err());
        assert!(decode("true").is_err());
        assert!(credentials("{}").is_err());
    }

    #[tokio::test]
    async fn the_window_answers_only_with_the_token() {
        let (send, mut questions) = mpsc::unbounded_channel();
        let broker = Broker::start(send).await.unwrap();
        let config = broker.mcp_config(Path::new("helper")).to_string();
        let (address, token) = credentials(&config).unwrap();

        let wrong = address.clone();
        let refused = tokio::task::spawn_blocking(move || {
            ask_window(&wrong, "guess", asked("Bash", json!({})))
        });
        assert!(refused.await.unwrap().is_err());
        assert!(questions.try_recv().is_err());

        let waiting = tokio::task::spawn_blocking(move || {
            ask_window(&address, &token, asked("Bash", json!({ "command": "ls" })))
        });
        let question = questions.recv().await.unwrap();
        assert_eq!(question.input["command"], "ls");
        assert_eq!((question.kind, question.id.as_str()), (Kind::Before, "t1"));
        question.reply.send(Verdict::Allow).unwrap();
        assert_eq!(waiting.await.unwrap().unwrap(), Verdict::Allow);
    }

    #[tokio::test]
    async fn closing_the_window_refuses_what_is_waiting() {
        let (send, mut questions) = mpsc::unbounded_channel();
        let broker = Broker::start(send).await.unwrap();
        let (address, token) = (broker.address.clone(), broker.token.clone());
        let waiting = tokio::task::spawn_blocking(move || {
            ask_window(&address, &token, asked("Bash", json!({})))
        });
        let _question = questions.recv().await.unwrap();
        drop(broker);
        assert!(!matches!(
            waiting.await.unwrap(),
            Ok(Verdict::Allow | Verdict::Pass)
        ));
    }
}
