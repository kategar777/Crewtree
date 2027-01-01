//! Updates from the GitHub releases. Nothing is installed until the user asks,
//! and a download is only used if it matches the digest GitHub lists for it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::process::Command;

pub const LATEST: &str = "https://api.github.com/repos/kategar777/MultiHarness/releases/latest";

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub version: String,
    /// The release's page, for installs that can't replace themselves.
    pub page: String,
    pub name: String,
    pub url: String,
    pub sha256: String,
}

/// How this copy was installed, which decides what can replace it.
#[derive(Clone, Debug, PartialEq)]
pub enum Install {
    /// A single program file that can be swapped: the `.exe` or an AppImage.
    Swap(PathBuf),
    /// A disk image to open and drag from.
    DiskImage,
    /// Anything a package manager owns. The user downloads it.
    Manual,
}

impl Install {
    pub fn current() -> Self {
        if cfg!(windows) {
            std::env::current_exe().map_or(Self::Manual, Self::Swap)
        } else if cfg!(target_os = "macos") {
            Self::DiskImage
        } else {
            std::env::var_os("APPIMAGE").map_or(Self::Manual, |p| Self::Swap(p.into()))
        }
    }
}

/// The release file for this system.
fn asset_name() -> &'static str {
    if cfg!(windows) {
        "multiharness-windows.exe"
    } else if cfg!(target_os = "macos") {
        "multiharness-macos-arm64.dmg"
    } else {
        "multiharness-linux-x86_64.AppImage"
    }
}

fn numbers(version: &str) -> Vec<u64> {
    version
        .trim_start_matches('v')
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

/// The update a "latest release" reply offers over `current`, if any.
pub fn newer(release: &Value, current: &str) -> Option<Update> {
    let version = release["tag_name"].as_str()?.trim_start_matches('v');
    if numbers(version) <= numbers(current) {
        return None;
    }
    let asset = release["assets"]
        .as_array()?
        .iter()
        .find(|a| a["name"] == asset_name())?;
    Some(Update {
        version: version.to_owned(),
        page: release["html_url"].as_str()?.to_owned(),
        name: asset_name().to_owned(),
        url: asset["browser_download_url"].as_str()?.to_owned(),
        sha256: asset["digest"]
            .as_str()?
            .strip_prefix("sha256:")?
            .to_owned(),
    })
}

/// `curl` comes with Windows 10, macOS and most Linux systems.
async fn curl(args: &[&str]) -> Result<Vec<u8>> {
    let mut command = Command::new("curl");
    command
        .args(["--silent", "--show-error", "--fail", "--location"])
        .args(["--proto", "=https", "--user-agent", "multiharness"])
        .args(args)
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = command.output().await.context("Couldn't run curl")?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

pub async fn check(current: &str) -> Result<Option<Update>> {
    let body = curl(&["--max-time", "15", LATEST]).await?;
    Ok(newer(&serde_json::from_slice(&body)?, current))
}

fn verify(file: &Path, sha256: &str) -> Result<()> {
    let found: String = Sha256::digest(std::fs::read(file)?)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    anyhow::ensure!(
        found.eq_ignore_ascii_case(sha256),
        "The download didn't match the release, so it wasn't used"
    );
    Ok(())
}

/// Puts `new` where `target` is. The old file is moved aside, because Windows
/// won't overwrite a running program.
fn swap(target: &Path, new: &Path) -> Result<()> {
    let old = target.with_extension("old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(target, &old).context("Couldn't move the old version aside")?;
    if let Err(error) = std::fs::rename(new, target) {
        std::fs::rename(&old, target)?;
        return Err(error).context("Couldn't put the new version in place");
    }
    #[cfg(unix)]
    std::fs::set_permissions(target, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    Ok(())
}

/// Downloads and installs. Returns what to tell the user, and a file to open.
pub async fn install(update: &Update, how: &Install) -> Result<(String, Option<PathBuf>)> {
    let folder = match how {
        // Beside the program, so that moving it into place can't cross disks.
        Install::Swap(target) => target
            .parent()
            .context("No folder to update in")?
            .to_owned(),
        Install::DiskImage => std::env::temp_dir(),
        Install::Manual => anyhow::bail!("Download it from {}", update.page),
    };
    let download = folder.join(format!("{}.download", update.name));
    let path = download.to_string_lossy().into_owned();
    curl(&["--output", &path, &update.url]).await?;
    if let Err(error) = verify(&download, &update.sha256) {
        let _ = std::fs::remove_file(&download);
        return Err(error);
    }
    match how {
        Install::Swap(target) => {
            swap(target, &download)?;
            let done = format!("Updated to {}. Restart to use it.", update.version);
            Ok((done, None))
        }
        _ => {
            let image = folder.join(&update.name);
            std::fs::rename(&download, &image)?;
            let next = "Drag MultiHarness to Applications to finish.".to_owned();
            Ok((next, Some(image)))
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn release(tag: &str) -> Value {
        json!({"tag_name": tag, "html_url": "page", "assets": [
            {"name": asset_name(), "browser_download_url": "url", "digest": "sha256:ab"}]})
    }

    #[test]
    fn offers_only_newer_releases_with_a_digest() {
        assert_eq!(
            newer(&release("v1.10.0"), "1.9.3").unwrap().version,
            "1.10.0"
        );
        assert_eq!(newer(&release("v1.0.0"), "1.0.0"), None);
        assert_eq!(newer(&release("v0.9.0"), "1.0.0"), None);
        let mut bare = release("v2.0.0");
        bare["assets"][0]["digest"] = Value::Null;
        assert_eq!(newer(&bare, "1.0.0"), None);
    }

    #[test]
    fn swaps_in_a_verified_file_and_rejects_others() {
        let folder = tempfile::tempdir().unwrap();
        let target = folder.path().join("app.exe");
        let new = folder.path().join("new");
        std::fs::write(&target, "old").unwrap();
        std::fs::write(&new, "abc").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify(&new, "00").is_err());
        verify(&new, abc).unwrap();
        swap(&target, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "abc");
    }
}
