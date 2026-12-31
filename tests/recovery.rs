use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};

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

fn failure(output: Output, message: &str) {
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(message), "Expected {message:?} in {error:?}");
}

fn git(repo: &Path, args: &[&str]) -> String {
    success(Command::new("git").current_dir(repo).args(args).output().unwrap())
}

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn recovery_transfers_claim_without_touching_previous_owners_worktree() {
    let fixture = Fixture(std::env::temp_dir().join(format!("apw-recovery-{}", process::id())));
    let root = &fixture.0;
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-qb", "main"]);
    git(root, &["config", "user.name", "Workflow Test"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    fs::write(root.join("shared.txt"), "base").unwrap();
    git(root, &["add", "shared.txt"]);
    git(root, &["commit", "-qm", "Initial"]);
    success(workflow(root, &["init"]));
    let atlas = success(workflow(root, &["join", "atlas"]));
    let atlas = Path::new(atlas.trim_end());
    let nova = success(workflow(root, &["join", "nova"]));
    let nova = Path::new(nova.trim_end());
    success(workflow(atlas, &["claim", "atlas", "shared.txt"]));

    fs::write(atlas.join("shared.txt"), "atlas commit").unwrap();
    git(atlas, &["add", "shared.txt"]);
    git(atlas, &["commit", "-qm", "Atlas work"]);
    let previous_commit = git(atlas, &["rev-parse", "HEAD"]);
    fs::write(atlas.join("shared.txt"), "atlas staged").unwrap();
    git(atlas, &["add", "shared.txt"]);
    fs::write(atlas.join("shared.txt"), "atlas unstaged").unwrap();

    let recover = ["recover", "shared.txt", "--from", "atlas", "--to", "nova"];
    failure(workflow(nova, &recover), "shared checkout");
    success(workflow(root, &recover));
    failure(workflow(root, &recover), "claimed by nova");
    assert_eq!(
        success(workflow(root, &["claims"])).trim(),
        r#"{"path":"shared.txt","owner":"nova"}"#
    );

    assert_eq!(git(atlas, &["rev-parse", "HEAD"]), previous_commit);
    assert_eq!(git(atlas, &["show", ":shared.txt"]), "atlas staged");
    assert_eq!(fs::read_to_string(atlas.join("shared.txt")).unwrap(), "atlas unstaged");
    assert_eq!(fs::read_to_string(root.join("shared.txt")).unwrap(), "base");

    let source = root.join(".git").join("replacement");
    fs::write(&source, "nova work").unwrap();
    let source = source.to_str().unwrap();
    failure(workflow(atlas, &["write", "atlas", "shared.txt", source]), "claimed by nova");
    git(atlas, &["stash", "push", "-m", "preserve both edits"]);
    failure(workflow(atlas, &["publish", "atlas"]), "claimed by nova");

    success(workflow(nova, &["write", "nova", "shared.txt", source]));
    git(nova, &["add", "shared.txt"]);
    git(nova, &["commit", "-qm", "Nova work"]);
    success(workflow(nova, &["publish", "nova"]));
    assert_eq!(fs::read_to_string(root.join("shared.txt")).unwrap(), "nova work");
    assert_eq!(git(atlas, &["rev-parse", "HEAD"]), previous_commit);
}
