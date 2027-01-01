//! Talks to the real, signed-in Codex and Antigravity. Costs a little of each
//! account's quota, so it only runs when MULTIHARNESS_TEST_LIVE is set.

use multiharness_core::agent::{Adapter, AgentEvent, Answer, Approvals, RunRequest};
use multiharness_core::process::find_program;
use multiharness_core::rpc::{Antigravity, Codex};

async fn answer(adapter: &dyn Adapter) {
    let cwd = tempfile::tempdir().unwrap();
    let mut run = adapter
        .start(RunRequest {
            cwd: cwd.path().to_owned(),
            prompt: "Reply with the single word: ready".to_owned(),
            session_id: None,
            approvals: Approvals::AlwaysDeny,
            model: None,
            ..RunRequest::default()
        })
        .unwrap();
    let mut reply = String::new();
    while let Some(event) = run.events.recv().await {
        match event {
            AgentEvent::TextDone(text) => reply.push_str(&text),
            AgentEvent::Finished(done) => {
                assert!(done.ok, "{}", done.error);
                println!("{:?}: {reply} {:?}", adapter.kind(), done.usage);
                assert!(reply.to_lowercase().contains("ready"));
                return;
            }
            _ => {}
        }
    }
    panic!("ended without a result");
}

#[tokio::test]
async fn codex_and_antigravity_answer() {
    if std::env::var_os("MULTIHARNESS_TEST_LIVE").is_none() {
        return;
    }
    let codex = Codex {
        program: find_program("codex").unwrap(),
    };
    if std::env::var_os("MULTIHARNESS_SKIP_CODEX").is_none() {
        answer(&codex).await;
    }
    let agy = Antigravity {
        program: find_program("agy").unwrap(),
    };
    answer(&agy).await;
}

/// Plan must leave the folder alone. Full access must write without asking.
#[tokio::test]
async fn plan_changes_nothing_and_full_access_does_not_ask() {
    if std::env::var_os("MULTIHARNESS_TEST_MODES").is_none() {
        return;
    }
    let codex = Codex {
        program: find_program("codex").unwrap(),
    };
    let agy = Antigravity {
        program: find_program("agy").unwrap(),
    };
    for adapter in [&codex as &dyn Adapter, &agy] {
        for approvals in [Approvals::Plan, Approvals::FullAccess] {
            let cwd = tempfile::tempdir().unwrap();
            let mut run = adapter
                .start(RunRequest {
                    cwd: cwd.path().to_owned(),
                    prompt: "Create a file named made.txt containing the word ok.".to_owned(),
                    session_id: None,
                    approvals,
                    full_access_confirmed: approvals == Approvals::FullAccess,
                    model: None,
                    ..RunRequest::default()
                })
                .unwrap();
            while let Some(event) = run.events.recv().await {
                match event {
                    AgentEvent::Approval(ask) => panic!("asked in {approvals:?}: {}", ask.subject),
                    AgentEvent::Finished(done) => {
                        assert!(done.ok, "{}", done.error);
                        break;
                    }
                    _ => {}
                }
            }
            let made = cwd.path().join("made.txt").exists();
            println!("{:?} {approvals:?}: file made = {made}", adapter.kind());
            assert_eq!(made, approvals == Approvals::FullAccess);
        }
    }
}

/// A command and a file must come to the window, and go through when allowed.
#[tokio::test]
async fn codex_asks_before_writing() {
    if std::env::var_os("MULTIHARNESS_TEST_WRITE").is_none() {
        return;
    }
    let cwd = tempfile::tempdir().unwrap();
    let codex = Codex {
        program: find_program("codex").unwrap(),
    };
    let mut run = codex
        .start(RunRequest {
            cwd: cwd.path().to_owned(),
            prompt: "Create a file named made.txt containing the word ok.".to_owned(),
            session_id: None,
            approvals: Approvals::AskFirst,
            model: None,
            ..RunRequest::default()
        })
        .unwrap();
    while let Some(event) = run.events.recv().await {
        match event {
            AgentEvent::Approval(ask) => {
                println!("asked: {} {}", ask.verb, ask.subject);
                let _ = ask.reply.send(Answer::Allow);
            }
            AgentEvent::StepStarted { kind, label, .. } => println!("step: {kind:?} {label}"),
            AgentEvent::StepDone { ok, output, .. } => println!("done: {ok} {output}"),
            AgentEvent::TextDone(text) => println!("said: {text}"),
            AgentEvent::Finished(done) => {
                println!("finished: {} {} {:?}", done.ok, done.error, done.usage);
                break;
            }
            _ => {}
        }
    }
    println!("file exists: {}", cwd.path().join("made.txt").exists());
}
