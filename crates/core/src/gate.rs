//! The one place that says whether a tool call may run. Every adapter asks it,
//! so the modes and the stale check don't depend on what a model was told.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Result, anyhow};

use tokio::sync::{mpsc, oneshot};

use crate::agent::{Access, AgentEvent, Answer, ApprovalRequest, Approvals, RunRequest};
use crate::guard::{Guard, STALE, Stale};

/// Shared with the window, which sets the base before each message.
pub type SharedGuard = Arc<Mutex<Option<Guard>>>;

/// What a tool call can touch.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Read,
    /// Writes to these files only.
    Files(Vec<PathBuf>),
    /// Could change anything.
    Command,
    /// Reaches outside the machine, not the project's files.
    Outside,
}

#[derive(Clone, Debug)]
pub struct Call {
    pub id: String,
    pub verb: String,
    pub subject: String,
    pub detail: String,
    pub effect: Effect,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// No opinion: the CLI's own rules decide.
    Pass,
    Allow,
    Deny(String),
}

/// A call that was allowed to change something and hasn't finished.
struct Running {
    id: String,
    effect: Effect,
    subject: String,
    detail: String,
}

impl Running {
    /// The very call that was allowed, not just one sharing its ID.
    fn is(&self, call: &Call) -> bool {
        !call.id.is_empty()
            && self.id == call.id
            && self.effect == call.effect
            && self.subject == call.subject
            && self.detail == call.detail
    }
}

/// Guards one CLI process's tool calls.
pub struct Gate {
    mode: Approvals,
    guard: SharedGuard,
    running: Mutex<Vec<Running>>,
}

const READ_ONLY: &str = "MultiHarness is read-only right now (Plan mode), so this was not run. \
    Only read, and reply with a plan instead.";

impl Gate {
    pub fn new(request: &RunRequest) -> Arc<Self> {
        Arc::new(Self {
            mode: request.mode(),
            guard: request.guard.clone(),
            running: Mutex::new(Vec::new()),
        })
    }

    /// `prompted` means the CLI itself is asking, so a read needs an answer too.
    pub async fn decide(
        self: &Arc<Self>,
        call: Call,
        events: &mpsc::UnboundedSender<AgentEvent>,
        prompted: bool,
    ) -> Verdict {
        if self.running().iter().any(|running| running.is(&call)) {
            return Verdict::Allow;
        }
        let read = call.effect == Effect::Read;
        if read && !prompted {
            return Verdict::Pass;
        }
        if matches!(self.mode, Approvals::Plan | Approvals::AlwaysDeny) {
            // `Read` is local only; anything on the network is `Outside`.
            if read {
                return Verdict::Allow;
            }
            gated(events, &call.id, Access::Blocked);
            return Verdict::Deny(READ_ONLY.to_owned());
        }
        let writes = matches!(call.effect, Effect::Files(_) | Effect::Command);
        if writes && let Some(denied) = self.refuse_if_stale(&call.id, events).await {
            return denied;
        }
        let access = if self.mode == Approvals::FullAccess {
            Access::Auto
        } else {
            if let Some(denied) = ask(&call, events).await {
                return denied;
            }
            // The files may have moved while the user was deciding.
            if writes && let Some(denied) = self.refuse_if_stale(&call.id, events).await {
                return denied;
            }
            Access::Approved
        };
        if !read {
            gated(events, &call.id, access);
            self.running().push(Running {
                id: call.id,
                effect: call.effect,
                subject: call.subject,
                detail: call.detail,
            });
        } else {
            gated(events, &call.id, access);
        }
        Verdict::Allow
    }

    /// The call has run, whether or not it worked.
    pub async fn done(self: &Arc<Self>, id: &str) {
        let (gate, id) = (self.clone(), id.to_owned());
        // If taking in the changes fails, the next check calls them stale.
        let _ = tokio::task::spawn_blocking(move || gate.settle(&id)).await;
    }

    /// Nothing is still running once the turn is over.
    pub async fn finish_turn(self: &Arc<Self>) {
        let ids: Vec<String> = self
            .running()
            .iter()
            .map(|running| running.id.clone())
            .collect();
        for id in ids {
            self.done(&id).await;
        }
    }

    fn running(&self) -> MutexGuard<'_, Vec<Running>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Forgets the calls under `id` and takes in what they changed. The guard
    /// is held throughout, so no check can fall between the two.
    fn settle(&self, id: &str) -> Result<()> {
        let mut guard = self.guard.lock().unwrap_or_else(PoisonError::into_inner);
        let ended: Vec<Running> = self.running().extract_if(.., |r| r.id == id).collect();
        match guard.as_mut() {
            Some(guard) => take_in(guard, &ended),
            None => Ok(()),
        }
    }

