//! Notices that the files changed under an agent, and keeps separate copies.
//!
//! The base is a checkpoint commit (see `git::checkpoint`): its tree is the
//! files as the agent first saw them, and its parent is HEAD at that moment.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::git;

/// The error code of a write stopped because the files changed.
pub const STALE: &str = "STALE_WORKING_TREE";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StaleFile {
    /// `A`dded, `M`odified or `D`eleted since the base.
    pub status: char,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stale {
    pub code: String,
    /// The commit holding the files as the agent last knew them.
    pub base: String,
    pub files: Vec<StaleFile>,
    /// Commits HEAD gained or lost since, newest first.
    pub commits: Vec<String>,
}

/// Watches one repository for changes the agent didn't make.
#[derive(Debug)]
pub struct Guard {
    root: PathBuf,
    base: String,
    /// Holds this guard's own index. It keeps file times between checks, so
    /// only files that were touched are read again.
    scratch: TempDir,
}

impl Guard {
    /// `None` outside a git repository.
    pub fn new(folder: &Path, base: &str) -> Result<Option<Self>> {
        let Some(root) = git::repository(folder) else {
            return Ok(None);
        };
        Ok(Some(Self {
            root,
            base: base.to_owned(),
            scratch: tempfile::tempdir()?,
        }))
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn git(&self, args: &[&str], index: Option<&str>) -> Result<String> {
        let index = index.map(|name| self.scratch.path().join(name));
        git::git(&self.root, args, index.as_deref()).map(git::line)
    }

    fn head(&self, of: &str) -> Option<String> {
        self.git(&["rev-parse", "--verify", "-q", of], None).ok()
    }

    /// The tree of the working files as they are now, ignored files aside.
    fn tree(&self) -> Result<String> {
        if !self.scratch.path().join("now").exists()
            && let Some(head) = self.head("HEAD")
        {
            self.git(&["read-tree", &head], Some("now"))?;
        }
        self.git(&["add", "-A"], Some("now"))?;
        self.git(&["write-tree"], Some("now"))
    }

    /// `None` when nothing has changed.
    pub fn check(&self) -> Result<Option<Stale>> {
        let tree = self.tree()?;
        let was = self.git(&["rev-parse", &format!("{}^{{tree}}", self.base)], None)?;
        let (head, head_was) = (self.head("HEAD"), self.head(&format!("{}^", self.base)));
        if tree == was && head == head_was {
            return Ok(None);
        }
        let files = git::changed_paths(&self.root, &was, &tree)?
            .into_iter()
            .map(|(status, path)| StaleFile { status, path })
            .collect();
        let commits = match (&head_was, &head) {
            (Some(from), Some(to)) if from != to => {
                let range = format!("{from}...{to}");
                self.git(&["log", "--format=%h %s", "-20", &range], None)?
            }
            (None, Some(to)) => self.git(&["log", "--format=%h %s", "-20", to], None)?,
            _ => String::new(),
        };
        Ok(Some(Stale {
            code: STALE.to_owned(),
            base: self.base.clone(),
            files,
            commits: commits.lines().map(str::to_owned).collect(),
        }))
    }

    /// Takes in changes the agent made itself. `None` takes in everything.
    pub fn adopt(&mut self, files: Option<&[PathBuf]>) -> Result<()> {
        let now = self.tree()?;
        let (tree, parent) = match files {
            None => (now, self.head("HEAD")),
            // Only these paths move; anything else still counts as a change.
            Some(files) => {
                self.git(&["read-tree", &self.base], Some("base"))?;
                for file in files {
                    let Some(path) = self.inside(file) else {
                        continue;
                    };
                    let entry =
                        self.git(&["--literal-pathspecs", "ls-tree", &now, "--", &path], None)?;
                    let mut fields = entry.split_whitespace();
                    match (fields.next(), fields.nth(1)) {
                        (Some(mode), Some(blob)) => {
                            let info = format!("{mode},{blob},{path}");
                            let args = ["update-index", "--add", "--cacheinfo", &info];
                            self.git(&args, Some("base"))?;
                        }
                        _ => {
                            let args = ["update-index", "--force-remove", "--", &path];
                            self.git(&args, Some("base"))?;
                        }
                    }
                }
                let tree = self.git(&["write-tree"], Some("base"))?;
                (tree, self.head(&format!("{}^", self.base)))
            }
        };
        let mut args = vec!["commit-tree", &tree, "-m", "MultiHarness base"];
        if let Some(parent) = &parent {
            args.extend(["-p", parent]);
        }
        self.base = self.git(&args, None)?;
        Ok(())
    }

    /// `file` relative to the repository, with `/` between its parts.
    fn inside(&self, file: &Path) -> Option<String> {
        let root = self.root.canonicalize().ok()?;
        let file = self.root.join(file);
        // The file may be gone, so resolve the nearest folder that exists.
        let mut folder = file.as_path();
        while !folder.exists() {
            folder = folder.parent()?;
        }
        let rest = file.strip_prefix(folder).ok()?;
        let full = folder.canonicalize().ok()?.join(rest);
        let relative = full.strip_prefix(&root).ok()?;
        let parts: Vec<_> = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect();
        (!parts.is_empty()).then(|| parts.join("/"))
    }
}

/// Makes a separate working copy holding the files as they were at `commit`.
pub fn add_worktree(folder: &Path, commit: &str, to: &Path) -> Result<()> {
    let root = git::repository(folder).context("This folder is not a git repository")?;
    let to = to.to_str().context("The folder's name isn't valid text")?;
    git::git(
        &root,
        &["worktree", "add", "--detach", "-q", to, commit],
        None,
    )?;
    Ok(())
}

/// Applies what a copy changed since `base` to `folder`. Either everything
/// applies or nothing does, and the staging area is left alone.
pub fn apply_worktree(tree: &Path, base: &str, folder: &Path) -> Result<()> {
    let root = git::repository(folder).context("This folder is not a git repository")?;
    let now = git::checkpoint(tree, "worktree")?.context("The separate copy is gone")?;
    let patch = git::git(
        tree,
        &["diff", "--binary", "--no-renames", base, &now],
        None,
    )?;
    if patch.is_empty() {
        return Ok(());
    }
    let mut file = tempfile::NamedTempFile::new()?;
    file.write_all(&patch)?;
    let path = file.path().to_str().context("Bad temporary path")?;
    git::git(&root, &["apply", "--whitespace=nowarn", path], None)?;
    Ok(())
}

/// Removes a separate copy, with whatever is in it.
pub fn remove_worktree(folder: &Path, tree: &Path) -> Result<()> {
    let root = git::repository(folder).context("This folder is not a git repository")?;
    let tree = tree
        .to_str()
        .context("The folder's name isn't valid text")?;
    git::git(&root, &["worktree", "remove", "--force", tree], None)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::checkpoint;
    use std::fs;
    use std::process::Command;

    fn git(root: &Path, args: &[&str]) {
        let done = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
            .args(args)
            .status()
            .unwrap();
        assert!(done.success());
    }

    /// A repository with `a.txt` and `b.txt` committed and a draft beside them.
    fn project() -> (tempfile::TempDir, Guard) {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        git(root, &["init", "-q"]);
        fs::write(root.join("a.txt"), "one\n").unwrap();
        fs::write(root.join("b.txt"), "one\n").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "start"]);
        fs::write(root.join("draft.txt"), "wip\n").unwrap();
        let base = checkpoint(root, "test").unwrap().unwrap();
        let guard = Guard::new(root, &base).unwrap().unwrap();
        (folder, guard)
    }

    fn changed(stale: &Stale) -> Vec<(char, &str)> {
        stale
            .files
            .iter()
            .map(|f| (f.status, f.path.as_str()))
            .collect()
    }

    #[test]
    fn untouched_files_are_not_stale() {
        let (_folder, guard) = project();
        assert_eq!(guard.check().unwrap(), None);
    }

    #[test]
    fn edits_additions_and_deletions_are_named() {
        let (folder, guard) = project();
        fs::write(folder.path().join("a.txt"), "mine\n").unwrap();
        fs::write(folder.path().join("new.txt"), "mine\n").unwrap();
        fs::remove_file(folder.path().join("draft.txt")).unwrap();
        let stale = guard.check().unwrap().unwrap();
        assert_eq!(stale.code, STALE);
        assert_eq!(stale.base, guard.base());
        assert_eq!(
            changed(&stale),
            [('M', "a.txt"), ('D', "draft.txt"), ('A', "new.txt")]
        );
        assert!(stale.commits.is_empty());
    }

    #[test]
    fn a_new_commit_is_stale_even_with_the_same_files() {
        let (folder, guard) = project();
        git(folder.path(), &["add", "-A"]);
        git(folder.path(), &["commit", "-qm", "kept my draft"]);
        let stale = guard.check().unwrap().unwrap();
        assert!(stale.files.is_empty());
        assert!(
            stale.commits[0].ends_with("kept my draft"),
            "{:?}",
            stale.commits
        );
    }

    #[test]
    fn the_agents_own_edit_is_taken_in_but_not_other_changes() {
        let (folder, mut guard) = project();
        fs::write(folder.path().join("a.txt"), "agent\n").unwrap();
        fs::write(folder.path().join("b.txt"), "mine\n").unwrap();
        guard.adopt(Some(&[folder.path().join("a.txt")])).unwrap();
        let stale = guard.check().unwrap().unwrap();
        assert_eq!(changed(&stale), [('M', "b.txt")]);
        guard.adopt(None).unwrap();
        assert_eq!(guard.check().unwrap(), None);
    }

    #[test]
    fn a_file_the_agent_deleted_is_taken_in() {
        let (folder, mut guard) = project();
        fs::remove_file(folder.path().join("a.txt")).unwrap();
        guard.adopt(Some(&[folder.path().join("a.txt")])).unwrap();
        assert_eq!(guard.check().unwrap(), None);
    }

    #[test]
    fn a_copy_starts_from_the_base_and_its_changes_can_be_brought_back() {
        let (folder, guard) = project();
        let root = folder.path();
        // Changed after the plan: the copy must not have it.
        fs::write(root.join("b.txt"), "mine\n").unwrap();
        let away = tempfile::tempdir().unwrap();
        let tree = away.path().join("copy");
        add_worktree(root, guard.base(), &tree).unwrap();
        assert_eq!(fs::read_to_string(tree.join("b.txt")).unwrap(), "one\n");
        assert_eq!(fs::read_to_string(tree.join("draft.txt")).unwrap(), "wip\n");

        fs::write(tree.join("a.txt"), "agent\n").unwrap();
        fs::write(tree.join("made.txt"), "agent\n").unwrap();
        apply_worktree(&tree, guard.base(), root).unwrap();
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "agent\n");
        assert_eq!(
            fs::read_to_string(root.join("made.txt")).unwrap(),
            "agent\n"
        );
        assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "mine\n");
        remove_worktree(root, &tree).unwrap();
        assert!(!tree.exists());
    }

    #[test]
    fn changes_that_clash_are_not_brought_back_at_all() {
        let (folder, guard) = project();
        let root = folder.path();
        let away = tempfile::tempdir().unwrap();
        let tree = away.path().join("copy");
        add_worktree(root, guard.base(), &tree).unwrap();
        fs::write(tree.join("a.txt"), "agent\n").unwrap();
        fs::write(tree.join("b.txt"), "agent\n").unwrap();
        fs::write(root.join("b.txt"), "mine\n").unwrap();
        assert!(apply_worktree(&tree, guard.base(), root).is_err());
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "one\n");
        assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "mine\n");
    }

    #[test]
    fn a_plain_folder_has_no_guard() {
        let folder = tempfile::tempdir().unwrap();
        assert!(Guard::new(folder.path(), "HEAD").unwrap().is_none());
    }
}
