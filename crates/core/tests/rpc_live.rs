//! Talks to the real, signed-in Codex and Antigravity. Costs a little of each
//! account's quota, so it only runs when MULTIHARNESS_TEST_LIVE is set.

use multiharness_core::agent::{Adapter, AgentEvent, Approvals, RunRequest};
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