    /// Takes in the agent's still-running work, then looks for other changes.
    fn check(&self) -> Result<Option<Stale>> {
        let mut guard = self.guard.lock().map_err(|_| anyhow!("the check broke"))?;
        let Some(guard) = guard.as_mut() else {
            return Ok(None);
        };
        take_in(guard, &self.running())?;
        guard.check()
    }

    /// The refusal, if the files changed or that can't be ruled out.
    async fn refuse_if_stale(
        self: &Arc<Self>,
        id: &str,
        events: &mpsc::UnboundedSender<AgentEvent>,
    ) -> Option<Verdict> {
        let gate = self.clone();
        let checked = tokio::task::spawn_blocking(move || gate.check()).await;
        let reason = match checked.map_err(anyhow::Error::from).and_then(|done| done) {
            Ok(None) => return None,
            Ok(Some(stale)) => {
                let json = serde_json::to_string(&stale).unwrap_or_default();
                let _ = events.send(AgentEvent::Stale(stale));
                format!(
                    "{STALE}: {json}\nThese files changed after they were analysed, so this was \
                     not run. Do not retry or work around it. Tell the user what changed and stop."
                )
            }
            Err(error) => format!(
                "MultiHarness could not check whether the files changed, so this was not run: \
                 {error:#}"
            ),
        };
        gated(events, id, Access::Blocked);
        Some(Verdict::Deny(reason))
    }
}

/// Adopts what these calls changed: everything if one of them is a command.
fn take_in(guard: &mut Guard, calls: &[Running]) -> Result<()> {
    if calls.iter().any(|call| call.effect == Effect::Command) {
        return guard.adopt(None);
    }
    let files: Vec<PathBuf> = calls
        .iter()
        .filter_map(|call| match &call.effect {
            Effect::Files(files) => Some(files),
            _ => None,
        })
        .flatten()
        .cloned()
        .collect();
    if files.is_empty() {
        return Ok(());
    }
    guard.adopt(Some(&files))
}

fn gated(events: &mpsc::UnboundedSender<AgentEvent>, id: &str, access: Access) {
    let id = id.to_owned();
    let _ = events.send(AgentEvent::Gated { id, access });
}

/// Waits for the user. `None` means yes; a dropped request means no.
async fn ask(call: &Call, events: &mpsc::UnboundedSender<AgentEvent>) -> Option<Verdict> {
    let (reply, answer) = oneshot::channel();
    gated(events, &call.id, Access::PendingApproval);
    let _ = events.send(AgentEvent::Approval(ApprovalRequest {
        id: call.id.clone(),
        verb: call.verb.clone(),
        subject: call.subject.clone(),
        detail: call.detail.clone(),
        reply,
    }));
    let feedback = match answer.await {
        Ok(Answer::Allow) => return None,
        Ok(Answer::Deny(feedback)) => feedback,
        Err(_) => String::new(),
    };
    gated(events, &call.id, Access::Denied);
    let mut reason = "The user said no to this.".to_owned();
    if !feedback.is_empty() {
        reason = format!("{reason} They said: {feedback}");
    }
    Some(Verdict::Deny(reason))
}

