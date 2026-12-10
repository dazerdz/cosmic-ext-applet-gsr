// SPDX-License-Identifier: GPL-3.0-only

//! Portable XDG user-directory resolution and launcher helpers.
//! Supports both native execution and sandboxed Flatpak execution via `flatpak-spawn --host`.

use std::path::PathBuf;
use std::process::Stdio;
use tokio::process::Command;

use crate::runtime;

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

const HOST_RESOLVE_DIR_SH: &str = r#"
dir=""
if command -v xdg-user-dir >/dev/null 2>&1; then
  dir="$(xdg-user-dir "$1" 2>/dev/null || true)"
fi
if [ -z "$dir" ] && [ -f "${XDG_CONFIG_HOME:-$HOME/.config}/user-dirs.dirs" ]; then
  line="$(grep -E "^XDG_${1}_DIR=" "${XDG_CONFIG_HOME:-$HOME/.config}/user-dirs.dirs" | tail -n 1 || true)"
  if [ -n "$line" ]; then
    val="${line#*=}"
    val="${val%\"}"
    val="${val#\"}"
    dir="${val#\$HOME}"
    if [ "$dir" != "$val" ]; then
      dir="$HOME$dir"
    else
      dir="$val"
    fi
  fi
fi
if [ -z "$dir" ]; then
  dir="$HOME/$2"
fi
printf '%s\n' "$dir"
"#;

const HOST_OPEN_DIR_SH: &str = r#"
dir=""
if command -v xdg-user-dir >/dev/null 2>&1; then
  dir="$(xdg-user-dir "$1" 2>/dev/null || true)"
fi
if [ -z "$dir" ] && [ -f "${XDG_CONFIG_HOME:-$HOME/.config}/user-dirs.dirs" ]; then
  line="$(grep -E "^XDG_${1}_DIR=" "${XDG_CONFIG_HOME:-$HOME/.config}/user-dirs.dirs" | tail -n 1 || true)"
  if [ -n "$line" ]; then
    val="${line#*=}"
    val="${val%\"}"
    val="${val#\"}"
    sub="${val#\$HOME}"
    if [ "$sub" != "$val" ]; then
      dir="$HOME$sub"
    else
      dir="$val"
    fi
  fi
fi
if [ -z "$dir" ]; then
  dir="$HOME/$2"
fi
if [ ! -d "$dir" ]; then
  parent="$(dirname "$dir")"
  if [ "$parent" = "$HOME" ]; then
    mkdir -p "$dir" 2>/dev/null || true
  fi
  if [ ! -d "$dir" ]; then
    if [ -d "$HOME" ]; then
      dir="$HOME"
    else
      printf 'Folder does not exist: %s\n' "$dir" >&2
      exit 1
    fi
  fi
fi
if command -v xdg-open >/dev/null 2>&1; then
  xdg-open "$dir" </dev/null >/dev/null 2>&1
elif command -v gio >/dev/null 2>&1; then
  gio open "$dir" </dev/null >/dev/null 2>&1
else
  printf 'Neither xdg-open nor gio was found on host\n' >&2
  exit 1
fi
"#;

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
            HOST_RESOLVE_DIR_SH,
            "sh",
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
        .trim()
        .to_string();
    if line.is_empty() {
        None
    } else {
        Some(PathBuf::from(line))
    }
}

/// Open the resolved XDG folder with the user's default file manager.
pub async fn open_user_folder(folder: UserFolder) -> Result<(), String> {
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
                return Err(format!("Folder does not exist: {}", path.display()));
            }
        }
    }

    let xdg_result = Command::new("xdg-open")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;

    match xdg_result {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("xdg-open exited with {status}")),
        Err(_) => {
            // Fallback to `gio open` if `xdg-open` is unavailable.
            let gio_status = Command::new("gio")
                .arg("open")
                .arg(&path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .map_err(|err| format!("Failed to open {}: {err}", path.display()))?;

            if gio_status.success() {
                Ok(())
            } else {
                Err(format!("gio open exited with {gio_status}"))
            }
        }
    }
}

async fn open_folder_on_host(folder: UserFolder) -> Result<(), String> {
    let output = runtime::host_command(
        "sh",
        &[
            "-c",
            HOST_OPEN_DIR_SH,
            "sh",
            folder.xdg_token(),
            folder.fallback_name(),
        ],
    )
    .stdin(Stdio::null())
    .output()
    .await
    .map_err(|err| format!("Failed to open folder on host: {err}"))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            Err(format!("Host folder launcher exited with {}", output.status))
        } else {
            Err(stderr)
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
}
