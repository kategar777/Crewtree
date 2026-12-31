use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::thread;

fn workflow(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agent_project_workflow"))
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap()
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn git(repo: &Path, args: &[&str]) {
    success(Command::new("git").current_dir(repo).args(args).output().unwrap());
}

fn commit(repo: &Path) {
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "Test change"]);
}

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parallel_agents_claim_edit_publish_and_message() {
    let fixture = Fixture(std::env::temp_dir().join(format!("apw-test-{}", process::id())));
    let repo = fixture.0.join("project with spaces");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-qb", "main"]);
    git(&repo, &["config", "user.name", "Workflow Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    fs::write(repo.join("shared.txt"), "original").unwrap();
    commit(&repo);
    success(workflow(&repo, &["init"]));

    let (atlas, nova) = thread::scope(|scope| {
        let atlas = scope.spawn(|| success(workflow(&repo, &["join", "atlas"])));
        let nova = scope.spawn(|| success(workflow(&repo, &["join", "nova"])));
        (atlas.join().unwrap(), nova.join().unwrap())
    });
    let (atlas_claim, nova_claim) = thread::scope(|scope| {
        let atlas = scope.spawn(|| workflow(&repo, &["claim", "atlas", "shared.txt"]));
        let nova = scope.spawn(|| workflow(&repo, &["claim", "nova", "shared.txt"]));
        (atlas.join().unwrap(), nova.join().unwrap())
    });
    assert_ne!(atlas_claim.status.success(), nova_claim.status.success());
    let (owner, owner_path, other, other_path) = if atlas_claim.status.success() {
        ("atlas", Path::new(atlas.trim_end()), "nova", Path::new(nova.trim_end()))
    } else {
        ("nova", Path::new(nova.trim_end()), "atlas", Path::new(atlas.trim_end()))
    };

    let source = fixture.0.join("replacement");
    fs::write(&source, "updated").unwrap();
    let source = source.to_str().unwrap();
    let blocked = workflow(&repo, &["write", other, "shared.txt", source]);
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("claimed by"));
    success(workflow(&repo, &["write", owner, "shared.txt", source]));
    assert_eq!(fs::read_to_string(other_path.join("shared.txt")).unwrap(), "original");
    assert!(!workflow(&repo, &["release", owner, "shared.txt"]).status.success());
    commit(owner_path);

    success(workflow(&repo, &["claim", other, "nested/other.txt"]));
    success(workflow(&repo, &["write", other, "nested/other.txt", source]));
    commit(other_path);
    success(workflow(&repo, &["publish", owner]));
    assert!(!workflow(&repo, &["publish", other]).status.success());
    success(workflow(&repo, &["sync", other]));
    success(workflow(&repo, &["publish", other]));
    assert_eq!(fs::read_to_string(repo.join("nested/other.txt")).unwrap(), "updated");

    success(workflow(&repo, &["release", owner, "shared.txt"]));
    success(workflow(&repo, &["claim", other, "shared.txt"]));
    success(workflow(&repo, &["sync", owner]));
    fs::write(owner_path.join("shared.txt"), "unclaimed change").unwrap();
    commit(owner_path);
    let blocked = workflow(&repo, &["publish", owner]);
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("claimed by"));
    assert_eq!(fs::read_to_string(repo.join("shared.txt")).unwrap(), "updated");

    success(workflow(&repo, &["send", owner, "ready for review", "--to", other]));
    let inbox = success(workflow(&repo, &["inbox", other]));
    assert!(inbox.contains("ready for review"));
    success(workflow(&repo, &["join", "observer"]));
    assert!(success(workflow(&repo, &["inbox", "observer"])).is_empty());
}