/// What the model is told about the mode it runs in.
pub fn instructions(mode: Approvals) -> &'static str {
    match mode {
        Approvals::Plan => {
            "You are in Plan mode: only read. Do not change files, run commands or reach outside \
             services. MultiHarness saves your reply as a Markdown plan file, so answer with the \
             full plan in Markdown (numbered steps, files to change). Do not write any file \
             yourself."
        }
        Approvals::AlwaysDeny => {
            "You may only read. Do not change files, run commands or reach outside services."
        }
        Approvals::AskFirst => {
            "Every write, command or outside call waits for the user's approval. If refused, follow \
             their feedback. On STALE_WORKING_TREE, stop and tell the user."
        }
        Approvals::FullAccess => {
            "You have full access: calls run without asking and are logged. On STALE_WORKING_TREE, \
             stop and tell the user."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::checkpoint;
    use std::fs;
    use std::path::Path;

    struct Setup {
        folder: tempfile::TempDir,
        gate: Arc<Gate>,
        events: mpsc::UnboundedSender<AgentEvent>,
        seen: mpsc::UnboundedReceiver<AgentEvent>,
    }

    fn setup(approvals: Approvals, confirmed: bool) -> Setup {
        let folder = tempfile::tempdir().unwrap();
        let git = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(folder.path())
            .status()
            .unwrap();
        assert!(git.success());
        fs::write(folder.path().join("a.txt"), "one\n").unwrap();
        let base = checkpoint(folder.path(), "test").unwrap().unwrap();
        let guard = Guard::new(folder.path(), &base).unwrap();
        let request = RunRequest {
            cwd: folder.path().to_owned(),
            approvals,
            full_access_confirmed: confirmed,
            guard: Arc::new(Mutex::new(guard)),
            ..RunRequest::default()
        };
        let (events, seen) = mpsc::unbounded_channel();
        Setup {
            gate: Gate::new(&request),
            folder,
            events,
            seen,
        }
    }

    fn call(id: &str, effect: Effect) -> Call {
        Call {
            id: id.to_owned(),
            verb: "Run".to_owned(),
            subject: id.to_owned(),
            detail: String::new(),
            effect,
        }
    }

    fn write(path: &Path, id: &str) -> Call {
        call(id, Effect::Files(vec![path.join("a.txt")]))
    }

    /// Decides while answering whatever is asked with `answer`, after `first`.
    async fn answered(
        setup: &mut Setup,
        call: Call,
        answer: Answer,
        first: impl FnOnce(),
    ) -> Verdict {
        let (gate, events, id) = (setup.gate.clone(), setup.events.clone(), call.id.clone());
        let deciding = tokio::spawn(async move { gate.decide(call, &events, false).await });
        loop {
            let wait = std::time::Duration::from_secs(30);
            let event = tokio::time::timeout(wait, setup.seen.recv()).await;
            if let AgentEvent::Approval(ask) = event.expect("nothing was asked").unwrap() {
                assert_eq!(ask.id, id);
                first();
                ask.reply.send(answer).unwrap();
                return deciding.await.unwrap();
            }
        }
    }

    fn drain(setup: &mut Setup) -> Vec<AgentEvent> {
        std::iter::from_fn(|| setup.seen.try_recv().ok()).collect()
    }

    fn reason(verdict: Verdict) -> String {
        match verdict {
            Verdict::Deny(reason) => reason,
            other => panic!("allowed: {other:?}"),
        }
    }

    #[tokio::test]
    async fn plan_refuses_every_change_and_leaves_reading_alone() {
        for mode in [Approvals::Plan, Approvals::AlwaysDeny] {
            let mut s = setup(mode, true);
            let read = s.gate.decide(call("r", Effect::Read), &s.events, false);
            assert_eq!(read.await, Verdict::Pass);
            for effect in [Effect::Command, Effect::Outside, Effect::Files(Vec::new())] {
                let verdict = s.gate.decide(call("w", effect), &s.events, false).await;
                assert!(reason(verdict).contains("read-only"));
            }
            let asked = drain(&mut s)
                .into_iter()
                .any(|e| matches!(e, AgentEvent::Approval(_)));
            assert!(!asked);
        }
    }

    #[tokio::test]
    async fn limited_runs_a_call_only_when_it_is_approved() {
        let mut s = setup(Approvals::AskFirst, false);
        let yes = answered(&mut s, call("one", Effect::Command), Answer::Allow, || {}).await;
        assert_eq!(yes, Verdict::Allow);
        let answer = Answer::Deny("use cargo instead".to_owned());
        let no = answered(&mut s, call("two", Effect::Outside), answer, || {}).await;
        assert!(reason(no).contains("use cargo instead"));
    }

    #[tokio::test]
    async fn a_change_while_waiting_for_approval_blocks_the_write() {
        let mut s = setup(Approvals::AskFirst, false);
        let root = s.folder.path().to_owned();
        let edit = write(&root, "one");
        let verdict = answered(&mut s, edit, Answer::Allow, || {
            fs::write(root.join("a.txt"), "mine\n").unwrap();
        })
        .await;
        let reason = reason(verdict);
        assert!(reason.contains("STALE_WORKING_TREE") && reason.contains("a.txt"));
        let stale = drain(&mut s)
            .into_iter()
            .find_map(|e| match e {
                AgentEvent::Stale(stale) => Some(stale),
                _ => None,
            })
            .unwrap();
        assert_eq!(stale.files[0].path, "a.txt");
    }

    #[tokio::test]
    async fn a_stale_tree_is_blocked_before_anything_is_asked() {
        for (mode, confirmed) in [(Approvals::AskFirst, false), (Approvals::FullAccess, true)] {
            let mut s = setup(mode, confirmed);
            fs::write(s.folder.path().join("a.txt"), "mine\n").unwrap();
            let edit = write(s.folder.path(), "one");
            let verdict = s.gate.decide(edit, &s.events, false).await;
            assert!(reason(verdict).contains("STALE_WORKING_TREE"));
            let asked = drain(&mut s)
                .into_iter()
                .any(|e| matches!(e, AgentEvent::Approval(_)));
            assert!(!asked);
        }
    }

    #[tokio::test]
    async fn full_access_asks_until_it_is_confirmed() {
        let mut s = setup(Approvals::FullAccess, false);
        let answer = Answer::Deny(String::new());
        let verdict = answered(&mut s, call("one", Effect::Command), answer, || {}).await;
        assert!(matches!(verdict, Verdict::Deny(_)));

        let mut s = setup(Approvals::FullAccess, true);
        let verdict = s
            .gate
            .decide(call("two", Effect::Command), &s.events, false);
        assert_eq!(verdict.await, Verdict::Allow);
        assert!(matches!(
            &drain(&mut s)[..],
            [AgentEvent::Gated { id, access: Access::Auto }] if id == "two"
        ));
    }

    #[tokio::test]
    async fn the_agents_own_writes_are_not_stale() {
        let s = setup(Approvals::FullAccess, true);
        let a = s.folder.path().join("a.txt");
        for id in ["one", "two"] {
            let edit = write(s.folder.path(), id);
            assert_eq!(s.gate.decide(edit, &s.events, false).await, Verdict::Allow);
            fs::write(&a, format!("{id}\n")).unwrap();
            s.gate.done(id).await;
        }
        let run = s
            .gate
            .decide(call("three", Effect::Command), &s.events, false);
        assert_eq!(run.await, Verdict::Allow);
    }

    #[tokio::test]
    async fn calls_running_side_by_side_do_not_block_each_other() {
        let s = setup(Approvals::FullAccess, true);
        let first = s
            .gate
            .decide(call("one", Effect::Command), &s.events, false);
        assert_eq!(first.await, Verdict::Allow);
        // The first command is still running and has written something.
        fs::write(s.folder.path().join("built.txt"), "x\n").unwrap();
        let second = s
            .gate
            .decide(call("two", Effect::Command), &s.events, false);
        assert_eq!(second.await, Verdict::Allow);
    }

    #[tokio::test]
    async fn an_approved_id_is_not_asked_about_twice() {
        let mut s = setup(Approvals::AskFirst, false);
        let yes = answered(&mut s, call("one", Effect::Command), Answer::Allow, || {}).await;
        assert_eq!(yes, Verdict::Allow);
        let again = s.gate.decide(call("one", Effect::Command), &s.events, true);
        assert_eq!(again.await, Verdict::Allow);
    }

    #[tokio::test]
    async fn finishing_a_turn_takes_in_what_was_still_running() {
        let s = setup(Approvals::FullAccess, true);
        let first = s
            .gate
            .decide(call("one", Effect::Command), &s.events, false);
        assert_eq!(first.await, Verdict::Allow);
        fs::write(s.folder.path().join("built.txt"), "x\n").unwrap();
        s.gate.finish_turn().await;
        assert!(s.gate.running().is_empty());
        let edit = write(s.folder.path(), "two");
        assert_eq!(s.gate.decide(edit, &s.events, false).await, Verdict::Allow);
    }

    #[test]
    fn every_mode_is_told_how_to_behave() {
        assert!(instructions(Approvals::Plan).contains("Markdown plan file"));
        assert!(instructions(Approvals::AlwaysDeny).contains("only read"));
        for mode in [Approvals::AskFirst, Approvals::FullAccess] {
            assert!(instructions(mode).contains(STALE));
        }
    }

    #[tokio::test]
    async fn a_different_call_under_a_running_id_is_asked_about() {
        let mut s = setup(Approvals::AskFirst, false);
        let yes = answered(&mut s, call("one", Effect::Command), Answer::Allow, || {}).await;
        assert_eq!(yes, Verdict::Allow);
        let mut other = call("one", Effect::Command);
        other.subject = "curl example.com".to_owned();
        let answer = Answer::Deny(String::new());
        let no = answered(&mut s, other, answer, || {}).await;
        assert!(matches!(no, Verdict::Deny(_)));
    }

    #[tokio::test]
    async fn a_call_without_an_id_is_always_asked_about() {
        let mut s = setup(Approvals::AskFirst, false);
        for _ in 0..2 {
            let run = call("", Effect::Command);
            let yes = answered(&mut s, run, Answer::Allow, || {}).await;
            assert_eq!(yes, Verdict::Allow);
        }
    }

    #[tokio::test]
    async fn plan_answers_yes_to_a_prompted_local_read_only() {
        for mode in [Approvals::Plan, Approvals::AlwaysDeny] {
            let mut s = setup(mode, true);
            let read = s.gate.decide(call("r", Effect::Read), &s.events, true);
            assert_eq!(read.await, Verdict::Allow);
            let web = s.gate.decide(call("w", Effect::Outside), &s.events, true);
            assert!(matches!(web.await, Verdict::Deny(_)));
            let asked = drain(&mut s)
                .into_iter()
                .any(|e| matches!(e, AgentEvent::Approval(_)));
            assert!(!asked);
        }
    }
}
