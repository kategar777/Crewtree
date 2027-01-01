//! Notices that the files changed under an agent, and keeps separate copies.
//!
//! The base is a checkpoint commit (see `git::checkpoint`): its tree is the
//! files as the agent first saw them, and its parent is HEAD at that moment.

use std::collections::BTreeSet;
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
        git::add_all(&self.root, &self.scratch.path().join("now"))?;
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
/// Returns the folder in it that stands for `folder`.
pub fn add_worktree(folder: &Path, commit: &str, to: &Path) -> Result<PathBuf> {
    let root = git::repository(folder).context("This folder is not a git repository")?;
    let prefix = git::line(git::git(folder, &["rev-parse", "--show-prefix"], None)?);
    let path = to.to_str().context("The folder's name isn't valid text")?;
    let add = ["worktree", "add", "--no-checkout", "--detach", "-q"];
    git::git(&root, &[add.as_slice(), &[path, commit]].concat(), None)?;
    // Checked out from inside, so that the settings read for the copy are the
    // ones git applies to it.
    git::git(to, &["reset", "--hard", "-q"], None)?;
    let mut inside = to.to_owned();
    inside.extend(prefix.split('/').filter(|part| !part.is_empty()));
    // A folder with nothing to record isn't in the commit.
    std::fs::create_dir_all(&inside)?;
    Ok(inside)
}

/// Applies what a copy changed since `base` to `folder`. Either everything in
/// the patch applies or nothing does, and the staging area is left alone.
/// Returns what can't be carried over, which is then only in the copy.
pub fn apply_worktree(tree: &Path, base: &str, folder: &Path) -> Result<Vec<String>> {
    let root = git::repository(folder).context("This folder is not a git repository")?;
    let tree = git::repository(tree).context("The separate copy is gone")?;
    let now = git::checkpoint(&tree, "worktree")?.context("The separate copy is gone")?;
    let links = changed_links(&tree, base, &now)?;
    let skip: Vec<String> = links
        .iter()
        .map(|path| format!(":(exclude,literal){path}"))
        .collect();
    // Plumbing, so the user's diff settings can't change what is written.
    let mut args = vec![
        "diff-tree",
        "-r",
        "-p",
        "--binary",
        "--full-index",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        base,
        &now,
        "--",
        ".",
    ];
    args.extend(skip.iter().map(String::as_str));
    let patch = git::git(&tree, &args, None)?;
    if !patch.is_empty() {
        apply_patch(&root, &patch)?;
    }
    let mut left = left_behind(&tree, &now)?;
    left.extend(links);
    Ok(left.into_iter().collect())
}

/// Succeeds without writing if the patch is already in place.
fn apply_patch(root: &Path, patch: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new()?;
    file.write_all(patch)?;
    let path = file.path().to_str().context("Bad temporary path")?;
    let apply = |extra: &[&str]| {
        let mut args = vec!["-c", "apply.ignoreWhitespace=no", "apply"];
        args.push("--whitespace=nowarn");
        args.extend(extra);
        args.push(path);
        git::git(root, &args, None)
    };
    if let Err(error) = apply(&[])
        && apply(&["--reverse", "--check"]).is_err()
    {
        return Err(error);
    }
    Ok(())
}

/// The nested repositories and submodules that moved between two commits.
fn changed_links(tree: &Path, from: &str, to: &str) -> Result<BTreeSet<String>> {
    let args = ["diff-tree", "-r", "-z", "--no-renames", from, to];
    let output = git::git(tree, &args, None)?;
    let text = String::from_utf8_lossy(&output);
    let mut fields = text.split('\0');
    let mut links = BTreeSet::new();
    // Each change is ":mode mode id id status" and then the path.
    while let (Some(change), Some(path)) = (fields.next(), fields.next()) {
        if change.split(' ').take(2).any(|m| m.ends_with("160000")) {
            links.insert(path.to_owned());
        }
    }
    Ok(links)
}

