//! Checkpoints before each run, so its changes can be shown and undone.
//!
//! A checkpoint is a commit that sits outside every branch. It is built with a
//! throwaway index, so the person's staging area is never touched.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

/// One file that differs from a checkpoint.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub path: String,
    /// `None` for binary files.
    pub added: Option<u64>,
    pub removed: Option<u64>,
    /// The file's part of the diff.
    pub patch: String,
}

pub(crate) fn git(folder: &Path, args: &[&str], index: Option<&Path>) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(folder)
        .args(["-c", "core.quotepath=off"])
        // Checkpoints hold files byte for byte, so Undo keeps line endings.
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "MultiHarness")
        .env("GIT_AUTHOR_EMAIL", "multiharness@localhost")
        .env("GIT_COMMITTER_NAME", "MultiHarness")
        .env("GIT_COMMITTER_EMAIL", "multiharness@localhost");
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let output = command.output().context("Couldn't run git")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(output.stdout)
}

pub(crate) fn line(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

/// The top folder of the repository holding `folder`, if there is one.
pub fn repository(folder: &Path) -> Option<PathBuf> {
    git(folder, &["rev-parse", "--show-toplevel"], None)
        .ok()
        .map(|output| PathBuf::from(line(output)))
}

/// Stages everything in `index`. A nested repository with no commits can't be
/// recorded, and would stop the rest from being added, so it is left out.
pub(crate) fn add_all(root: &Path, index: &Path) -> Result<()> {
    let args = ["ls-files", "--others", "--exclude-standard", "-z"];
    let others = git(root, &args, Some(index))?;
    // Only a nested repository is listed as a folder.
    let empty: Vec<String> = String::from_utf8_lossy(&others)
        .split('\0')
        .filter_map(|path| path.strip_suffix('/'))
        .filter(|path| {
            let head = ["rev-parse", "--verify", "-q", "HEAD"];
            git(&root.join(path), &head, None).is_err()
        })
        .map(|path| format!(":(exclude,literal){path}"))
        .collect();
    let mut args = vec!["add", "-A", "--", "."];
    args.extend(empty.iter().map(String::as_str));
    git(root, &args, Some(index))?;
    Ok(())
}

/// Commits the working tree as it is now, ignored files aside.
fn snapshot(root: &Path) -> Result<String> {
    let scratch = tempfile::tempdir()?;
    let index = scratch.path().join("index");
    let head = git(root, &["rev-parse", "--verify", "-q", "HEAD"], None)
        .ok()
        .map(line);
    if let Some(head) = &head {
        git(root, &["read-tree", head], Some(&index))?;
    }
    add_all(root, &index)?;
    let tree = line(git(root, &["write-tree"], Some(&index))?);
    let mut args = vec!["commit-tree", &tree, "-m", "MultiHarness checkpoint"];
    if let Some(head) = &head {
        args.extend(["-p", head]);
    }
    Ok(line(git(root, &args, None)?))
}

/// Takes a checkpoint and keeps it under `refs/multiharness/`.
/// Returns `None` outside a git repository.
pub fn checkpoint(folder: &Path, name: &str) -> Result<Option<String>> {
    let Some(root) = repository(folder) else {
        return Ok(None);
    };
    let commit = snapshot(&root)?;
    let reference = format!("refs/multiharness/{name}");
    git(&root, &["update-ref", &reference, &commit], None)?;
    Ok(Some(commit))
}

pub(crate) fn changed_paths(root: &Path, from: &str, to: &str) -> Result<Vec<(char, String)>> {
    let output = git(
        root,
        &["diff", "--no-renames", "--name-status", "-z", from, to],
        None,
    )?;
    let mut fields = output.split(|&byte| byte == 0).filter(|f| !f.is_empty());
    let mut paths = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        paths.push((
            char::from(status[0]),
            String::from_utf8_lossy(path).into_owned(),
        ));
    }
    Ok(paths)
}

/// What differs between two checkpoints.
pub fn changes(folder: &Path, before: &str, after: &str) -> Result<Vec<Change>> {
    let root = repository(folder).context("This folder is not a git repository")?;
    changed_paths(&root, before, after)?
        .into_iter()
        .map(|(_, path)| {
            let diff = |flag: &str| {
                git(
                    &root,
                    &[
                        "--literal-pathspecs",
                        "diff",
                        "--no-renames",
                        flag,
                        before,
                        after,
                        "--",
                        &path,
                    ],
                    None,
                )
                .map(|output| String::from_utf8_lossy(&output).into_owned())
            };
            let counts = diff("--numstat")?;
            let mut counts = counts.split('\t').map(|count| count.parse().ok());
            let (added, removed) = (counts.next().flatten(), counts.next().flatten());
            let patch = diff("--patch")?;
            Ok(Change {
                path,
                added,
                removed,
                patch,
            })
        })
        .collect()
}

