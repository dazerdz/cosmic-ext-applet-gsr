// SPDX-License-Identifier: GPL-3.0-only

//! Bridge to GPU Screen Recorder (`gsr-ui` / `gsr-ui-cli`) and `/proc` + D-Bus status monitor.
//! Supports both native host execution and sandboxed Flatpak execution via `flatpak-spawn --host`.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use futures::StreamExt;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::runtime;

const FLATPAK_APP_ID: &str = "com.dec05eba.gpu_screen_recorder";
const POLL_INTERVAL: Duration = Duration::from_millis(350);

const HOST_PROC_WATCHER_PY: &str = r#"
import os
import shutil
import sys
import time

FLATPAK_ID = "com.dec05eba.gpu_screen_recorder"
INFO_FLAGS = {
    "--help", "-h", "--version", "--info",
    "--list-capture-options", "--list-monitors",
    "--list-audio-devices", "--list-application-audio",
    "--list-v4l2-devices",
}
IMAGE_EXTS = (".png", ".jpg", ".jpeg", ".webp", ".jxl", ".bmp")


def is_exec(path):
    return os.path.isfile(path) and os.access(path, os.X_OK)


def has_backend():
    if shutil.which("gsr-ui-cli") or is_exec("/usr/bin/gsr-ui-cli") or is_exec("/usr/local/bin/gsr-ui-cli"):
        return True
    if shutil.which("flatpak") or is_exec("/usr/bin/flatpak"):
        if os.path.exists(f"/var/lib/flatpak/app/{FLATPAK_ID}"):
            return True
        data_home = os.environ.get("XDG_DATA_HOME") or os.path.expanduser("~/.local/share")
        if os.path.exists(os.path.join(data_home, "flatpak", "app", FLATPAK_ID)):
            return True
    return False


def parse_args(args):
    has_replay = False
    has_info = False
    o_path = None
    ro_dir = None
    i = 1
    n = len(args)
    while i < n:
        a = args[i]
        if a == "-r":
            has_replay = True
            if i + 1 < n:
                i += 1
        elif a == "-o":
            if i + 1 < n:
                o_path = args[i + 1]
                i += 1
        elif a == "-ro":
            if i + 1 < n:
                ro_dir = args[i + 1]
                i += 1
        elif a in INFO_FLAGS:
            has_info = True
        i += 1
    return has_replay, has_info, o_path, ro_dir


def is_under_dir(target, base_dir):
    t = os.path.normpath(target)
    b = os.path.normpath(base_dir)
    return t == b or t.startswith(b + os.sep)


def fd_is_writable(fdinfo_path):
    try:
        with open(fdinfo_path, "r", encoding="utf-8", errors="ignore") as f:
            for line in f:
                if line.startswith("flags:"):
                    val = int(line[6:].strip(), 8)
                    return (val & 0o3) != 0
    except OSError:
        return False
    return False


def has_writable_recording_fd(pid, ro_dir):
    fd_dir = f"/proc/{pid}/fd"
    fdinfo_dir = f"/proc/{pid}/fdinfo"
    try:
        fds = os.listdir(fd_dir)
    except OSError:
        return False
    ro_real = os.path.realpath(ro_dir)
    for fd_name in fds:
        try:
            target = os.readlink(os.path.join(fd_dir, fd_name))
        except OSError:
            continue
        if not target.startswith("/"):
            continue
        lower = target.lower()
        if (
            target.startswith("/dev/")
            or target.startswith("/proc/")
            or target.startswith("/sys/")
            or target.startswith("/memfd:")
            or lower.endswith(".gsr")
            or lower.endswith(IMAGE_EXTS)
        ):
            continue
        base = os.path.basename(target)
        if base.startswith("Replay_") or "_Replay_" in base or base.startswith("gsr-replay-"):
            continue
        if not (is_under_dir(target, ro_dir) or is_under_dir(os.path.realpath(target), ro_real)):
            continue
        if fd_is_writable(os.path.join(fdinfo_dir, fd_name)):
            return True
    return False


