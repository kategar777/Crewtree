//! Starts CLIs so that everything they start can be stopped with them.

use std::io;
use std::path::{Path, PathBuf};

use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use tokio::process::Command;

/// Starts `command` with no console window. Its child processes stop with it.
pub fn spawn(command: Command) -> io::Result<Box<dyn ChildWrapper>> {
    let mut wrapped = CommandWrap::from(command);
    wrapped.wrap(KillOnDrop);
    #[cfg(unix)]
    wrapped.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        wrapped.wrap(process_wrap::tokio::CreationFlags(CREATE_NO_WINDOW));
        wrapped.wrap(process_wrap::tokio::JobObject);
    }
    wrapped.spawn()
}

/// Finds an installed CLI on PATH or in `~/.local/bin`.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(dirs) = directories::BaseDirs::new() {
        folders.push(dirs.home_dir().join(".local").join("bin"));
    }
    // Apps opened from the desktop don't get the shell's PATH.
    if cfg!(unix) {
        folders.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    find_in(&folders, name)
}

fn find_in(folders: &[PathBuf], name: &str) -> Option<PathBuf> {
    // On Windows, npm also leaves an extensionless shell script that can't be started.
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd"].map(|ext| format!("{name}.{ext}")).into()
    } else {
        vec![name.to_owned()]
    };
    folders
        .iter()
        .flat_map(|folder| names.iter().map(move |name| folder.join(name)))
        .find(|path: &PathBuf| Path::is_file(path))
}
