use std::fs;
use std::path::PathBuf;
use std::process::{self, Command, Output};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

struct Project(PathBuf);

impl Project {
    fn new(name: &str) -> Self {
        let repo = Self(std::env::temp_dir().join(format!("apw-{name}-{}", process::id())));
        fs::create_dir(&repo.0).unwrap();
        for args in [
            &["init", "-qb", "main"][..],
            &["config", "user.name", "Workflow Test"],
            &["config", "user.email", "test@example.invalid"],
            &["commit", "--allow-empty", "-qm", "Initial commit"],
        ] {
            success(Command::new("git").current_dir(&repo.0).args(args).output().unwrap());
        }
        success(repo.run(&["init"]));
        for agent in ["atlas", "nova", "orbit"] {
            success(repo.run(&["join", agent]));
        }
        repo
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_agent_project_workflow"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn success(output: Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn inbox_limits_and_acknowledges_visible_messages() {
    let project = Project::new("ack");
    assert_eq!(success(project.run(&["send", "atlas", "Note"])).trim_end(), "1");
    success(project.run(&["send", "atlas", "Private", "--to", "orbit"]));
    success(project.run(&["send", "atlas", "Reminder"]));
    let first = success(project.run(&["inbox", "nova", "--resume", "--limit", "1"]));
    assert_eq!(first.lines().count(), 1);
    assert!(first.contains("Note"));
    assert_eq!(success(project.run(&["inbox", "nova", "--resume", "--limit", "1"])), first);
    assert!(!project.run(&["inbox", "nova", "--ack", "2"]).status.success());
    assert!(!project.run(&["inbox", "nova", "--ack", "4"]).status.success());

    let second = success(project.run(&["inbox", "nova", "--resume", "--ack", "1", "--limit", "1"]));
    assert_eq!(second.lines().count(), 1);
    assert!(second.contains("Reminder"));
    success(project.run(&["inbox", "nova", "--ack", "3"]));
    success(project.run(&["inbox", "nova", "--ack", "1"]));
    assert!(success(project.run(&["inbox", "nova", "--resume"])).is_empty());
    assert!(success(project.run(&["inbox", "orbit", "--resume"])).contains("Private"));
    assert_eq!(success(project.run(&["inbox", "nova", "--after", "0", "--limit", "1"])), first);
    assert!(!project.run(&["inbox", "nova", "--limit", "0"]).status.success());
}

#[test]
fn messages_are_numbered_once_under_concurrent_writers() {
    let project = Project::new("message-lock");
    thread::scope(|scope| {
        let (results, output) = mpsc::channel();
        for agent in ["atlas", "nova", "orbit"] {
            let results = results.clone();
            let project = &project;
            scope.spawn(move || {
                results.send(success(project.run(&["send", agent, agent]))).unwrap();
            });
        }
        let mut ids: Vec<_> = (0..3)
            .map(|_| output.recv_timeout(Duration::from_secs(3)).unwrap())
            .collect();
        ids.sort();
        assert_eq!(ids, ["1\n", "2\n", "3\n"]);
    });
}