def scan_proc(uid):
    ui_running = False
    is_recording = False
    try:
        entries = os.listdir("/proc")
    except OSError:
        return False, False
    for name in entries:
        if not name.isdigit():
            continue
        pid_dir = f"/proc/{name}"
        try:
            if os.stat(pid_dir).st_uid != uid:
                continue
            with open(f"{pid_dir}/comm", "r", encoding="utf-8", errors="ignore") as f:
                comm = f.read().strip()
        except OSError:
            continue
        if comm == "gsr-ui":
            ui_running = True
            continue
        if comm.startswith("gpu-screen-rec"):
            try:
                with open(f"{pid_dir}/cmdline", "rb") as f:
                    raw = f.read()
            except OSError:
                continue
            args = [p.decode("utf-8", errors="replace") for p in raw.split(b"\x00") if p]
            if not args or os.path.basename(args[0]) != "gpu-screen-recorder":
                continue
            has_replay, has_info, o_path, ro_dir = parse_args(args)
            if has_info:
                continue
            is_stream = o_path is not None and "://" in o_path
            is_image = o_path is not None and o_path.lower().endswith(IMAGE_EXTS)
            if has_replay or is_stream:
                if ro_dir and has_writable_recording_fd(name, ro_dir):
                    is_recording = True
            elif not is_image and o_path is not None:
                is_recording = True
    return ui_running, is_recording


def main():
    uid = os.getuid()
    once = "--once" in sys.argv[1:]
    installed = has_backend()
    last = None
    ticks = 0
    while True:
        if ticks % 15 == 0:
            installed = has_backend()
        ui_running, is_recording = scan_proc(uid)
        cur = (int(installed or ui_running or is_recording), int(ui_running), int(is_recording))
        if cur != last or once:
            sys.stdout.write(f"STATUS {cur[0]} {cur[1]} {cur[2]}\n")
            sys.stdout.flush()
            last = cur
        if once:
            return
        ticks += 1
        time.sleep(0.35)


if __name__ == "__main__":
    try:
        main()
    except (BrokenPipeError, KeyboardInterrupt):
        pass
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GsrStatus {
    pub is_installed: bool,
    pub ui_running: bool,
    pub is_recording: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GsrBackend {
    Native {
        cli_path: PathBuf,
        ui_path: PathBuf,
    },
    Flatpak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GsrAction {
    ToggleRecord { currently_recording: bool },
    SaveReplay,
    ScreenshotMonitor,
    ScreenshotRegion,
    StartUi,
}

/// Locate a native `gsr-ui-cli` installation or a Flatpak installation of GPU Screen Recorder.
/// When running inside a Flatpak sandbox, probes the host via `flatpak-spawn --host`.
#[must_use]
pub fn detect_backend() -> Option<GsrBackend> {
    if runtime::use_host_bridge() {
        detect_backend_host_sync()
    } else {
        detect_backend_native()
    }
}

async fn detect_backend_async() -> Option<GsrBackend> {
    if runtime::use_host_bridge() {
        detect_backend_host_async().await
    } else {
        detect_backend_native()
    }
}

fn detect_backend_native() -> Option<GsrBackend> {
    if let Some(cli_path) = find_executable("gsr-ui-cli") {
        let ui_path = find_executable("gsr-ui").unwrap_or_else(|| PathBuf::from("gsr-ui"));
        return Some(GsrBackend::Native { cli_path, ui_path });
    }

    if find_executable("flatpak").is_some() && is_flatpak_installed(FLATPAK_APP_ID) {
        return Some(GsrBackend::Flatpak);
    }

    None
}

const HOST_DETECT_BACKEND_SH: &str = r#"
if command -v gsr-ui-cli >/dev/null 2>&1; then
  printf 'native\t%s\t%s\n' "$(command -v gsr-ui-cli)" "$(command -v gsr-ui || echo gsr-ui)"
elif [ -x /usr/bin/gsr-ui-cli ]; then
  printf 'native\t/usr/bin/gsr-ui-cli\t%s\n' "$([ -x /usr/bin/gsr-ui ] && echo /usr/bin/gsr-ui || echo gsr-ui)"
elif [ -x /usr/local/bin/gsr-ui-cli ]; then
  printf 'native\t/usr/local/bin/gsr-ui-cli\t%s\n' "$([ -x /usr/local/bin/gsr-ui ] && echo /usr/local/bin/gsr-ui || echo gsr-ui)"
elif command -v flatpak >/dev/null 2>&1 && { [ -d /var/lib/flatpak/app/com.dec05eba.gpu_screen_recorder ] || [ -d "${XDG_DATA_HOME:-$HOME/.local/share}/flatpak/app/com.dec05eba.gpu_screen_recorder" ]; }; then
  printf 'flatpak\n'
fi
"#;

fn detect_backend_host_sync() -> Option<GsrBackend> {
    let output = runtime::host_command_std("sh", &["-c", HOST_DETECT_BACKEND_SH])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_backend_probe(&String::from_utf8_lossy(&output.stdout))
}

async fn detect_backend_host_async() -> Option<GsrBackend> {
    let output = runtime::host_command("sh", &["-c", HOST_DETECT_BACKEND_SH])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_backend_probe(&String::from_utf8_lossy(&output.stdout))
}

fn parse_backend_probe(output: &str) -> Option<GsrBackend> {
    let line = output.lines().next()?.trim();
    if line == "flatpak" {
        return Some(GsrBackend::Flatpak);
    }
    let mut parts = line.split('\t');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("native"), Some(cli), ui) if !cli.is_empty() => Some(GsrBackend::Native {
            cli_path: PathBuf::from(cli),
            ui_path: PathBuf::from(ui.filter(|s| !s.is_empty()).unwrap_or("gsr-ui")),
        }),
        _ => None,
    }
}

