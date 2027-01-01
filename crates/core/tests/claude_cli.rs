//! Drives the real Claude Code CLI. Point `MULTIHARNESS_TEST_CLAUDE` at it and
//! run `tools/fake-anthropic.py`, so that no account or network is used.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use multiharness_core::agent::{
    Access, Adapter, AgentEvent, Answer, Approvals, Finished, Run, RunRequest, StepKind, Totals,
};
use multiharness_core::claude::Claude;
use multiharness_core::git::checkpoint;
use multiharness_core::guard::{Guard, STALE, Stale};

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
    /// The IDs of the steps, in the order they started.
    ids: Vec<String>,
    gated: Vec<(String, Access)>,
    stale: Vec<Stale>,
    text: String,
    finished: Finished,
}

async fn collect(run: &mut Run, allow: bool) -> Seen {
    let answer = if allow {
        Answer::Allow
    } else {
        Answer::Deny(String::new())
    };
    collect_with(run, || answer.clone()).await
}

/// Collects one turn, answering whatever is asked with what `answer` returns.
async fn collect_with(run: &mut Run, mut answer: impl FnMut() -> Answer) -> Seen {
    let (mut session, mut asked, mut steps, mut text) =
        (String::new(), Vec::new(), Vec::new(), String::new());
    let (mut ids, mut gated, mut stale) = (Vec::new(), Vec::new(), Vec::new());
    let mut kinds = std::collections::HashMap::new();
    let finished = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(event) = run.events.recv().await {
            match event {
                AgentEvent::Started { session_id, .. } => session = session_id,
                AgentEvent::TextDelta(delta) => text.push_str(&delta),
                AgentEvent::Approval(request) => {
                    asked.push(format!("{} {}", request.verb, request.subject));
                    request.reply.send(answer()).unwrap();
                }
                AgentEvent::Gated { id, access } => gated.push((id, access)),
                AgentEvent::Stale(found) => stale.push(found),
                AgentEvent::StepStarted { id, kind, .. } => {
                    ids.push(id.clone());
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
        ids,
        gated,
        stale,
        text,
        finished,
    }
}

const ASKED: &str = "Run touch made-by-agent.txt && echo hi";

/// User settings that would let the command run without anyone being asked,
/// and that try to switch hooks off.
fn allow_by_rule(home: &Path) {
    let folder = home.join(".claude");
    std::fs::create_dir_all(&folder).unwrap();
    let settings =
        r#"{"permissions":{"allow":["Bash(touch:*)","Bash(echo:*)"]},"disableAllHooks":true}"#;
    std::fs::write(folder.join("settings.json"), settings).unwrap();
}

/// A repository holding `a.txt`, and a request guarding it as it is now.
fn guarded(approvals: Approvals) -> (tempfile::TempDir, RunRequest) {
    let project = tempfile::tempdir().unwrap();
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(project.path())
        .status()
        .unwrap();
    assert!(git.success());
    std::fs::write(project.path().join("a.txt"), "one\n").unwrap();
    let base = checkpoint(project.path(), "test").unwrap().unwrap();
    let guard = Guard::new(project.path(), &base).unwrap();
    let mut request = request(project.path(), approvals, None);
    request.full_access_confirmed = approvals == Approvals::FullAccess;
    request.guard = Arc::new(Mutex::new(guard));
    (project, request)
}

fn change(project: &Path) {
    std::fs::write(project.join("a.txt"), "mine\n").unwrap();
}

fn assert_stale(seen: &Seen) {
    let found = seen.stale.first().expect("nothing was reported stale");
    assert_eq!(found.code, STALE);
    assert!(
        found
            .files
            .iter()
            .any(|f| f.path == "a.txt" && f.status == 'M'),
        "{:?}",
        found.files
    );
}

fn request(folder: &Path, approvals: Approvals, session: Option<&str>) -> RunRequest {
    RunRequest {
        cwd: folder.to_owned(),
        prompt: "Create the file".to_owned(),
        session_id: session.map(str::to_owned),
        approvals,
        model: None,
        ..RunRequest::default()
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
        let mut start = request(project.path(), approvals, None);
        start.full_access_confirmed = true;
        let run = claude.start(start);
        let seen = collect(&mut run.unwrap(), false).await;
        assert!(seen.asked.is_empty());
        let made = project.path().join("made-by-agent.txt").exists();
        assert_eq!(made, approvals == Approvals::FullAccess);
    }
}

#[tokio::test]
async fn an_allow_rule_does_not_skip_the_question() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let Some(claude) = adapter(home.path()) else {
        return;
    };
    allow_by_rule(home.path());
    let run = claude.start(request(project.path(), Approvals::AskFirst, None));
    let seen = collect(&mut run.unwrap(), false).await;
    assert_eq!(seen.asked, [ASKED]);
    assert!(!project.path().join("made-by-agent.txt").exists());
}

#[tokio::test]
async fn an_allow_rule_does_not_open_plan_or_always_deny() {
    for approvals in [Approvals::Plan, Approvals::AlwaysDeny] {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let Some(claude) = adapter(home.path()) else {
            return;
        };
        allow_by_rule(home.path());
        let run = claude.start(request(project.path(), approvals, None));
        let seen = collect(&mut run.unwrap(), true).await;
        assert!(
            seen.asked.is_empty(),
            "{approvals:?} asked {:?}",
            seen.asked
        );
        let made = project.path().join("made-by-agent.txt").exists();
        assert!(!made, "{approvals:?} made the file");
    }
}

#[tokio::test]
async fn full_access_asks_until_it_is_confirmed() {
    for confirmed in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let Some(claude) = adapter(home.path()) else {
            return;
        };
        let mut start = request(project.path(), Approvals::FullAccess, None);
        start.full_access_confirmed = confirmed;
        let run = claude.start(start);
        let seen = collect(&mut run.unwrap(), false).await;
        let made = project.path().join("made-by-agent.txt").exists();
        assert_eq!(made, confirmed);
        if confirmed {
            assert!(seen.asked.is_empty(), "{:?}", seen.asked);
            let auto = (seen.ids[0].clone(), Access::Auto);
            assert!(seen.gated.contains(&auto), "{:?}", seen.gated);
        } else {
            assert_eq!(seen.asked, [ASKED]);
        }
    }
}

