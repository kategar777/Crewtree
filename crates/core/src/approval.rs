//! Brings a CLI's permission prompts into the window.
//!
//! Claude Code asks an MCP tool for permission. MultiHarness starts itself a
//! second time as that tool (`multiharness --approval-helper`). The helper passes
//! each question to the window over a loopback connection that needs a
//! one-time token, and answers "no" if the window can't be reached.

use std::io::{self, BufRead, BufReader, Write};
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

pub const HELPER_FLAG: &str = "--approval-helper";
pub const SERVER: &str = "multiharness";
pub const TOOL: &str = "approve";
const ADDRESS: &str = "MULTIHARNESS_APPROVAL_ADDRESS";
const TOKEN: &str = "MULTIHARNESS_APPROVAL_TOKEN";
const MAX_QUESTION: u64 = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Wire {
    token: String,
    tool: String,
    input: Value,
}

#[derive(Debug)]
pub struct Question {
    pub tool: String,
    pub input: Value,
    pub reply: oneshot::Sender<bool>,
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
        tool: wire.tool,
        input: wire.input,
        reply,
    };
    if questions.send(question).is_err() {
        return;
    }
    let allowed = answer.await.unwrap_or(false);
    let _ = write.write_all(format!("{allowed}\n").as_bytes()).await;
}

/// Runs the helper until the CLI closes it.
pub fn run_helper() -> Result<()> {
    let address = std::env::var(ADDRESS).context("The approval helper needs an address")?;
    let token = std::env::var(TOKEN).context("The approval helper needs a token")?;
    let ask = move |tool: String, input: Value| ask_window(&address, &token, tool, input);
    serve(io::stdin().lock(), io::stdout(), Arc::new(ask))
}

fn ask_window(address: &str, token: &str, tool: String, input: Value) -> Result<bool> {
    let mut stream = TcpStream::connect(address)?;
    let wire = Wire {
        token: token.to_owned(),
        tool,
        input,
    };
    writeln!(stream, "{}", serde_json::to_string(&wire)?)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    Ok(line.trim() == "true")
}

type Ask = dyn Fn(String, Value) -> Result<bool> + Send + Sync;

fn serve(input: impl BufRead, output: impl Write + Send + 'static, ask: Arc<Ask>) -> Result<()> {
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
    let tool = arguments["tool_name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let input = arguments["input"].clone();
    match ask(tool, input.clone()) {
        Ok(true) => json!({ "behavior": "allow", "updatedInput": input }),
        Ok(false) => json!({ "behavior": "deny", "message": "The user said no to this." }),
        Err(_) => json!({
            "behavior": "deny",
            "message": "MultiHarness's window could not be reached to ask.",
        }),
    }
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

    #[test]
    fn an_unreachable_window_means_no() {
        let call = json!({ "tool_name": "Bash", "input": { "command": "ls" } });
        let answer = decide(&call, &|_, _| anyhow::bail!("closed"));
        assert_eq!(answer["behavior"], "deny");
    }

    #[test]
    fn allowing_passes_the_input_back_unchanged() {
        let call = json!({ "tool_name": "Bash", "input": { "command": "ls" } });
        let answer = decide(&call, &|_, _| Ok(true));
        assert_eq!(answer["behavior"], "allow");
        assert_eq!(answer["updatedInput"], call["input"]);
    }

    #[tokio::test]
    async fn the_window_answers_only_with_the_token() {
        let (send, mut questions) = mpsc::unbounded_channel();
        let broker = Broker::start(send).await.unwrap();
        let (address, token) = (broker.address.clone(), broker.token.clone());

        let wrong = address.clone();
        let refused = tokio::task::spawn_blocking(move || {
            ask_window(&wrong, "guess", "Bash".into(), json!({}))
        });
        assert!(!refused.await.unwrap().unwrap_or(false));
        assert!(questions.try_recv().is_err());

        let asked = tokio::task::spawn_blocking(move || {
            ask_window(&address, &token, "Bash".into(), json!({ "command": "ls" }))
        });
        let question = questions.recv().await.unwrap();
        assert_eq!(question.input["command"], "ls");
        question.reply.send(true).unwrap();
        assert!(asked.await.unwrap().unwrap());
    }

    #[tokio::test]
    async fn closing_the_window_refuses_what_is_waiting() {
        let (send, mut questions) = mpsc::unbounded_channel();
        let broker = Broker::start(send).await.unwrap();
        let (address, token) = (broker.address.clone(), broker.token.clone());
        let asked = tokio::task::spawn_blocking(move || {
            ask_window(&address, &token, "Bash".into(), json!({}))
        });
        let _question = questions.recv().await.unwrap();
        drop(broker);
        assert!(!asked.await.unwrap().unwrap_or(false));
    }
}
