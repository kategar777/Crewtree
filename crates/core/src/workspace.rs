//! A folder made for a chat that was started without one.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use chrono::Local;

/// Makes `base/<date>/<words of the task>`, as a git repository so Undo works.
pub fn create(base: &Path, task: &str) -> Result<PathBuf> {
    let day = base.join(Local::now().format("%Y-%m-%d").to_string());
    std::fs::create_dir_all(&day).context("Couldn't make the workspaces folder")?;
    let name = slug(task);
    let mut folder = day.join(&name);
    let mut copy = 1;
    while let Err(error) = std::fs::create_dir(&folder) {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error).context("Couldn't make a workspace folder");
        }
        copy += 1;
        folder = day.join(format!("{name}-{copy}"));
    }
    let mut git = Command::new("git");
    git.args(["init", "-q"]).arg(&folder);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut git, 0x0800_0000);
    // Without git the folder still works; there is just no Undo.
    let _ = git.status();
    Ok(folder)
}

fn slug(task: &str) -> String {
    let slug = task
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(4)
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase();
    match slug.get(..slug.len().min(32)) {
        Some("") | None => "chat".to_owned(),
        Some(short) => short.trim_end_matches('-').to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_folders_by_date_then_task() {
        assert_eq!(slug("Fix the login bug, please!"), "fix-the-login-bug");
        assert_eq!(slug("???"), "chat");
        let base = tempfile::tempdir().unwrap();
        let first = create(base.path(), "Hello").unwrap();
        let second = create(base.path(), "Hello").unwrap();
        assert_ne!(first, second);
        assert!(first.is_dir() && second.is_dir());
        assert_eq!(first.parent(), second.parent());
        assert_eq!(first.parent().and_then(Path::parent), Some(base.path()));
    }
}