/// What is in a copy that its checkpoint `now` doesn't hold: ignored files,
/// nested repositories and edits inside submodules.
fn left_behind(tree: &Path, now: &str) -> Result<BTreeSet<String>> {
    let list = |args: &[&str]| -> Result<Vec<String>> {
        let output = git::git(tree, args, None)?;
        let text = String::from_utf8_lossy(&output);
        Ok(text
            .split('\0')
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect())
    };
    let mut left = BTreeSet::new();
    let ignored = [
        "ls-files",
        "-z",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
    ];
    for path in list(&ignored)? {
        left.insert(path.trim_end_matches('/').to_owned());
    }
    for path in list(&["ls-files", "-z", "--others", "--exclude-standard"])? {
        if let Some(repository) = path.strip_suffix('/') {
            left.insert(repository.to_owned());
        }
    }
    for entry in list(&["ls-tree", "-r", "-z", now])? {
        let Some((info, path)) = entry.split_once('\t') else {
            continue;
        };
        if !info.starts_with("160000") {
            continue;
        }
        if submodule_edited(&tree.join(path))? {
            left.insert(path.to_owned());
        }
    }
    Ok(left)
}

/// Whether a submodule, or one inside it, holds anything of its own.
fn submodule_edited(inside: &Path) -> Result<bool> {
    if !inside.join(".git").exists() {
        // Never checked out, so anything in it was put there.
        return Ok(std::fs::read_dir(inside).is_ok_and(|mut entries| entries.next().is_some()));
    }
    let args = [
        "-c",
        "core.autocrlf=true",
        "status",
        "--porcelain",
        "--ignored",
        "--untracked-files=normal",
        "--ignore-submodules=none",
    ];
    let dirty = |args: &[&str]| -> Result<bool> { Ok(!git::git(inside, args, None)?.is_empty()) };
    // A submodule may have been checked out with either line ending, so
    // it was edited only if it differs whichever way it is read.
    if dirty(&args[2..])? && dirty(&args)? {
        return Ok(true);
    }
    // Status says nothing of ignored files in the submodules below.
    let entries = git::git(inside, &["ls-files", "-s", "-z"], None)?;
    for entry in String::from_utf8_lossy(&entries).split('\0') {
        if let Some((info, path)) = entry.split_once('\t')
            && info.starts_with("160000")
            && submodule_edited(&inside.join(path))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Removes a separate copy, with whatever is in it. `tree` may be a folder
/// inside the copy.
pub fn remove_worktree(folder: &Path, tree: &Path) -> Result<()> {
    let root = git::repository(folder).context("This folder is not a git repository")?;
    let there = tree.ancestors().find(|path| path.is_dir());
    let tree = there
        .and_then(git::repository)
        .context("The separate copy is gone")?;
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
    fn the_users_diff_settings_do_not_change_what_is_applied() {
        let (folder, _) = project();
        let root = folder.path();
        fs::create_dir(root.join("d")).unwrap();
        fs::write(root.join("d/a.txt"), "one\n").unwrap();
        fs::write(root.join(".gitattributes"), "*.txt diff=shout\n").unwrap();
        git(root, &["config", "diff.noprefix", "true"]);
        git(root, &["config", "diff.external", "true"]);
        git(root, &["config", "diff.shout.textconv", "tr a-z A-Z <"]);
        let base = checkpoint(root, "test").unwrap().unwrap();
        let away = tempfile::tempdir().unwrap();
        let tree = away.path().join("copy");
        add_worktree(root, &base, &tree).unwrap();
        fs::write(tree.join("d/a.txt"), "agent\n").unwrap();
        apply_worktree(&tree, &base, root).unwrap();
        assert_eq!(fs::read_to_string(root.join("d/a.txt")).unwrap(), "agent\n");
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "one\n");
    }

    #[test]
    fn what_cannot_be_brought_back_is_named() {
        let (folder, _) = project();
        let root = folder.path();
        fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        let base = checkpoint(root, "test").unwrap().unwrap();
        let away = tempfile::tempdir().unwrap();
        let tree = away.path().join("copy");
        add_worktree(root, &base, &tree).unwrap();
        fs::write(tree.join("a.txt"), "agent\n").unwrap();
        fs::write(tree.join("run.log"), "kept\n").unwrap();
        for nested in ["empty", "full"] {
            fs::create_dir(tree.join(nested)).unwrap();
            git(&tree.join(nested), &["init", "-q"]);
            fs::write(tree.join(nested).join("x"), "x\n").unwrap();
        }
        git(&tree.join("full"), &["add", "-A"]);
        git(&tree.join("full"), &["commit", "-qm", "x"]);

        let left = apply_worktree(&tree, &base, root).unwrap();
        assert_eq!(left, ["empty", "full", "run.log"]);
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "agent\n");
        // Asking again is harmless.
        assert_eq!(apply_worktree(&tree, &base, root).unwrap(), left);
    }

    #[test]
    fn edits_inside_a_submodule_of_the_copy_are_named() {
        let (source, _) = project();
        git(source.path(), &["add", "-A"]);
        let (folder, _) = project();
        let root = folder.path();
        let from = source.path().to_str().unwrap();
        let allow = "protocol.file.allow=always";
        git(root, &["-c", allow, "submodule", "add", "-q", from, "sub"]);
        git(root, &["commit", "-qm", "sub"]);
        let base = checkpoint(root, "test").unwrap().unwrap();
        let away = tempfile::tempdir().unwrap();
        let tree = away.path().join("copy");
        add_worktree(root, &base, &tree).unwrap();
        assert!(apply_worktree(&tree, &base, root).unwrap().is_empty());
        git(&tree, &["-c", allow, "submodule", "update", "--init", "-q"]);
        assert!(apply_worktree(&tree, &base, root).unwrap().is_empty());
        // Git for Windows checks files out with CRLF unless told otherwise.
        git(&tree, &["submodule", "deinit", "-q", "-f", "sub"]);
        let crlf = ["-c", "core.autocrlf=true", "-c", allow];
        git(
            &tree,
            &[&crlf[..], &["submodule", "update", "--init", "-q"]].concat(),
        );
        let file = tree.join("sub/a.txt");
        let checked_out = fs::read(&file).unwrap();
        assert!(checked_out.ends_with(b"\r\n"));
        // A new timestamp makes git read the file again, as it may on its own.
        fs::write(&file, checked_out).unwrap();
        assert!(apply_worktree(&tree, &base, root).unwrap().is_empty());
        fs::write(tree.join("sub/a.txt"), "agent\n").unwrap();
        assert_eq!(apply_worktree(&tree, &base, root).unwrap(), ["sub"]);
    }

    #[test]
    fn ignored_files_in_a_nested_submodule_of_the_copy_are_named() {
        let allow = "protocol.file.allow=always";
        let (inner, mid) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (inner, mid) = (inner.path(), mid.path());
        git(inner, &["init", "-q"]);
        fs::write(inner.join(".gitignore"), "*.log\n").unwrap();
        git(inner, &["add", "-A"]);
        git(inner, &["commit", "-qm", "inner"]);
        git(mid, &["init", "-q"]);
        let from = inner.to_str().unwrap();
        git(mid, &["-c", allow, "submodule", "add", "-q", from, "n"]);
        git(mid, &["commit", "-qm", "mid"]);
        let (folder, _) = project();
        let root = folder.path();
        let from = mid.to_str().unwrap();
        git(root, &["-c", allow, "submodule", "add", "-q", from, "sub"]);
        git(root, &["commit", "-qm", "sub"]);
        let base = checkpoint(root, "test").unwrap().unwrap();
        let away = tempfile::tempdir().unwrap();
        let tree = away.path().join("copy");
        add_worktree(root, &base, &tree).unwrap();
        let update = ["submodule", "update", "--init", "--recursive", "-q"];
        git(&tree, &[&["-c", allow][..], &update].concat());
        assert!(apply_worktree(&tree, &base, root).unwrap().is_empty());
        fs::write(tree.join("sub/n/x.log"), "secret").unwrap();
        assert_eq!(apply_worktree(&tree, &base, root).unwrap(), ["sub"]);
    }

    #[test]
    fn a_copy_of_a_subfolder_is_the_same_subfolder() {
        let (folder, _) = project();
        let sub = folder.path().join("web");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("page"), "one\n").unwrap();
        let base = checkpoint(&sub, "test").unwrap().unwrap();
        let away = tempfile::tempdir().unwrap();
        let tree = away.path().join("copy");
        let inside = add_worktree(&sub, &base, &tree).unwrap();
        assert_eq!(inside, tree.join("web"));
        fs::write(inside.join("page"), "agent\n").unwrap();
        apply_worktree(&inside, &base, &sub).unwrap();
        assert_eq!(fs::read_to_string(sub.join("page")).unwrap(), "agent\n");
        remove_worktree(&sub, &inside).unwrap();
        assert!(!tree.exists());
    }

    #[test]
    fn a_plain_folder_has_no_guard() {
        let folder = tempfile::tempdir().unwrap();
        assert!(Guard::new(folder.path(), "HEAD").unwrap().is_none());
    }
}
