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

    if !is_dir_async(&path).await {
        // Only auto-create if the configured XDG dir sits directly inside $HOME.
        if dirs::home_dir().is_some_and(|home| path.parent() == Some(home.as_path())) {
            let _ = tokio::fs::create_dir_all(&path).await;
        }
        if !is_dir_async(&path).await {
            if let Some(home) = dirs::home_dir()
                && is_dir_async(&home).await
            {
                path = home;
            } else {
                return Err(AppletError::FolderMissing(path.display().to_string()));
            }
        }
    }

    // Prefer `gio open` first: it delegates over D-Bus/GLib and returns immediately on COSMIC,
    // whereas `xdg-open` can stay attached to the foreground file manager process.
    let gio_future = Command::new("gio")
        .arg("open")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();

    let mut gio_missing = false;
    let mut gio_err_detail: Option<String> = None;
    match tokio::time::timeout(LAUNCH_TIMEOUT, gio_future).await {
        Ok(Ok(out)) if out.status.success() => return Ok(()),
        Ok(Ok(out)) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            gio_err_detail = Some(if stderr.is_empty() {
                format!("gio open ({})", out.status)
            } else {
                stderr
            });
        }
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            gio_missing = true;
        }
        Ok(Err(err)) => {
            gio_err_detail = Some(err.to_string());
        }
        Err(_) => return Ok(()),
    }

    // Fallback to `xdg-open`, spawned detached so a foreground file manager does not stall the UI.
    match Command::new("xdg-open")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            tokio::time::sleep(Duration::from_millis(250)).await;
            match child.try_wait() {
                Ok(Some(status)) if !status.success() => {
                    Err(AppletError::FolderFailed(gio_err_detail.unwrap_or_else(
                        || format!("xdg-open ({status})"),
                    )))
                }
                Ok(Some(_)) | Ok(None) => Ok(()),
                Err(_) => Ok(()),
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if gio_missing {
                Err(AppletError::FolderLauncherMissing)
            } else {
                Err(AppletError::FolderFailed(
                    gio_err_detail.unwrap_or_else(|| err.to_string()),
                ))
            }
        }
        Err(err) => Err(AppletError::FolderFailed(
            gio_err_detail.unwrap_or_else(|| err.to_string()),
        )),
    }
}

async fn is_dir_async(path: &std::path::Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .is_ok_and(|meta| meta.is_dir())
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
        .map_err(|_| AppletError::FolderTimeout)?
        .map_err(|err| AppletError::FolderFailed(err.to_string()))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr == "LAUNCHER_MISSING" || output.status.code() == Some(127) {
            Err(AppletError::FolderLauncherMissing)
        } else if let Some(missing_path) = stderr.strip_prefix("FOLDER_MISSING:") {
            Err(AppletError::FolderMissing(missing_path.trim().to_string()))
        } else if stderr.is_empty() {
            Err(AppletError::FolderFailed(format!("{}", output.status)))
        } else {
            Err(AppletError::FolderFailed(stderr))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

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
        let _guard = TempDirGuard(temp_base.clone());
        let fake_home = temp_base.join("home");
        let xdg_cfg = temp_base.join("config");
        let fake_bin = temp_base.join("bin");
        std::fs::create_dir_all(&fake_home).unwrap();
        std::fs::create_dir_all(&xdg_cfg).unwrap();
        std::fs::create_dir_all(&fake_bin).unwrap();

        // Populate a controlled PATH without `xdg-user-dir` to exercise the fallback parser.
        for tool in ["grep", "tail", "tr", "sed", "dirname", "mkdir"] {
            for prefix in ["/usr/bin", "/bin"] {
                let target = std::path::Path::new(prefix).join(tool);
                if target.exists() {
                    let _ = symlink(&target, fake_bin.join(tool));
                    break;
                }
            }
        }

        std::fs::write(
            xdg_cfg.join("user-dirs.dirs"),
            "  XDG_PICTURES_DIR=\"$HOME/Mis Fotos\"\r\nXDG_VIDEOS_DIR=\"${HOME}/Mis Videos\"\n",
        )
        .unwrap();

        let out_pics = std::process::Command::new("/bin/sh")
            .args(["-c", HOST_FOLDERS_SH, "sh", "resolve", "PICTURES", "Pictures"])
            .env("HOME", &fake_home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("PATH", &fake_bin)
            .output()
            .unwrap();

        assert!(out_pics.status.success());
        let resolved_pics = String::from_utf8_lossy(&out_pics.stdout).trim().to_string();
        assert_eq!(
            PathBuf::from(resolved_pics),
            fake_home.join("Mis Fotos")
        );

        let out_vids = std::process::Command::new("/bin/sh")
            .args(["-c", HOST_FOLDERS_SH, "sh", "resolve", "VIDEOS", "Videos"])
            .env("HOME", &fake_home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("PATH", &fake_bin)
            .output()
            .unwrap();

        assert!(out_vids.status.success());
        let resolved_vids = String::from_utf8_lossy(&out_vids.stdout).trim().to_string();
        assert_eq!(
            PathBuf::from(resolved_vids),
            fake_home.join("Mis Videos")
        );
    }
}
