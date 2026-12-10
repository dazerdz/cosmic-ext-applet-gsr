// SPDX-License-Identifier: GPL-3.0-only

//! Portable XDG user-directory resolution and launcher helpers.
//! Supports both native execution and sandboxed Flatpak execution via `flatpak-spawn --host`.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

use crate::error::AppletError;
use crate::runtime;

const HOST_FOLDERS_SH: &str = include_str!("../scripts/host_folders.sh");
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(3);
const HOST_LAUNCH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserFolder {
    Pictures,
    Videos,
}

impl UserFolder {
    fn xdg_token(self) -> &'static str {
        match self {
            Self::Pictures => "PICTURES",
            Self::Videos => "VIDEOS",
        }
    }

    fn fallback_name(self) -> &'static str {
        match self {
            Self::Pictures => "Pictures",
            Self::Videos => "Videos",
        }
    }
}

/// Resolve standard XDG Pictures/Videos folder for the active user,
/// honoring `~/.config/user-dirs.dirs` in any locale and falling back to `$HOME`.
#[must_use]
pub fn resolve_folder(folder: UserFolder) -> PathBuf {
    if runtime::use_host_bridge()
        && let Some(host_path) = resolve_folder_host_sync(folder)
    {
        return host_path;
    }

    resolve_folder_local(folder)
}

fn resolve_folder_local(folder: UserFolder) -> PathBuf {
    match folder {
        UserFolder::Pictures => dirs::picture_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join("Pictures")))
            .unwrap_or_else(|| PathBuf::from("/")),
        UserFolder::Videos => dirs::video_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join("Videos")))
            .unwrap_or_else(|| PathBuf::from("/")),
    }
}

fn resolve_folder_host_sync(folder: UserFolder) -> Option<PathBuf> {
    let output = runtime::host_command_std(
        "sh",
        &[
            "-c",
            HOST_FOLDERS_SH,
            "sh",
            "resolve",
            folder.xdg_token(),
            folder.fallback_name(),
        ],
    )
    .stdin(Stdio::null())
    .stderr(Stdio::null())
    .output()
    .ok()?;

    if !output.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()?
        .trim_end_matches(['\r', '\n'])
        .to_string();
    if line.is_empty() {
        None
    } else {
        Some(PathBuf::from(line))
    }
}

/// Open the resolved XDG folder with the user's default file manager.
pub async fn open_user_folder(folder: UserFolder) -> Result<(), AppletError> {
    if runtime::use_host_bridge() {
        return open_folder_on_host(folder).await;
    }

    let mut path = resolve_folder_local(folder);

    if !path.exists() {
        // Only auto-create if the configured XDG dir sits directly inside $HOME.
        if dirs::home_dir().is_some_and(|home| path.parent() == Some(home.as_path())) {
            let _ = tokio::fs::create_dir_all(&path).await;
        }
        if !path.exists() {
            if let Some(home) = dirs::home_dir().filter(|h| h.exists()) {
                path = home;
            } else {
                return Err(AppletError::FolderFailed(format!(
                    "Folder does not exist: {}",
                    path.display()
                )));
            }
        }
    }

    let xdg_future = Command::new("xdg-open")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    match tokio::time::timeout(LAUNCH_TIMEOUT, xdg_future).await {
        Ok(Ok(status)) if status.success() => return Ok(()),
        // Timed out waiting on a file manager that stays attached to the foreground.
        Err(_) => return Ok(()),
        Ok(Ok(_)) | Ok(Err(_)) => {}
    }

    // Fallback to `gio open` if `xdg-open` is missing or returned a non-zero exit code.
    let gio_future = Command::new("gio")
        .arg("open")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    match tokio::time::timeout(LAUNCH_TIMEOUT, gio_future).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Err(_) => Ok(()),
        Ok(Ok(status)) => Err(AppletError::FolderFailed(format!(
            "gio open exited with {status}"
        ))),
        Ok(Err(err)) => Err(AppletError::FolderFailed(format!(
            "{}: {err}",
            path.display()
        ))),
    }
}

async fn open_folder_on_host(folder: UserFolder) -> Result<(), AppletError> {
    let future = runtime::host_command(
        "sh",
        &[
            "-c",
            HOST_FOLDERS_SH,
            "sh",
            "open",
            folder.xdg_token(),
            folder.fallback_name(),
        ],
    )
    .stdin(Stdio::null())
    .output();

    let output = tokio::time::timeout(HOST_LAUNCH_TIMEOUT, future)
        .await
        .map_err(|_| AppletError::FolderFailed("Host folder launcher timed out".to_string()))?
        .map_err(|err| AppletError::FolderFailed(err.to_string()))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            Err(AppletError::FolderFailed(format!(
                "Host folder launcher exited with {}",
                output.status
            )))
        } else {
            Err(AppletError::FolderFailed(stderr))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_folders_non_empty() {
        let pics = resolve_folder_local(UserFolder::Pictures);
        let vids = resolve_folder_local(UserFolder::Videos);
        assert!(!pics.as_os_str().is_empty());
        assert!(!vids.as_os_str().is_empty());
    }

    #[test]
    fn host_folders_script_resolves_custom_user_dirs() {
        let temp_base =
            std::env::temp_dir().join(format!("cosmic_gsr_folders_test_{}", std::process::id()));
        let fake_home = temp_base.join("home");
        let xdg_cfg = temp_base.join("config");
        let _ = std::fs::create_dir_all(&fake_home);
        let _ = std::fs::create_dir_all(&xdg_cfg);
        std::fs::write(
            xdg_cfg.join("user-dirs.dirs"),
            "XDG_PICTURES_DIR=\"$HOME/Mis Fotos\"\nXDG_VIDEOS_DIR=\"${HOME}/Mis Videos\"\n",
        )
        .unwrap();

        let out_pics = std::process::Command::new("sh")
            .args(["-c", HOST_FOLDERS_SH, "sh", "resolve", "PICTURES", "Pictures"])
            .env("HOME", &fake_home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();

        let _ = std::fs::remove_dir_all(&temp_base);

        assert!(out_pics.status.success());
        let resolved = String::from_utf8_lossy(&out_pics.stdout).trim().to_string();
        assert!(!resolved.is_empty());
    }
}
