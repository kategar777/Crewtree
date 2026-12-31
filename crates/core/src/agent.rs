//! What every agent CLI has in common.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc, oneshot};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    #[default]
    Claude,
    Codex,
    Antigravity,
}

impl AgentKind {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Antigravity];

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    /// The value stored in the database.
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }
}

/// How a CLI's own permission prompts are answered. None of these skip them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Approvals {
    /// Every prompt comes to the window.
    #[default]
    AskFirst,
    /// File edits in the project go through; everything else comes to the window.
    AllowEdits,
    /// Anything that would prompt is refused.
    AlwaysDeny,
}

impl Approvals {
    pub const ALL: [Self; 3] = [Self::AskFirst, Self::AllowEdits, Self::AlwaysDeny];

    pub fn name(self) -> &'static str {
        match self {
            Self::AskFirst => "Ask first",
            Self::AllowEdits => "Allow edits",
            Self::AlwaysDeny => "Always deny",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.name() == name)
    }
}

#[derive(Clone, Debug)]
pub struct RunRequest {
    pub cwd: PathBuf,
    pub prompt: String,
    /// The CLI's own session ID. Set it to continue an earlier chat.
    pub session_id: Option<String>,
    pub approvals: Approvals,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepKind {
    Command,
    Read,
    Edit,
    Search,
    Web,
    Browser,
    Agent,
    Other,
}

/// Token counts as the CLI reports them. `input` includes `cached`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub cost: Option<f64>,
}

impl Totals {
    /// This run's share of a running total.
    pub fn since(self, earlier: Self) -> Self {
        Self {
            input: self.input.saturating_sub(earlier.input),
            cached: self.cached.saturating_sub(earlier.cached),
            output: self.output.saturating_sub(earlier.output),
            cost: self
                .cost
                .map(|cost| (cost - earlier.cost.unwrap_or_default()).max(0.0)),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    pub ok: bool,
    /// Why the run failed. Empty when it didn't.
    pub error: String,
    /// Totals for the whole session, including earlier runs.
    /// `None` when the CLI reported nothing.
    pub session_totals: Option<Totals>,
}

#[derive(Debug)]
pub struct ApprovalRequest {
    /// "Run", "Edit" or "Use".
    pub verb: String,
    /// The command, file or tool name.
    pub subject: String,
    pub reply: oneshot::Sender<bool>,
}

#[derive(Debug)]
pub enum AgentEvent {
    Started {
        session_id: String,
        model: String,
    },
    /// A piece of the reply as it is written.
    TextDelta(String),
    /// The end of one block of the reply, with its full text.
    TextDone(String),
    StepStarted {
        id: String,
        kind: StepKind,
        label: String,
    },
    StepDone {
        id: String,
        ok: bool,
    },
    Approval(ApprovalRequest),
    Finished(Finished),
}

#[derive(Clone, Default)]
pub struct Cancel(Arc<Notify>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.notify_one();
    }

    pub async fn cancelled(&self) {
        self.0.notified().await;
    }
}

pub struct Run {
    pub events: mpsc::UnboundedReceiver<AgentEvent>,
    pub cancel: Cancel,
}

/// One agent CLI. Set `session_id` on the request to resume, and use the
/// returned `Run` to stream and cancel.
pub trait Adapter: Send + Sync {
    fn kind(&self) -> AgentKind;

    /// Starts the CLI. Call it inside a tokio runtime.
    fn start(&self, request: RunRequest) -> Result<Run>;
}