/// Takes back what changed between `before` and `after`. A file that has been
/// edited again since `after` is left alone and returned by name. The current
/// files are checkpointed first, so undoing can itself be recovered from.
pub fn undo(folder: &Path, before: &str, after: &str) -> Result<Vec<String>> {
    let root = repository(folder).context("This folder is not a git repository")?;
    let now = checkpoint(&root, "before-undo")?.context("Couldn't save the current files")?;
    let edited_since: HashSet<String> = changed_paths(&root, after, &now)?
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    let mut kept = Vec::new();
    for (status, path) in changed_paths(&root, before, after)? {
        if edited_since.contains(&path) {
            kept.push(path);
        } else if status == 'A' {
            std::fs::remove_file(root.join(&path))
                .with_context(|| format!("Couldn't remove {path}"))?;
        } else {
            let source = format!("--source={before}");
            git(
                &root,
                &[
                    "--literal-pathspecs",
                    "restore",
                    &source,
                    "--worktree",
                    "--",
                    &path,
                ],
                None,
            )?;
        }
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn undo_restores_files_and_leaves_staging_alone() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        git(root, &["init", "-q"], None).unwrap();
        // Git for Windows turns line-ending conversion on by default.
        git(root, &["config", "core.autocrlf", "true"], None).unwrap();
        fs::write(root.join("kept.txt"), "one\n").unwrap();
        git(root, &["add", "-A"], None).unwrap();
        git(root, &["commit", "-qm", "start"], None).unwrap();
        // Work in progress that was there before the run.
        fs::write(root.join("mine.txt"), "draft\n").unwrap();
        let before = git(root, &["status", "--porcelain"], None).unwrap();

        let point = checkpoint(root, "test").unwrap().unwrap();
        fs::write(root.join("kept.txt"), "two\n").unwrap();
        fs::write(root.join("new.txt"), "agent\n").unwrap();
        fs::remove_file(root.join("mine.txt")).unwrap();

        let after = checkpoint(root, "after").unwrap().unwrap();
        let changed = changes(root, &point, &after).unwrap();
        let names: Vec<_> = changed.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(names, ["kept.txt", "mine.txt", "new.txt"]);
        assert_eq!((changed[0].added, changed[0].removed), (Some(1), Some(1)));

        assert!(undo(root, &point, &after).unwrap().is_empty());
        assert_eq!(fs::read_to_string(root.join("kept.txt")).unwrap(), "one\n");
        assert_eq!(
            fs::read_to_string(root.join("mine.txt")).unwrap(),
            "draft\n"
        );
        assert!(!root.join("new.txt").exists());
        assert_eq!(git(root, &["status", "--porcelain"], None).unwrap(), before);
    }

    #[test]
    fn undo_keeps_edits_made_after_the_run() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        git(root, &["init", "-q"], None).unwrap();
        // Git for Windows turns line-ending conversion on by default.
        git(root, &["config", "core.autocrlf", "true"], None).unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        fs::write(root.join("b.txt"), "one\n").unwrap();
        let before = checkpoint(root, "before").unwrap().unwrap();
        fs::write(root.join("a.txt"), "agent\n").unwrap();
        fs::write(root.join("b.txt"), "agent\n").unwrap();
        let after = checkpoint(root, "after").unwrap().unwrap();
        fs::write(root.join("b.txt"), "mine\n").unwrap();

        assert_eq!(undo(root, &before, &after).unwrap(), ["b.txt"]);
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "one\n");
        assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "mine\n");
    }

    #[test]
    fn a_nested_repository_without_commits_is_skipped() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        git(root, &["init", "-q"], None).unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        fs::create_dir_all(root.join("deep/new")).unwrap();
        git(&root.join("deep/new"), &["init", "-q"], None).unwrap();
        fs::write(root.join("deep/new/x"), "x\n").unwrap();
        let point = checkpoint(root, "test").unwrap().unwrap();
        let files = git(root, &["ls-tree", "-r", "--name-only", &point], None).unwrap();
        assert_eq!(line(files), "a.txt");
    }

    #[test]
    fn a_plain_folder_has_no_checkpoint() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(checkpoint(folder.path(), "test").unwrap(), None);
    }
}