fn find_executable(name: &str) -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    for fallback_dir in ["/usr/bin", "/usr/local/bin"] {
        let candidate = Path::new(fallback_dir).join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }

    None
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

fn is_flatpak_installed(app_id: &str) -> bool {
    let system_dir = Path::new("/var/lib/flatpak/app").join(app_id);
    if system_dir.exists() {
        return true;
    }

    let user_data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")));

    user_data
        .map(|dir| dir.join("flatpak/app").join(app_id).exists())
        .unwrap_or(false)
}

/// Inspect `/proc` for active `gsr-ui` and `gpu-screen-recorder` processes owned by the current UID.
/// In Flatpak sandbox mode, runs a single shot of the host monitor via `flatpak-spawn --host`.
#[must_use]
pub fn poll_gsr_status() -> GsrStatus {
    if runtime::use_host_bridge() {
        return poll_gsr_status_host_sync();
    }
    poll_gsr_status_native()
}

pub async fn poll_gsr_status_async() -> GsrStatus {
    if runtime::use_host_bridge() {
        let output = runtime::host_command("python3", &["-c", HOST_PROC_WATCHER_PY, "--once"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .await;

        if let Ok(out) = output
            && out.status.success()
            && let Some(parsed) = String::from_utf8_lossy(&out.stdout)
                .lines()
                .find_map(parse_status_line)
        {
            return parsed;
        }

        GsrStatus {
            is_installed: detect_backend_async().await.is_some(),
            ui_running: false,
            is_recording: false,
        }
    } else {
        poll_gsr_status_native()
    }
}

fn poll_gsr_status_host_sync() -> GsrStatus {
    let output = runtime::host_command_std("python3", &["-c", HOST_PROC_WATCHER_PY, "--once"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();

    if let Ok(out) = output
        && out.status.success()
        && let Some(parsed) = String::from_utf8_lossy(&out.stdout)
            .lines()
            .find_map(parse_status_line)
    {
        return parsed;
    }

    GsrStatus {
        is_installed: detect_backend_host_sync().is_some(),
        ui_running: false,
        is_recording: false,
    }
}

fn poll_gsr_status_native() -> GsrStatus {
    let current_uid = rustix::process::getuid().as_raw();
    let backend_installed = detect_backend_native().is_some();

    let mut ui_running = false;
    let mut is_recording = false;

    let Ok(entries) = fs::read_dir("/proc") else {
        return GsrStatus {
            is_installed: backend_installed,
            ui_running: false,
            is_recording: false,
        };
    };

    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if !name_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name_str.parse::<u32>() else {
            continue;
        };

        let proc_dir = entry.path();
        let Ok(meta) = fs::metadata(&proc_dir) else {
            continue;
        };
        if meta.uid() != current_uid {
            continue;
        }

        let Ok(comm_raw) = fs::read_to_string(proc_dir.join("comm")) else {
            continue;
        };
        let comm = comm_raw.trim();

        if comm == "gsr-ui" {
            ui_running = true;
            continue;
        }

        // Linux truncates /proc/<pid>/comm to 15 bytes ("gpu-screen-reco").
        if comm.starts_with("gpu-screen-rec") {
            let Some(args) = read_cmdline(&proc_dir) else {
                continue;
            };
            let is_gsr_bin = args
                .first()
                .and_then(|a| Path::new(a).file_name())
                .and_then(OsStr::to_str)
                .is_some_and(|bin| bin == "gpu-screen-recorder");

            if is_gsr_bin && classify_gsr_recording(&args, pid) {
                is_recording = true;
            }
        }
    }

    GsrStatus {
        is_installed: backend_installed || ui_running || is_recording,
        ui_running,
        is_recording,
    }
}

fn read_cmdline(proc_dir: &Path) -> Option<Vec<String>> {
    let bytes = fs::read(proc_dir.join("cmdline")).ok()?;
    let args: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect();
    if args.is_empty() { None } else { Some(args) }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedGsrArgs {
    has_replay: bool,
    has_info_flag: bool,
    o_path: Option<String>,
    ro_dir: Option<String>,
}

fn parse_gsr_args(args: &[String]) -> ParsedGsrArgs {
    let mut parsed = ParsedGsrArgs::default();
    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-r" => {
                parsed.has_replay = true;
                if i + 1 < args.len() {
                    i += 1;
                }
            }
            "-o" => {
                if i + 1 < args.len() {
                    parsed.o_path = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            "-ro" => {
                if i + 1 < args.len() {
                    parsed.ro_dir = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            "--help"
            | "-h"
            | "--version"
            | "--info"
            | "--list-capture-options"
            | "--list-monitors"
            | "--list-audio-devices"
            | "--list-application-audio"
            | "--list-v4l2-devices" => {
                parsed.has_info_flag = true;
            }
            _ => {}
        }
        i += 1;
    }
    parsed
}

fn has_image_extension(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".webp", ".jxl", ".bmp"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn classify_gsr_recording(args: &[String], pid: u32) -> bool {
    let parsed = parse_gsr_args(args);
    if parsed.has_info_flag {
        return false;
    }

    let is_stream = parsed
        .o_path
        .as_deref()
        .is_some_and(|target| target.contains("://"));
    let is_image = parsed.o_path.as_deref().is_some_and(has_image_extension);

    if parsed.has_replay || is_stream {
        // In replay or streaming mode, `gpu-screen-recorder` keeps running even when idle.
        // Active regular recording is signaled by an open writable FD inside `-ro <dir>`.
        let Some(ro_dir) = parsed.ro_dir.as_deref() else {
            return false;
        };
        return has_writable_recording_fd(pid, Path::new(ro_dir));
    }

    // Standalone regular recording process (spawned only while recording).
    !is_image && parsed.o_path.is_some()
}

fn has_writable_recording_fd(pid: u32, ro_dir: &Path) -> bool {
    let fd_dir = PathBuf::from(format!("/proc/{pid}/fd"));
    let fdinfo_dir = PathBuf::from(format!("/proc/{pid}/fdinfo"));
    let Ok(entries) = fs::read_dir(&fd_dir) else {
        return false;
    };

    let ro_canonical = fs::canonicalize(ro_dir).unwrap_or_else(|_| ro_dir.to_path_buf());

    for entry in entries.flatten() {
        let fd_name = entry.file_name();
        let Ok(target) = fs::read_link(entry.path()) else {
            continue;
        };
        if !target.is_absolute() {
            continue;
        }

        let Some(target_str) = target.to_str() else {
            continue;
        };
        if target_str.starts_with("/dev/")
            || target_str.starts_with("/proc/")
            || target_str.starts_with("/sys/")
            || target_str.starts_with("/memfd:")
            || target_str.to_ascii_lowercase().ends_with(".gsr")
            || has_image_extension(target_str)
        {
            continue;
        }

        // Exclude transient replay buffer saves/chunks if `-o` and `-ro` share a directory.
        let is_replay_artifact = target
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| {
                name.starts_with("Replay_")
                    || name.contains("_Replay_")
                    || name.starts_with("gsr-replay-")
            });
        if is_replay_artifact {
            continue;
        }

        let in_ro_dir = target.starts_with(ro_dir)
            || fs::canonicalize(&target)
                .map(|c| c.starts_with(&ro_canonical))
                .unwrap_or(false);
        if !in_ro_dir {
            continue;
        }

        if fd_is_writable(&fdinfo_dir.join(&fd_name)) {
            return true;
        }
    }

    false
}

fn fd_is_writable(fdinfo_path: &Path) -> bool {
    let Ok(content) = fs::read_to_string(fdinfo_path) else {
        return false;
    };
    parse_fdinfo_writable(&content)
}

fn parse_fdinfo_writable(content: &str) -> bool {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("flags:") {
            let trimmed = rest.trim();
            if let Ok(flags) = u32::from_str_radix(trimmed, 8) {
                // O_RDONLY == 0, O_WRONLY == 1, O_RDWR == 2
                return (flags & 0o3) != 0;
            }
        }
    }
    false
}

fn parse_status_line(line: &str) -> Option<GsrStatus> {
    let mut parts = line.split_whitespace();
    if parts.next()? != "STATUS" {
        return None;
    }
    let installed = parts.next()? == "1";
    let ui_running = parts.next()? == "1";
    let is_recording = parts.next()? == "1";
    Some(GsrStatus {
        is_installed: installed,
        ui_running,
        is_recording,
    })
}

/// Async stream that emits `GsrStatus` whenever GSR state changes.
/// - Native mode: D-Bus `StatusNotifierItem.NewIcon` wakeups + 350ms Rust `/proc` check.
/// - Flatpak mode: single persistent host watcher via `flatpak-spawn --host --watch-bus`.
pub fn status_subscription() -> impl futures::Stream<Item = GsrStatus> {
    cosmic::iced::stream::channel(
        16,
        |mut sender: futures::channel::mpsc::Sender<GsrStatus>| async move {
            if runtime::use_host_bridge() {
                run_host_watcher_loop(&mut sender).await;
            } else {
                run_native_watcher_loop(&mut sender).await;
            }
        },
    )
}

async fn run_native_watcher_loop(sender: &mut futures::channel::mpsc::Sender<GsrStatus>) {
    use futures::SinkExt;

    let mut last = poll_gsr_status_native();
    let _ = sender.send(last).await;

    let mut sni_stream = connect_sni_wakeup_stream().await;
    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            msg = next_sni_event(&mut sni_stream) => {
                if msg.is_none() {
                    sni_stream = None;
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
        }

        let current = poll_gsr_status_native();
        if current != last {
            last = current;
            if sender.send(current).await.is_err() {
                break;
            }
        }
    }
}

async fn run_host_watcher_loop(sender: &mut futures::channel::mpsc::Sender<GsrStatus>) {
    use futures::SinkExt;

    let mut last: Option<GsrStatus> = None;

    loop {
        let child_res = runtime::host_watch_command("python3", &["-u", "-c", HOST_PROC_WATCHER_PY])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();

        match child_res {
            Ok(mut child) => {
                if let Some(stdout) = child.stdout.take() {
                    let mut lines = BufReader::new(stdout).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if let Some(status) = parse_status_line(&line)
                            && last != Some(status)
                        {
                            last = Some(status);
                            if sender.send(status).await.is_err() {
                                let _ = child.kill().await;
                                return;
                            }
                        }
                    }
                }
                let _ = child.wait().await;
            }
            Err(err) => {
                eprintln!("cosmic-ext-applet-gsr: host watcher failed to start: {err}");
            }
        }

        // Backoff before restarting the host watcher if it exited unexpectedly.
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn connect_sni_wakeup_stream() -> Option<(zbus::Connection, zbus::MessageStream)> {
    let conn = zbus::Connection::session().await.ok()?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.kde.StatusNotifierItem")
        .member("NewIcon")
        .build()
        .ok()?;
    let stream = zbus::MessageStream::for_match_rule(rule, &conn, None)
        .await
        .ok()?;
    Some((conn, stream))
}

async fn next_sni_event(stream: &mut Option<(zbus::Connection, zbus::MessageStream)>) -> Option<()> {
    match stream {
        Some((_, s)) => s.next().await.map(|_| ()),
        None => futures::future::pending().await,
    }
}

/// Run an action against `gsr-ui-cli`.
pub async fn perform_action(action: GsrAction) -> Result<(), String> {
    let Some(backend) = detect_backend_async().await else {
        return Err("GPU Screen Recorder UI (gsr-ui-cli) was not found".to_string());
    };

    // Wait briefly for the COSMIC applet popup surface to close before capturing screenshots.
    if matches!(
        action,
        GsrAction::ScreenshotMonitor | GsrAction::ScreenshotRegion
    ) {
        tokio::time::sleep(Duration::from_millis(180)).await;
    }

    if matches!(action, GsrAction::StartUi) {
        return ensure_ui_running(&backend).await;
    }

    if !is_cli_running(&backend).await {
        if matches!(action, GsrAction::SaveReplay) {
            return Err("GPU Screen Recorder UI is not running".to_string());
        }
        ensure_ui_running(&backend).await?;
    }

    let cli_cmd = match action {
        GsrAction::ToggleRecord {
            currently_recording: true,
        } => "stop-record",
        GsrAction::ToggleRecord {
            currently_recording: false,
        } => "start-record",
        GsrAction::SaveReplay => "replay-save",
        GsrAction::ScreenshotMonitor => "take-screenshot",
        GsrAction::ScreenshotRegion => "take-screenshot-region",
        GsrAction::StartUi => unreachable!(),
    };

    run_cli(&backend, cli_cmd).await
}

async fn is_cli_running(backend: &GsrBackend) -> bool {
    let mut cmd = build_cli_command(backend, "status");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success())
}

async fn ensure_ui_running(backend: &GsrBackend) -> Result<(), String> {
    if is_cli_running(backend).await {
        return Ok(());
    }

    match backend {
        GsrBackend::Native { ui_path, .. } => {
            let ui_str = ui_path.to_string_lossy();
            runtime::spawn_host_detached(ui_str.as_ref(), &["launch-hide-announce"]).await?;
        }
        GsrBackend::Flatpak => {
            runtime::spawn_host_detached("flatpak", &["run", FLATPAK_APP_ID, "launch-hide-announce"])
                .await?;
        }
    }

    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(150)).await;
        if is_cli_running(backend).await {
            return Ok(());
        }
    }

    Err("Timed out waiting for gsr-ui to become ready".to_string())
}

async fn run_cli(backend: &GsrBackend, subcommand: &str) -> Result<(), String> {
    let mut cmd = build_cli_command(backend, subcommand);
    let output = cmd
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|err| format!("Failed to run gsr-ui-cli {subcommand}: {err}"))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("exit code {}", output.status)
        };
        Err(detail)
    }
}