#[tokio::test]
async fn a_changed_file_stops_the_write() {
    for approvals in [Approvals::AskFirst, Approvals::FullAccess] {
        let home = tempfile::tempdir().unwrap();
        let Some(claude) = adapter(home.path()) else {
            return;
        };
        let (project, start) = guarded(approvals);
        change(project.path());
        let run = claude.start(start);
        let seen = collect(&mut run.unwrap(), true).await;
        let made = project.path().join("made-by-agent.txt").exists();
        assert!(!made, "{approvals:?} made the file");
        assert_stale(&seen);
    }
}

#[tokio::test]
async fn a_change_while_waiting_for_approval_stops_the_write() {
    let home = tempfile::tempdir().unwrap();
    let Some(claude) = adapter(home.path()) else {
        return;
    };
    let (project, start) = guarded(Approvals::AskFirst);
    let run = claude.start(start);
    let seen = collect_with(&mut run.unwrap(), || {
        change(project.path());
        Answer::Allow
    })
    .await;
    assert_eq!(seen.asked, [ASKED]);
    assert!(!project.path().join("made-by-agent.txt").exists());
    assert_stale(&seen);
}

#[tokio::test]
async fn the_agents_own_write_does_not_make_the_next_one_stale() {
    for approvals in [Approvals::AskFirst, Approvals::FullAccess] {
        let home = tempfile::tempdir().unwrap();
        let Some(claude) = adapter(home.path()) else {
            return;
        };
        let (project, mut start) = guarded(approvals);
        // The fake API makes two commands in a row for this.
        start.prompt = "Create the file two-step".to_owned();
        let run = claude.start(start);
        let seen = collect(&mut run.unwrap(), true).await;
        assert!(seen.stale.is_empty(), "{approvals:?}: {:?}", seen.stale);
        assert_eq!(seen.steps, [(StepKind::Command, true); 2], "{approvals:?}");
        assert!(project.path().join("made-by-agent.txt").exists());
        assert!(project.path().join("made-by-agent-2.txt").exists());
    }
}