#[test]
fn waiting_inbox_returns_only_new_visible_messages() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let fixture = Fixture(std::env::temp_dir().join(format!("apw-inbox-test-{}", process::id())));
    let repo = &fixture.0;
    fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-qb", "main"]);
    git(repo, &["config", "user.name", "Workflow Test"]);
    git(repo, &["config", "user.email", "test@example.invalid"]);
    git(repo, &["commit", "--allow-empty", "-qm", "Initial commit"]);
    success(workflow(repo, &["init"]));
    for agent in ["atlas", "nova", "observer"] {
        success(workflow(repo, &["join", agent]));
    }
    assert_eq!(success(workflow(repo, &["send", "atlas", "Earlier update"])).trim(), "1");

    let mut waiting = Command::new(env!("CARGO_BIN_EXE_agent_project_workflow"))
        .current_dir(repo)
        .args(["inbox", "nova", "--wait", "--after", "1", "--timeout", "5"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(200));
    assert!(waiting.try_wait().unwrap().is_none());

    let claim = success(workflow(repo, &["claim", "atlas", "shared.txt"]));
    assert_eq!(claim.lines().count(), 1);
    success(workflow(repo, &["send", "atlas", "Other thread", "--to", "observer"]));
    thread::sleep(Duration::from_millis(200));
    assert!(waiting.try_wait().unwrap().is_none());

    success(workflow(repo, &["send", "atlas", "Your reply", "--to", "nova"]));
    assert_eq!(
        success(waiting.wait_with_output().unwrap()).trim(),
        r#"{"id":3,"sender":"atlas","recipient":"nova","body":"Your reply"}"#,
    );

    let start = Instant::now();
    let output = success(workflow(repo, &["inbox", "nova", "--after", "3", "--wait", "--timeout", "1"]));
    assert!(output.is_empty());
    assert!(start.elapsed() >= Duration::from_secs(1));
    assert!(!workflow(repo, &["inbox", "nova", "--timeout", "1"]).status.success());
}

#[test]
fn publishing_does_not_block_other_agents_claims_or_chat() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let fixture = Fixture(std::env::temp_dir().join(format!("apw-publish-test-{}", process::id())));
    let repo = &fixture.0;
    fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-qb", "main"]);
    git(repo, &["config", "user.name", "Workflow Test"]);
    git(repo, &["config", "user.email", "test@example.invalid"]);
    git(repo, &["commit", "--allow-empty", "-qm", "Initial commit"]);
    git(repo, &["config", "core.hooksPath", ".git/hooks"]);
    success(workflow(repo, &["init"]));
    let atlas = success(workflow(repo, &["join", "atlas"]));
    let atlas = Path::new(atlas.trim_end());
    success(workflow(repo, &["join", "nova"]));
    success(workflow(repo, &["claim", "atlas", "atlas.txt"]));
    fs::write(atlas.join("atlas.txt"), "Atlas change").unwrap();
    commit(atlas);

    let git_dir = repo.join(".git");
    let hook = git_dir.join("hooks/post-merge");
    fs::write(
        &hook,
        "#!/bin/sh\n         touch .git/publish-started\n         n=0\n         while [ ! -e .git/publish-continue ] && [ \"$n\" -lt 100 ]; do\n             sleep 0.05\n             n=$((n + 1))\n         done\n",
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();

    let publishing = Command::new(env!("CARGO_BIN_EXE_agent_project_workflow"))
        .current_dir(repo)
        .args(["publish", "atlas"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let wait_started = Instant::now();
    while !git_dir.join("publish-started").exists()
        && wait_started.elapsed() < Duration::from_secs(3)
    {
        thread::sleep(Duration::from_millis(20));
    }
    let hook_started = git_dir.join("publish-started").exists();

    let (tx, rx) = mpsc::channel();
    let completed_while_publishing = thread::scope(|scope| {
        scope.spawn(|| {
            let claim = workflow(repo, &["claim", "nova", "nova.txt"]);
            let send = workflow(repo, &["send", "nova", "Ready", "--to", "atlas"]);
            let _ = tx.send((claim, send));
        });
        let result = rx.recv_timeout(Duration::from_secs(2));
        fs::write(git_dir.join("publish-continue"), "").unwrap();
        result
    });

    success(publishing.wait_with_output().unwrap());
    assert!(hook_started, "The post-merge hook must hold the publish lock during the test");
    let (claim, send) = completed_while_publishing.expect("Claim and send must complete during publish");
    success(claim);
    success(send);
}
