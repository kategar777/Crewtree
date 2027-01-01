//! The one Markdown file Plan mode leaves behind. MultiHarness writes it, not
//! the agent, which stays read-only.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::git;
use crate::guard::Guard;

/// Where a chat's plan is kept.
pub fn path(folder: &Path, chat: i64) -> PathBuf {
    folder
        .join("plans")
        .join(format!("multiharness-plan-{chat}.md"))
}

/// A link in place of `plans` or the file could lead out of the folder.
fn refuse_links(folder: &Path, chat: i64) -> Result<()> {
    for at in [folder.join("plans"), path(folder, chat)] {
        if at.is_symlink() {
            bail!("{} is a link, so the plan was left alone", at.display());
        }
    }
    Ok(())
}

/// The chat's plan, if it is a real file and not reached through a link.
pub fn existing(folder: &Path, chat: i64) -> Option<PathBuf> {
    let file = path(folder, chat);
    refuse_links(folder, chat).ok()?;
    file.is_file().then_some(file)
}

/// Writes the chat's plan, replacing its earlier one.
pub fn save(folder: &Path, chat: i64, task: &str, plan: &str) -> Result<PathBuf> {
    refuse_links(folder, chat)?;
    std::fs::create_dir_all(folder.join("plans")).context("Couldn't make the plans folder")?;
    let (task, plan) = (task.trim_end(), plan.trim());
    // A plan with its own heading doesn't get a second one.
    let title = if plan.starts_with('#') {
        ""
    } else {
        "# Plan\n\n"
    };
    let file = path(folder, chat);
    std::fs::write(&file, format!("{title}## Task\n{task}\n\n{plan}\n"))
        .context("Couldn't save the plan")?;
    Ok(file)
}

/// Returns `base` with the plan file as it is now taken in, so it never counts
/// as stale. Outside a git repository returns `base` unchanged.
pub fn adopt(folder: &Path, base: &str, chat: i64) -> Result<String> {
    let Some(mut guard) = Guard::new(folder, base)? else {
        return Ok(base.to_owned());
    };
    // Taking in a link would take in whatever it points at.
    refuse_links(folder, chat)?;
    guard.adopt(Some(&[path(folder, chat)]))?;
    let reference = format!("refs/multiharness/chat-{chat}-plan");
    git::git(folder, &["update-ref", &reference, guard.base()], None)?;
    Ok(guard.base().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::checkpoint;
    use std::fs;

    /// A repository with `a.txt` committed, and its checkpoint.
    fn project() -> (tempfile::TempDir, String) {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        git::git(root, &["init", "-q"], None).unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        git::git(root, &["add", "-A"], None).unwrap();
        git::git(root, &["commit", "-qm", "start"], None).unwrap();
        let base = checkpoint(root, "test").unwrap().unwrap();
        (folder, base)
    }

    fn stale(folder: &Path, base: &str) -> Vec<String> {
        let guard = Guard::new(folder, base).unwrap().unwrap();
        let stale = guard.check().unwrap();
        stale.map_or_else(Vec::new, |s| s.files.into_iter().map(|f| f.path).collect())
    }

    #[test]
    fn the_file_holds_the_task_and_the_plan() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let file = save(root, 7, "Fix it", "1. Look\n").unwrap();
        assert_eq!(file, root.join("plans/multiharness-plan-7.md"));
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(text, "# Plan\n\n## Task\nFix it\n\n1. Look\n");
        save(root, 7, "Again", "## Steps").unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(text, "## Task\nAgain\n\n## Steps\n");
    }

    #[test]
    fn a_new_or_edited_plan_is_not_stale() {
        let (folder, base) = project();
        let root = folder.path();
        let file = save(root, 1, "t", "p").unwrap();
        let base = adopt(root, &base, 1).unwrap();
        assert_eq!(stale(root, &base), Vec::<String>::new());
        let kept = git::git(root, &["rev-parse", "refs/multiharness/chat-1-plan"], None);
        assert_eq!(git::line(kept.unwrap()), base);
        fs::write(file, "mine\n").unwrap();
        let base = adopt(root, &base, 1).unwrap();
        assert_eq!(stale(root, &base), Vec::<String>::new());
    }

    #[test]
    fn other_changes_stay_stale() {
        let (folder, base) = project();
        let root = folder.path();
        save(root, 1, "t", "p").unwrap();
        fs::write(root.join("a.txt"), "mine\n").unwrap();
        let base = adopt(root, &base, 1).unwrap();
        assert_eq!(stale(root, &base), ["a.txt"]);
    }

    #[test]
    fn a_plain_folder_keeps_its_base() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(adopt(folder.path(), "base", 1).unwrap(), "base");
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_written_through() {
        use std::os::unix::fs::symlink;
        let (folder, base) = project();
        let root = folder.path();
        let away = tempfile::tempdir().unwrap();
        symlink(away.path(), root.join("plans")).unwrap();
        assert!(save(root, 1, "t", "p").is_err());
        assert!(adopt(root, &base, 1).is_err());
        assert_eq!(fs::read_dir(away.path()).unwrap().count(), 0);

        fs::remove_file(root.join("plans")).unwrap();
        fs::create_dir(root.join("plans")).unwrap();
        // Also a link whose target doesn't exist yet.
        symlink(away.path().join("new.md"), path(root, 1)).unwrap();
        assert!(save(root, 1, "t", "p").is_err());
        assert!(adopt(root, &base, 1).is_err());
        assert_eq!(fs::read_dir(away.path()).unwrap().count(), 0);
    }

    #[test]
    fn only_a_real_plan_file_counts() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        assert_eq!(existing(root, 1), None);
        let file = save(root, 1, "t", "p").unwrap();
        assert_eq!(existing(root, 1), Some(file));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_plan_is_never_read() {
        use std::os::unix::fs::symlink;
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let away = tempfile::tempdir().unwrap();
        let real = save(away.path(), 1, "t", "p").unwrap();
        symlink(away.path().join("plans"), root.join("plans")).unwrap();
        assert_eq!(existing(root, 1), None);

        fs::remove_file(root.join("plans")).unwrap();
        fs::create_dir(root.join("plans")).unwrap();
        symlink(real, path(root, 1)).unwrap();
        assert_eq!(existing(root, 1), None);
    }
}
