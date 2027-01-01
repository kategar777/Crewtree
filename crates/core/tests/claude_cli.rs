//! Drives the real Claude Code CLI. Point `MULTIHARNESS_TEST_CLAUDE` at it and
//! run `tools/fake-anthropic.py`, so that no account or network is used.

use std::path::{Path, PathBuf};
use std::time::Duration;

use multiharness_core::agent::{
    Adapter, AgentEvent, Approvals, Finished, Run, RunRequest, StepKind, Totals,
};
use multiharness_core::claude::Claude;

fn adapter(home: &Path) -> Option<Claude> {
    let program = PathBuf::from(std::env::var_os("MULTIHARNESS_TEST_CLAUDE")?);
    let env = [
        ("HOME", home.to_str()?),
        ("ANTHROPIC_BASE_URL", "http://127.0.0.1:8399"),
        ("ANTHROPIC_API_KEY", "test-key"),
        ("NO_PROXY", "127.0.0.1"),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
    ];
    Some(Claude {
        program,
        helper: env!("CARGO_BIN_EXE_approval-helper").into(),
        env: env.map(|(k, v)| (k.to_owned(), v.to_owned())).into(),
    })
}

struct Seen {
    session: String,
    asked: Vec<String>,
    steps: Vec<(StepKind, bool)>,
    text: String,
    finished: Finished,
}

async fn collect(run: &mut Run, allow: bool) -> Seen {
    let (mut session, mut asked, mut steps, mut text) =
        (String::new(), Vec::new(), Vec::new(), String::new());
    let mut kinds = std::collections::HashMap::new();
    let finished = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(event) = run.events.recv().await {
            match event {
                AgentEvent::Started { session_id, .. } => session = session_id,
                AgentEvent::TextDelta(delta) => text.push_str(&delta),
                AgentEvent::Approval(request) => {
                    asked.push(format!("{} {}", request.verb, request.subject));
                    request.reply.send(allow).unwrap();
                }
                AgentEvent::StepStarted { id, kind, .. } => {
                    kinds.insert(id, kind);
                }
                AgentEvent::StepDone { id, ok, .. } => steps.push((kinds[&id], ok)),
                AgentEvent::Finished(finished) => return finished,
                _ => {}
            }
        }
        panic!("The run ended without a result");
    })
    .await
    .expect("The run took too long");
    Seen {
        session,
        asked,
        steps,
        text,
        finished,
    }
}

fn request(folder: &Path, approvals: Approvals, session: Option<&str>) -> RunRequest {
    RunRequest {
        cwd: folder.to_owned(),
        prompt: "Create the file".to_owned(),
        session_id: session.map(str::to_owned),
        approvals,
        model: None,
    }
}

#[tokio::test]
async fn approvals_resume_and_usage() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let Some(claude) = adapter(home.path()) else {
        eprintln!("skipped: MULTIHARNESS_TEST_CLAUDE is not set");
        return;
    };
    let made = project.path().join("made-by-agent.txt");

    let run = claude.start(request(project.path(), Approvals::AskFirst, None));
    let refused = collect(&mut run.unwrap(), false).await;
    assert_eq!(refused.asked, ["Run touch made-by-agent.txt && echo hi"]);
    assert_eq!(refused.steps, [(StepKind::Command, false)]);
    assert!(!made.exists());

    let run = claude.start(request(
        project.path(),
        Approvals::AskFirst,
        Some(&refused.session),
    ));
    let allowed = collect(&mut run.unwrap(), true).await;
    assert!(allowed.finished.ok, "{}", allowed.finished.error);
    assert_eq!(allowed.session, refused.session);
    assert_eq!(allowed.steps, [(StepKind::Command, true)]);
    assert!(allowed.text.contains("Done"));
    assert!(made.exists());

    let first: Totals = refused.finished.usage.unwrap();
    let second = allowed.finished.usage.unwrap();
    assert!(first.output > 0 && second.output > 0);
}

#[tokio::test]
async fn always_deny_never_asks() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let Some(claude) = adapter(home.path()) else {
        return;
    };
    let run = claude.start(request(project.path(), Approvals::AlwaysDeny, None));
    let seen = collect(&mut run.unwrap(), true).await;
    assert!(seen.asked.is_empty());
    assert!(!project.path().join("made-by-agent.txt").exists());
}

#[tokio::test]
async fn cancel_ends_the_run() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let Some(claude) = adapter(home.path()) else {
        return;
    };
    let mut slow = request(project.path(), Approvals::AskFirst, None);
    slow.prompt = "slow".to_owned();
    let run = claude.start(slow).unwrap();
    let cancel = run.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        cancel.cancel();
    });
    let seen = collect(&mut { run }, true).await;
    assert_eq!(seen.finished.error, "Cancelled");
}

#[tokio::test]
async fn a_second_message_goes_to_the_same_process() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let Some(claude) = adapter(home.path()) else {
        return;
    };
    // Started with nothing to say, as the window does ahead of time.
    let mut start = request(project.path(), Approvals::AskFirst, None);
    start.prompt = String::new();
    let mut run = claude.start(start).unwrap();
    run.prompts.send("Create the file".to_owned()).unwrap();
    let first = collect(&mut run, false).await;
    run.prompts.send("Create the file".to_owned()).unwrap();
    let second = collect(&mut run, true).await;
    assert!(second.finished.ok, "{}", second.finished.error);
    assert_eq!(second.session, first.session);
    // Each message reports its own share, not the process's running total.
    let used = |seen: &Seen| seen.finished.usage.unwrap().output;
    assert_eq!(used(&second), used(&first));
    assert!(project.path().join("made-by-agent.txt").exists());
}

#[tokio::test]
async fn full_access_never_asks_and_plan_changes_nothing() {
    for approvals in [Approvals::Plan, Approvals::FullAccess] {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let Some(claude) = adapter(home.path()) else {
            return;
        };
        let run = claude.start(request(project.path(), approvals, None));
        let seen = collect(&mut run.unwrap(), false).await;
        assert!(seen.asked.is_empty());
        let made = project.path().join("made-by-agent.txt").exists();
        assert_eq!(made, approvals == Approvals::FullAccess);
    }
}
