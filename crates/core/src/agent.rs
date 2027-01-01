//! What every agent CLI has in common.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc, oneshot};

use crate::gate::SharedGuard;
use crate::guard::Stale;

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

/// What the CLI may do. No mode passes a CLI its skip-all-permissions flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Approvals {
    /// Limited access: every prompt comes to the window.
    #[default]
    AskFirst,
    /// Read and plan. Nothing is changed.
    Plan,
    /// Full access: the window answers yes to every prompt. Only the user
    /// can choose it.
    FullAccess,
    /// Anything that would prompt is refused. Used by Swarm Mode's workers.
    AlwaysDeny,
}

impl Approvals {
    /// The modes the user can pick, in the order the selector shows them.
    pub const ALL: [Self; 3] = [Self::Plan, Self::AskFirst, Self::FullAccess];

    pub fn name(self) -> &'static str {
        match self {
            Self::AskFirst => "Limited access",
            Self::Plan => "Plan",
            Self::FullAccess => "Full access",
            Self::AlwaysDeny => "Always deny",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.name() == name)
    }

    /// The answer to a prompt, when the user isn't the one to give it.
    pub fn answer(self) -> Option<bool> {
        match self {
            Self::AskFirst => None,
            Self::FullAccess => Some(true),
            Self::Plan | Self::AlwaysDeny => Some(false),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RunRequest {
    pub cwd: PathBuf,
    pub prompt: String,
    /// The CLI's own session ID. Set it to continue an earlier chat.
    pub session_id: Option<String>,
    pub approvals: Approvals,
    /// `None` for the CLI's own default.
    pub model: Option<String>,
    /// Set only once the user has confirmed Full access. Without it,
    /// `Approvals::FullAccess` asks like Limited access.
    pub full_access_confirmed: bool,
    /// Where writes are checked against the files the agent read. Empty
    /// means no check.
    pub guard: SharedGuard,
}

impl RunRequest {
    /// The mode that is enforced.
    pub fn mode(&self) -> Approvals {
        match self.approvals {
            Approvals::FullAccess if !self.full_access_confirmed => Approvals::AskFirst,
            mode => mode,
        }
    }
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
    pub fn plus(self, other: Self) -> Self {
        Self {
            input: self.input + other.input,
            cached: self.cached + other.cached,
            output: self.output + other.output,
            cost: match (self.cost, other.cost) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or_default() + b.unwrap_or_default()),
            },
        }
    }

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
    /// What this message used. `None` when the CLI reported nothing.
    pub usage: Option<Totals>,
}

/// What the user said to one approval request.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Allow,
    /// With what the user wants done instead; may be empty.
    Deny(String),
}

/// How one tool call got, or didn't get, to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    PendingApproval,
    Approved,
    Denied,
    /// Full access ran it without asking.
    Auto,
    /// Plan mode or a stale working tree stopped it.
    Blocked,
}

#[derive(Debug)]
pub struct ApprovalRequest {
    /// The CLI's ID for this call. The answer applies to it alone.
    pub id: String,
    /// "Run", "Edit" or "Use".
    pub verb: String,
    /// The command, file or tool name.
    pub subject: String,
    /// The exact parameters, or the change to be made.
    pub detail: String,
    pub reply: oneshot::Sender<Answer>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    pub hint: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    /// What `--model` takes.
    pub value: String,
    pub name: String,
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
        output: String,
    },
    /// The slash commands and models this installation offers.
    Catalog {
        commands: Vec<SlashCommand>,
        models: Vec<Model>,
    },
    /// A subagent or background command started. `id` is the step that began it.
    TaskStarted {
        id: String,
        label: String,
        /// The subagent's type; `None` for a command.
        agent: Option<String>,
        background: bool,
    },
    /// What a task is doing now.
    TaskNote {
        id: String,
        line: String,
    },
    TaskDone {
        id: String,
        ok: bool,
        summary: String,
    },
    Approval(ApprovalRequest),
    /// Recorded beside the step with the same ID.
    Gated {
        id: String,
        access: Access,
    },
    /// A write was stopped because the files changed.
    Stale(Stale),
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
    /// Sends the next message to the same process. Dropping it ends the run.
    pub prompts: mpsc::UnboundedSender<String>,
}

/// One agent CLI. Set `session_id` on the request to resume, and use the
/// returned `Run` to stream and cancel.
pub trait Adapter: Send + Sync {
    fn kind(&self) -> AgentKind;

    /// Starts the CLI. Call it inside a tokio runtime.
    fn start(&self, request: RunRequest) -> Result<Run>;
}
