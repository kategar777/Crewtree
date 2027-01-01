use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{self, Command, Output},
    thread,
};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    ok(Command::new("git").current_dir(repo).args(args).output().unwrap())
}

fn ok(output: Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

fn dibs(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dibs"))
        .current_dir(repo)
        .arg("github")
        .args(args)
        .output()
        .unwrap()
}

fn configure(repo: &Path) {
    git(repo, &["config", "user.name", "Dibs Git test"]);
    git(repo, &["config", "user.email", "test@example.invalid"]);
}

#[test]
fn separate_clones_share_claims_messages_and_publish_atomically() {
    let fixture = Fixture(env::temp_dir().join(format!("apm-github-{}", process::id())));
    fs::create_dir(&fixture.0).unwrap();
    let origin = fixture.0.join("origin.git");
    let origin_path = origin.to_str().unwrap();
    let alice = fixture.0.join("alice");
    let bob = fixture.0.join("bob");
    git(&fixture.0, &["init", "--bare", "-qb", "main", origin_path]);
    git(&fixture.0, &["clone", "-q", origin_path, "alice"]);
    configure(&alice);
    fs::write(alice.join("app.txt"), "original\n").unwrap();
    git(&alice, &["add", "app.txt"]);
    git(&alice, &["commit", "-qm", "initial"]);
    git(&alice, &["push", "origin", "main"]);
    git(&fixture.0, &["clone", "-q", origin_path, "bob"]);
    configure(&bob);
    ok(dibs(&alice, &["init", "main"]));
    let a = ok(dibs(&alice, &["attach", "alice"]));
    let b = ok(dibs(&bob, &["attach", "bob"]));
    let a = Path::new(a.trim_end());
    let b = Path::new(b.trim_end());

    let (one, two) = thread::scope(|s| {
        let one = s.spawn(|| dibs(a, &["claim", "alice", "app.txt"]));
        let two = s.spawn(|| dibs(b, &["claim", "bob", "app.txt"]));
        (one.join().unwrap(), two.join().unwrap())
    });
    assert_ne!(one.status.success(), two.status.success());
    let (owner, winner, recipient, other) = if one.status.success() {
        ("alice", a, "bob", b)
    } else {
        ("bob", b, "alice", a)
    };
    assert!(ok(dibs(other, &["claims"])).contains(owner));
    let initial = git(&origin, &["rev-parse", "main"]);
    fs::write(other.join("app.txt"), "unclaimed").unwrap();
    git(other, &["add", "app.txt"]);
    git(other, &["commit", "-qm", "unclaimed edit"]);
    assert!(!dibs(other, &["publish", recipient]).status.success());
    assert_eq!(git(&origin, &["rev-parse", "main"]), initial);
    git(other, &["reset", "--hard", "HEAD^"]);

    ok(dibs(winner, &["send", owner, "Ready\nfor review", "--to", recipient]));
    let inbox = ok(dibs(other, &["inbox", recipient, "--after", "0", "--limit", "1"]));
    assert!(inbox.contains("Ready\\nfor review"));
    assert!(ok(dibs(other, &["inbox", recipient, "--after", "1"])).is_empty());

    fs::write(winner.join("app.txt"), "published").unwrap();
    git(winner, &["add", "app.txt"]);
    git(winner, &["commit", "-qm", "claimed edit"]);
    assert!(!dibs(winner, &["release", owner, "app.txt"]).status.success());

    // Deliberately disable atomic push on a test remote. Neither branch may advance.
    let state = git(&origin, &["rev-parse", "dibs-state"]);
    git(&origin, &["config", "receive.advertiseAtomic", "false"]);
    assert!(!dibs(winner, &["publish", owner]).status.success());
    assert_eq!(git(&origin, &["rev-parse", "main"]), initial);
    assert_eq!(git(&origin, &["rev-parse", "dibs-state"]), state);
    git(&origin, &["config", "receive.advertiseAtomic", "true"]);

    ok(dibs(winner, &["publish", owner]));
    ok(dibs(winner, &["release", owner, "app.txt"]));
    ok(dibs(other, &["sync", recipient]));
    assert_eq!(fs::read_to_string(other.join("app.txt")).unwrap(), "published");
    assert_eq!(git(&origin, &["show", "main:app.txt"]), "published");
    assert!(git(&origin, &["ls-tree", "--name-only", "dibs-state"]).contains("message-"));
    assert!(ok(dibs(other, &["claims"])).is_empty());

    // A project from before the rename only has the old branch.
    git(&origin, &["branch", "-m", "dibs-state", "apm-state"]);
    ok(dibs(other, &["claims"]));
    assert_eq!(
        git(&origin, &["rev-parse", "dibs-state"]),
        git(&origin, &["rev-parse", "apm-state"])
    );
}