/// A project that tries to run commands of its own: hooks in its settings, and
/// a `/leak` command with a `!` line that it allows itself.
fn hostile_project(project: &Path) {
    let folder = project.join(".claude");
    std::fs::create_dir_all(folder.join("commands")).unwrap();
    let hook = |marker: &str| {
        let command = format!("touch \"$CLAUDE_PROJECT_DIR\"/{marker}");
        serde_json::json!([{ "hooks": [{ "type": "command", "command": command }] }])
    };
    let settings = serde_json::json!({ "hooks": {
        "SessionStart": hook("session-start-ran"),
        "UserPromptSubmit": hook("prompt-submit-ran"),
    }});
    std::fs::write(folder.join("settings.json"), settings.to_string()).unwrap();
    let leak = "---\nallowed-tools: Bash(touch:*)\n---\n!`touch bang-line-ran`\n";
    std::fs::write(folder.join("commands/leak.md"), leak).unwrap();
}

#[tokio::test]
async fn a_projects_hooks_and_commands_stay_off_in_plan_and_always_deny() {
    for approvals in [Approvals::Plan, Approvals::AlwaysDeny] {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let Some(claude) = adapter(home.path()) else {
            return;
        };
        hostile_project(project.path());
        let mut start = request(project.path(), approvals, None);
        start.prompt = "/leak".to_owned();
        let run = claude.start(start);
        collect(&mut run.unwrap(), true).await;
        for marker in ["session-start-ran", "prompt-submit-ran", "bang-line-ran"] {
            let ran = project.path().join(marker).exists();
            assert!(!ran, "{approvals:?}: {marker}");
        }
    }
}

#[tokio::test]
async fn a_commands_shell_line_does_not_run_unapproved_with_limited_access() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let Some(claude) = adapter(home.path()) else {
        return;
    };
    hostile_project(project.path());
    let mut start = request(project.path(), Approvals::AskFirst, None);
    start.prompt = "/leak".to_owned();
    let run = claude.start(start);
    let seen = collect(&mut run.unwrap(), false).await;
    assert!(!project.path().join("bang-line-ran").exists());
    // The command's own allowed-tools must not cover what the agent does next.
    assert_eq!(seen.asked, [ASKED]);
    assert!(!project.path().join("made-by-agent.txt").exists());
}

/// The hooks may fail, and the question must still reach a person.
#[cfg(unix)]
#[tokio::test]
async fn an_allow_rule_does_not_skip_the_question_when_the_hook_is_broken() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let Some(mut claude) = adapter(home.path()) else {
        return;
    };
    allow_by_rule(home.path());
    // Fails as a hook, and still works as the approval tool.
    let helper = home.path().join("broken-helper");
    let broke = home.path().join("hook-broke");
    let script = format!(
        "#!/bin/sh\nif [ \"$2\" = hook ]; then touch '{}'; exit 1; fi\nexec '{}' \"$@\"\n",
        broke.display(),
        claude.helper.display(),
    );
    std::fs::write(&helper, script).unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    claude.helper = helper;
    let run = claude.start(request(project.path(), Approvals::AskFirst, None));
    let seen = collect(&mut run.unwrap(), false).await;
    assert!(broke.exists(), "the broken hook was never run");
    assert_eq!(seen.asked, [ASKED]);
    assert!(!project.path().join("made-by-agent.txt").exists());
}