fn build_cli_command(backend: &GsrBackend, subcommand: &str) -> Command {
    match backend {
        GsrBackend::Native { cli_path, .. } => {
            let cli_str = cli_path.to_string_lossy();
            if runtime::use_host_bridge() {
                runtime::host_command(cli_str.as_ref(), &[subcommand])
            } else {
                let mut cmd = Command::new(cli_path);
                cmd.arg(subcommand);
                cmd
            }
        }
        GsrBackend::Flatpak => {
            let args = ["run", "--command=gsr-ui-cli", FLATPAK_APP_ID, subcommand];
            if runtime::use_host_bridge() {
                runtime::host_command("flatpak", &args)
            } else {
                let mut cmd = Command::new("flatpak");
                cmd.args(args);
                cmd
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_replay_with_ro() {
        let args = vec![
            "gpu-screen-recorder".into(),
            "-w".into(),
            "eDP-1".into(),
            "-r".into(),
            "30".into(),
            "-o".into(),
            "/home/user/Videos/Clips".into(),
            "-ro".into(),
            "/home/user/Videos/Records".into(),
        ];
        let parsed = parse_gsr_args(&args);
        assert!(parsed.has_replay);
        assert!(!parsed.has_info_flag);
        assert_eq!(parsed.o_path.as_deref(), Some("/home/user/Videos/Clips"));
        assert_eq!(parsed.ro_dir.as_deref(), Some("/home/user/Videos/Records"));
    }

    #[test]
    fn standalone_recording_detected() {
        let args = vec![
            "/usr/bin/gpu-screen-recorder".into(),
            "-w".into(),
            "screen".into(),
            "-o".into(),
            "/home/user/Videos/Video_2026-12-09.mp4".into(),
        ];
        assert!(classify_gsr_recording(&args, 0));
    }

    #[test]
    fn flatpak_gsr_recording_detected() {
        let args = vec![
            "/app/bin/gpu-screen-recorder".into(),
            "-w".into(),
            "screen".into(),
            "-o".into(),
            "/home/user/Videos/Video_2026-12-09.mp4".into(),
        ];
        assert!(classify_gsr_recording(&args, 0));
    }

    #[test]
    fn stream_without_ro_not_marked_as_recording() {
        let args = vec![
            "gpu-screen-recorder".into(),
            "-w".into(),
            "screen".into(),
            "-o".into(),
            "rtmp://live.twitch.tv/app/key".into(),
        ];
        assert!(!classify_gsr_recording(&args, 0));
    }

    #[test]
    fn image_capture_not_treated_as_recording() {
        let args = vec![
            "gpu-screen-recorder".into(),
            "-w".into(),
            "screen".into(),
            "-o".into(),
            "/home/user/Pictures/Screenshot.png".into(),
        ];
        assert!(!classify_gsr_recording(&args, 0));
    }

    #[test]
    fn info_invocation_ignored() {
        let args = vec![
            "gpu-screen-recorder".into(),
            "--list-monitors".into(),
        ];
        assert!(!classify_gsr_recording(&args, 0));
    }

    #[test]
    fn parse_fdinfo_flags_octal() {
        assert!(parse_fdinfo_writable("pos:\t1024\nflags:\t02100001\nmnt_id:\t64\n"));
        assert!(parse_fdinfo_writable("pos:\t0\nflags:\t0100002\n"));
        assert!(!parse_fdinfo_writable("pos:\t0\nflags:\t0100000\n"));
        assert!(!parse_fdinfo_writable("pos:\t0\n"));
    }

    #[test]
    fn parse_host_status_lines() {
        assert_eq!(
            parse_status_line("STATUS 1 1 0"),
            Some(GsrStatus {
                is_installed: true,
                ui_running: true,
                is_recording: false,
            })
        );
        assert_eq!(
            parse_status_line("STATUS 1 1 1"),
            Some(GsrStatus {
                is_installed: true,
                ui_running: true,
                is_recording: true,
            })
        );
        assert_eq!(parse_status_line("GARBAGE"), None);
    }

    #[test]
    fn parse_host_backend_probes() {
        assert_eq!(
            parse_backend_probe("native\t/usr/bin/gsr-ui-cli\t/usr/bin/gsr-ui\n"),
            Some(GsrBackend::Native {
                cli_path: PathBuf::from("/usr/bin/gsr-ui-cli"),
                ui_path: PathBuf::from("/usr/bin/gsr-ui"),
            })
        );
        assert_eq!(parse_backend_probe("flatpak\n"), Some(GsrBackend::Flatpak));
        assert_eq!(parse_backend_probe(""), None);
    }
}
