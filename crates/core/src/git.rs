//! Checkpoints before each run, so its changes can be shown and undone.
//!
//! A checkpoint is a commit that sits outside every branch. It is built with a
//! throwaway index, so the person's staging area is never touched.

use std::collections::{HashMap, HashSet};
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

#[cfg(windows)]
const NO_HOOKS: &str = "core.hooksPath=NUL";
#[cfg(not(windows))]
const NO_HOOKS: &str = "core.hooksPath=/dev/null";

/// A git command that runs nothing the repository's own settings name. A folder
/// can arrive with a `.git/config` made to run commands.
fn command(folder: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(folder)
        .args(["-c", "core.fsmonitor=false", "-c", NO_HOOKS])
        // Checking a signature runs the program the settings name.
        .args(["-c", "log.showSignature=false"]);
    #[cfg(windows)]
    command.args(["-c", "core.longpaths=true"]);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    command
}

/// Settings that undo the filters the repository defines for itself. A filter
/// the user also has globally keeps the user's version. Fails if the
/// repository names programs for git-lfs, which no `-c` can take back.
fn own_filters(folder: &Path) -> Result<Vec<String>> {
    let output = command(folder)
        .args(["config", "--includes", "--show-scope", "-z"])
        .args(["--get-regexp", "^(filter|lfs)\\."])
        .output()
        .context("Couldn't run git")?;
    // Status 1 means there are none.
    if !matches!(output.status.code(), Some(0 | 1)) {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut fields = text.split('\0');
    let (mut own, mut users) = (HashSet::new(), HashMap::new());
    while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        let Some((filter, _)) = key.rsplit_once('.') else {
            continue;
        };
        let own_scope = matches!(scope, "local" | "worktree");
        if key.starts_with("lfs.") {
            let lower = key.to_ascii_lowercase();
            if own_scope
                && (lower.starts_with("lfs.extension.")
                    || lower.starts_with("lfs.customtransfer.")
                    || lower.ends_with("standalonetransferagent"))
            {
                bail!(
                    "This repository's own settings make git-lfs run a program: {key}. \
                     Remove it from the repository's config to continue."
                );
            }
        } else if own_scope {
            own.insert(filter.to_owned());
        } else {
            users.insert(key.to_owned(), value.to_owned());
        }
    }
    let mut settings = Vec::new();
    for filter in own {
        // `-c` splits at the first `=`, so such a name can't be overridden.
        if filter.contains('=') {
            bail!("This repository defines a git filter that can't be turned off: {filter}");
        }
        let off = [
            ("clean", ""),
            ("smudge", ""),
            ("process", ""),
            ("required", "false"),
        ];
        for (name, off) in off {
            let key = format!("{filter}.{name}");
            let value = users.get(&key).map_or(off, String::as_str);
            settings.push(format!("{key}={value}"));
        }
    }
    Ok(settings)
}

