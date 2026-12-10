// SPDX-License-Identifier: GPL-3.0-only

//! Runtime environment detection (native vs Flatpak sandbox) and host command bridge.

use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::process::Command;

static IN_FLATPAK: OnceLock<bool> = OnceLock::new();
static USE_HOST_BRIDGE: OnceLock<bool> = OnceLock::new();
const HOST_SPAWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Returns `true` when running inside a Flatpak sandbox (`/.flatpak-info`).
#[must_use]
pub fn in_flatpak() -> bool {
    *IN_FLATPAK.get_or_init(|| Path::new("/.flatpak-info").exists())
}

/// Returns `true` when the applet should query/control GPU Screen Recorder through
/// the host bridge (inside Flatpak, or when `COSMIC_GSR_FORCE_HOST_BRIDGE=1` is set for testing).
#[must_use]
pub fn use_host_bridge() -> bool {
    *USE_HOST_BRIDGE.get_or_init(|| {
        in_flatpak() || std::env::var_os("COSMIC_GSR_FORCE_HOST_BRIDGE").is_some_and(|v| v == "1")
    })
}

fn should_use_flatpak_spawn() -> bool {
    in_flatpak()
}

/// Build an async `Command` executed on the host (`flatpak-spawn --host` when inside Flatpak).
#[must_use]
pub fn host_command(program: &str, args: &[&str]) -> Command {
    if should_use_flatpak_spawn() {
        let mut cmd = Command::new("flatpak-spawn");
        cmd.arg("--host").arg(program).args(args);
        cmd
    } else {
        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd
    }
}

/// Build a synchronous `std::process::Command` executed on the host.
#[must_use]
pub fn host_command_std(program: &str, args: &[&str]) -> std::process::Command {
    if should_use_flatpak_spawn() {
        let mut cmd = std::process::Command::new("flatpak-spawn");
        cmd.arg("--host").arg(program).args(args);
        cmd
    } else {
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        cmd
    }
}

/// Build a persistent watcher `Command` on the host, passing `--watch-bus` when inside Flatpak
/// so the host child terminates automatically if the sandbox exits.
#[must_use]
pub fn host_watch_command(program: &str, args: &[&str]) -> Command {
    if should_use_flatpak_spawn() {
        let mut cmd = Command::new("flatpak-spawn");
        cmd.arg("--host")
            .arg("--watch-bus")
            .arg(program)
            .args(args);
        cmd
    } else {
        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd
    }
}

/// Spawn a host background process detached from the calling command lifecycle.
pub async fn spawn_host_detached(program: &str, args: &[&str]) -> Result<(), String> {
    if should_use_flatpak_spawn() {
        let mut sh_args = Vec::with_capacity(args.len() + 3);
        sh_args.push(
            "if ! command -v \"$1\" >/dev/null 2>&1 && { [ ! -f \"$1\" ] || [ ! -x \"$1\" ]; }; then exit 127; fi; nohup \"$@\" </dev/null >/dev/null 2>&1 &",
        );
        sh_args.push("sh");
        sh_args.push(program);
        sh_args.extend_from_slice(args);

        let future = host_command("sh", &build_sh_c_args(&sh_args))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        let status = tokio::time::timeout(HOST_SPAWN_TIMEOUT, future)
            .await
            .map_err(|_| format!("Timed out spawning {program} on host"))?
            .map_err(|err| format!("Failed to spawn {program} on host: {err}"))?;

        if status.success() {
            Ok(())
        } else {
            Err(format!("Host launcher exited with {status}"))
        }
    } else {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);

        cmd.spawn()
            .map(|_| ())
            .map_err(|err| format!("Failed to start {program}: {err}"))
    }
}

fn build_sh_c_args<'a>(items: &[&'a str]) -> Vec<&'a str> {
    let mut out = Vec::with_capacity(items.len() + 1);
    out.push("-c");
    out.extend_from_slice(items);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sh_c_args_prepends_dash_c() {
        let args = build_sh_c_args(&["nohup \"$@\" >/dev/null 2>&1 &", "sh", "gsr-ui"]);
        assert_eq!(args[0], "-c");
        assert_eq!(args[2], "sh");
        assert_eq!(args[3], "gsr-ui");
    }

    #[test]
    fn flatpak_spawn_only_when_inside_flatpak() {
        assert_eq!(should_use_flatpak_spawn(), in_flatpak());
    }
}
