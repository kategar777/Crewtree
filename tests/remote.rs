use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{self, Command, Output, Stdio},
};

struct Repository(PathBuf);

impl Drop for Repository {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) {
    successful(Command::new("git").current_dir(repo).args(args).output().unwrap());
}

fn successful(output: Output) -> Vec<u8> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr),
    );
    output.stdout
}

fn remote(repo: &Path, forced_agent: &str, command: &[&str], upload: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent_project_workflow"))
        .args(["serve", repo.to_str().unwrap(), forced_agent])
        .env("SSH_ORIGINAL_COMMAND", "agent-project-workflow-protocol-v1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut request = child.stdin.take().unwrap();
    request.write_all(b"APW1").unwrap();
    request.write_all(&(command.len() as u32).to_be_bytes()).unwrap();
    for arg in command {
        request.write_all(&(arg.len() as u32).to_be_bytes()).unwrap();
        request.write_all(arg.as_bytes()).unwrap();
    }
    request.write_all(&(upload.len() as u32).to_be_bytes()).unwrap();
    request.write_all(upload).unwrap();
    drop(request);
    child.wait_with_output().unwrap()
}

#[test]
fn forced_command_binds_identity_and_coordinates_separate_clients() {
    let root = Repository(env::temp_dir().join(format!("apw-remote-{}", process::id())));
    let repo = root.0.join("project");
    fs::create_dir_all(&repo).unwrap();
    let private = root.0.join("private");
    fs::write(&private, "outside the repository").unwrap();
    std::os::unix::fs::symlink(&private, repo.join("link")).unwrap();
    fs::write(repo.join("shared.txt"), "original").unwrap();
    git(&repo, &["init", "-qb", "main"]);
    git(&repo, &["config", "user.name", "Workflow test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "initial"]);
    successful(
        Command::new(env!("CARGO_BIN_EXE_agent_project_workflow"))
            .current_dir(&repo)
            .arg("init")
            .output()
            .unwrap(),
    );

    for agent in ["atlas", "nova", "observer"] {
        successful(remote(&repo, agent, &["join"], b""));
    }
    successful(remote(&repo, "atlas", &["claim", "shared.txt"], b""));
    successful(remote(&repo, "atlas", &["write", "shared.txt"], b"atlas edit"));
    assert!(!remote(&repo, "nova", &["write", "shared.txt"], b"nova edit").status.success());
    for request in [["read", "../private"], ["read", "link"], ["read", ".git"]] {
        assert!(!remote(&repo, "nova", &request, b"").status.success());
    }
    assert_eq!(
        successful(remote(&repo, "nova", &["read", "shared.txt"], b"")),
        b"original",
    );
    assert_eq!(
        successful(remote(&repo, "atlas", &["read", "shared.txt"], b"")),
        b"atlas edit",
    );
    assert!(!remote(&repo, "nova", &["join", "atlas"], b"").status.success());
    assert!(!remote(&repo, "nova", &["git", "status"], b"").status.success());
    assert!(!remote(&repo, "nova", &["recover", "shared.txt"], b"").status.success());

    successful(remote(&repo, "atlas", &["commit", "Update shared file"], b""));
    successful(remote(&repo, "atlas", &["publish"], b""));
    successful(remote(&repo, "nova", &["sync"], b""));
    assert_eq!(
        successful(remote(&repo, "nova", &["read", "shared.txt"], b"")),
        b"atlas edit",
    );
    successful(remote(&repo, "atlas", &["release", "shared.txt"], b""));
    successful(remote(&repo, "nova", &["claim", "shared.txt"], b""));
    successful(remote(&repo, "atlas", &["send", "file handed off", "--to", "nova"], b""));
    let inbox = successful(remote(&repo, "nova", &["inbox"], b""));
    assert_eq!(
        String::from_utf8(inbox).unwrap().trim(),
        r#"{"id":1,"sender":"atlas","recipient":"nova","body":"file handed off"}"#,
    );
    assert!(successful(remote(&repo, "observer", &["inbox"], b"")).is_empty());
    assert!(!remote(&repo, "observer", &["inbox", "nova"], b"").status.success());
}