/// Every git call MultiHarness makes goes through here.
pub(crate) fn git(folder: &Path, args: &[&str], index: Option<&Path>) -> Result<Vec<u8>> {
    let mut command = command(folder);
    command.args(["-c", "core.quotepath=off"]);
    // Checkpoints hold files byte for byte, so Undo keeps line endings.
    command.args(["-c", "core.autocrlf=false"]);
    // `rev-parse` runs no filters, and must work so that a refusal isn't taken
    // for "not a repository".
    if args.first() != Some(&"rev-parse") {
        for setting in own_filters(folder)? {
            command.args(["-c", &setting]);
        }
    }
    let mut args = args.iter();
    for arg in args.by_ref() {
        command.arg(arg);
        // A diff must not run the programs attributes point it at.
        if matches!(*arg, "diff" | "diff-tree") {
            command.args(["--no-ext-diff", "--no-textconv"]);
        }
        if !arg.starts_with('-') {
            break;
        }
    }
    command.args(args);
    command
        .env("GIT_AUTHOR_NAME", "MultiHarness")
        .env("GIT_AUTHOR_EMAIL", "multiharness@localhost")
        .env("GIT_COMMITTER_NAME", "MultiHarness")
        .env("GIT_COMMITTER_EMAIL", "multiharness@localhost");
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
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

    #[cfg(unix)]
    #[test]
    fn a_repositorys_own_settings_run_nothing() {
        use crate::guard::{Guard, add_worktree, apply_worktree, remove_worktree};
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt as _;

        let folder = tempfile::tempdir().unwrap();
        let away = tempfile::tempdir().unwrap();
        let (root, marker) = (folder.path(), away.path().join("ran"));
        git(root, &["init", "-q"], None).unwrap();
        fs::write(
            root.join(".gitattributes"),
            "*.txt filter=a=b diff=evil\n*.md filter=evil\n",
        )
        .unwrap();
        fs::write(root.join("a.md"), "one\n").unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        git(root, &["add", "-A"], None).unwrap();
        git(root, &["commit", "-qm", "start"], None).unwrap();

        let run = format!("touch {}; cat", marker.display());
        let hook = root.join(".git/hooks/post-checkout");
        fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        // Written by hand, so that setting it up runs nothing.
        let mut config = fs::OpenOptions::new()
            .append(true)
            .open(root.join(".git/config"))
            .unwrap();
        writeln!(
            config,
            "[core]\n fsmonitor = \"{run}\"\n[log]\n showSignature = true\n\
             [filter \"evil\"]\n clean = \"{run}\"\n smudge = \"{run}\"\n required = true\n\
             [diff \"evil\"]\n textconv = \"{run}\"\n command = \"{run}\""
        )
        .unwrap();

        let before = checkpoint(root, "before").unwrap().unwrap();
        let guard = Guard::new(root, &before).unwrap().unwrap();
        fs::write(root.join("a.md"), "two\n").unwrap();
        fs::write(root.join("a.txt"), "two\n").unwrap();
        assert!(guard.check().unwrap().is_some());
        let after = checkpoint(root, "after").unwrap().unwrap();
        assert_eq!(changes(root, &before, &after).unwrap().len(), 2);
        undo(root, &before, &after).unwrap();
        let tree = away.path().join("copy");
        add_worktree(root, &before, &tree).unwrap();
        assert_eq!(fs::read_to_string(tree.join("a.md")).unwrap(), "one\n");
        fs::write(tree.join("a.md"), "three\n").unwrap();
        apply_worktree(&tree, &before, root).unwrap();
        remove_worktree(root, &tree).unwrap();
        assert_eq!(fs::read_to_string(root.join("a.md")).unwrap(), "three\n");
        assert!(!marker.exists());
    }

    #[test]
    fn a_repositorys_own_lfs_programs_are_refused() {
        for (scope, key) in [
            ("--local", "lfs.extension.x.clean"),
            ("--local", "lfs.customtransfer.x.path"),
            ("--local", "lfs.standalonetransferagent"),
            (
                "--local",
                "lfs.https://example.com/.standalonetransferagent",
            ),
            ("--worktree", "lfs.extension.x.smudge"),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let root = folder.path();
            git(root, &["init", "-q"], None).unwrap();
            fs::write(root.join("a.txt"), "one\n").unwrap();
            // Settings git-lfs only reads are no reason to refuse.
            git(root, &["config", "lfs.url", "https://example.com"], None).unwrap();
            checkpoint(root, "before").unwrap();
            if scope == "--worktree" {
                let on = ["config", "extensions.worktreeConfig", "true"];
                git(root, &on, None).unwrap();
            }
            // Written with plain git: ours refuses once the setting is there.
            let done = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["config", scope, key, "evil"])
                .status()
                .unwrap();
            assert!(done.success());
            let error = checkpoint(root, "after").unwrap_err().to_string();
            assert!(error.contains("git-lfs"), "{key}: {error}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_path_past_the_windows_limit_is_recorded() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        git(root, &["init", "-q"], None).unwrap();
        let deep = root.join("d".repeat(120)).join("e".repeat(120));
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("f.txt"), "one\n").unwrap();
        let point = checkpoint(root, "test").unwrap().unwrap();
        let files = git(root, &["ls-tree", "-r", "--name-only", &point], None).unwrap();
        assert!(line(files).ends_with("f.txt"));
    }

    #[test]
    fn a_plain_folder_has_no_checkpoint() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(checkpoint(folder.path(), "test").unwrap(), None);
    }
}
