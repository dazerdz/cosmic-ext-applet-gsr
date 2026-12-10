// SPDX-License-Identifier: GPL-3.0-only

//! Bridge to GPU Screen Recorder (`gsr-ui` / `gsr-ui-cli`) and `/proc` + D-Bus + `inotify` status monitor.
//! Supports both native host execution and sandboxed Flatpak execution via `flatpak-spawn --host`.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cosmic::iced::futures::{self, SinkExt, StreamExt};
use notify::event::{AccessKind, AccessMode, ModifyKind};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Notify;

use crate::error::AppletError;
use crate::runtime;

const FLATPAK_APP_ID: &str = "com.dec05eba.gpu_screen_recorder";
const BACKEND_CACHE_TTL: Duration = Duration::from_secs(10);
const FULL_SCAN_INTERVAL_WITH_RO: Duration = Duration::from_secs(3);
const FULL_SCAN_INTERVAL_IDLE: Duration = Duration::from_millis(1500);
const CLI_TIMEOUT: Duration = Duration::from_secs(5);
const WATCHER_BACKOFF_INITIAL: Duration = Duration::from_secs(2);
const WATCHER_BACKOFF_MAX: Duration = Duration::from_secs(30);
const SNI_RECONNECT_BACKOFF: Duration = Duration::from_secs(10);

const HOST_WATCHER_PY: &str = include_str!("../scripts/host_watcher.py");

static BACKEND_CACHE: OnceLock<Mutex<Option<(Instant, Option<GsrBackend>)>>> = OnceLock::new();
static NATIVE_WATCHER_WAKEUP: OnceLock<Notify> = OnceLock::new();

fn native_wakeup() -> &'static Notify {
    NATIVE_WATCHER_WAKEUP.get_or_init(Notify::new)
}

/// Signal the native status monitor to re-check state immediately.
pub fn notify_native_watcher() {
    if !runtime::use_host_bridge() {
        native_wakeup().notify_one();
    }
}

fn backend_cache() -> &'static Mutex<Option<(Instant, Option<GsrBackend>)>> {
    BACKEND_CACHE.get_or_init(|| Mutex::new(None))
}

fn invalidate_backend_cache() {
    if let Ok(mut guard) = backend_cache().lock() {
        *guard = None;
    }
}

fn current_uid() -> u32 {
    fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0)
}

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

async fn detect_backend_cached_async() -> Option<GsrBackend> {
    if let Ok(guard) = backend_cache().lock()
        && let Some((ts, ref cached)) = *guard
        && ts.elapsed() < BACKEND_CACHE_TTL
    {
        return cached.clone();
    }

    let fresh = if runtime::use_host_bridge() {
        detect_backend_host_async().await
    } else {
        tokio::task::spawn_blocking(detect_backend_native)
            .await
            .ok()
            .flatten()
    };

    if let Ok(mut guard) = backend_cache().lock() {
        *guard = Some((Instant::now(), fresh.clone()));
    }
    fresh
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

fn detect_backend_host_sync() -> Option<GsrBackend> {
    let output = runtime::host_command_std("python3", &["-c", HOST_WATCHER_PY, "--detect-backend"])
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
    let future = runtime::host_command("python3", &["-c", HOST_WATCHER_PY, "--detect-backend"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let output = tokio::time::timeout(CLI_TIMEOUT, future)
        .await
        .ok()?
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
    let mut scanner = NativeProcScanner::new();
    scanner.poll(true).0
}

/// Async version of `poll_gsr_status` safe to call from UI tasks without blocking the executor.
pub async fn poll_gsr_status_async() -> GsrStatus {
    if runtime::use_host_bridge() {
        let future = runtime::host_command("python3", &["-c", HOST_WATCHER_PY, "--once"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();

        if let Ok(Ok(out)) = tokio::time::timeout(CLI_TIMEOUT, future).await
            && out.status.success()
            && let Some(parsed) = String::from_utf8_lossy(&out.stdout)
                .lines()
                .find_map(parse_status_line)
        {
            return parsed;
        }

        GsrStatus {
            is_installed: detect_backend_cached_async().await.is_some(),
            ui_running: false,
            is_recording: false,
        }
    } else {
        tokio::task::spawn_blocking(|| {
            let mut scanner = NativeProcScanner::new();
            scanner.poll(true).0
        })
        .await
        .unwrap_or_default()
    }
}

fn poll_gsr_status_host_sync() -> GsrStatus {
    let output = runtime::host_command_std("python3", &["-c", HOST_WATCHER_PY, "--once"])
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

/// Cached `/proc` scanner for native execution that avoids scanning all PIDs and `$PATH`
/// on every wakeup.
struct NativeProcScanner {
    uid: u32,
    backend_installed: bool,
    last_backend_check: Option<Instant>,
    last_full_scan: Option<Instant>,
    ui_pid: Option<u32>,
    gsr_pids: Vec<u32>,
    active_ro_dir: Option<PathBuf>,
}

impl NativeProcScanner {
    fn new() -> Self {
        Self {
            uid: current_uid(),
            backend_installed: false,
            last_backend_check: None,
            last_full_scan: None,
            ui_pid: None,
            gsr_pids: Vec::new(),
            active_ro_dir: None,
        }
    }

    fn poll(&mut self, force_full: bool) -> (GsrStatus, Option<PathBuf>) {
        if force_full
            || self
                .last_backend_check
                .is_none_or(|t| t.elapsed() >= BACKEND_CACHE_TTL)
        {
            self.backend_installed = detect_backend_native().is_some();
            self.last_backend_check = Some(Instant::now());
        }

        let rescan_interval = if !self.gsr_pids.is_empty() || self.active_ro_dir.is_some() {
            FULL_SCAN_INTERVAL_WITH_RO
        } else {
            FULL_SCAN_INTERVAL_IDLE
        };

        if !force_full
            && self
                .last_full_scan
                .is_some_and(|t| t.elapsed() < rescan_interval)
            && let Some((ui_running, is_recording, ro_dir)) = self.poll_cached_pids()
        {
            self.active_ro_dir = ro_dir.clone();
            let status = GsrStatus {
                is_installed: self.backend_installed || ui_running || is_recording,
                ui_running,
                is_recording,
            };
            return (status, ro_dir);
        }

        self.full_scan()
    }

    fn poll_cached_pids(&self) -> Option<(bool, bool, Option<PathBuf>)> {
        let ui_running = match self.ui_pid {
            Some(pid) => match inspect_pid(pid, self.uid) {
                Some(ProcRole::Ui) => true,
                _ => return None,
            },
            None => false,
        };

        let mut is_recording = false;
        let mut ro_dir = None;

        for &pid in &self.gsr_pids {
            match inspect_pid(pid, self.uid) {
                Some(ProcRole::Gsr {
                    recording,
                    ro_dir: proc_ro,
                }) => {
                    if recording {
                        is_recording = true;
                    }
                    if ro_dir.is_none() {
                        ro_dir = proc_ro;
                    }
                }
                _ => return None,
            }
        }

        Some((ui_running, is_recording, ro_dir))
    }

    fn full_scan(&mut self) -> (GsrStatus, Option<PathBuf>) {
        let mut ui_pid = None;
        let mut gsr_pids = Vec::new();
        let mut is_recording = false;
        let mut ro_dir = None;

        if let Ok(entries) = fs::read_dir("/proc") {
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

                match inspect_pid(pid, self.uid) {
                    Some(ProcRole::Ui) => {
                        ui_pid = Some(pid);
                    }
                    Some(ProcRole::Gsr {
                        recording,
                        ro_dir: proc_ro,
                    }) => {
                        gsr_pids.push(pid);
                        if recording {
                            is_recording = true;
                        }
                        if ro_dir.is_none() {
                            ro_dir = proc_ro;
                        }
                    }
                    None => {}
                }
            }
        }

        self.ui_pid = ui_pid;
        self.gsr_pids = gsr_pids;
        self.active_ro_dir = ro_dir.clone();
        self.last_full_scan = Some(Instant::now());

        let ui_running = ui_pid.is_some();
        let status = GsrStatus {
            is_installed: self.backend_installed || ui_running || is_recording,
            ui_running,
            is_recording,
        };
        (status, ro_dir)
    }
}

enum ProcRole {
    Ui,
    Gsr {
        recording: bool,
        ro_dir: Option<PathBuf>,
    },
}

fn inspect_pid(pid: u32, current_uid: u32) -> Option<ProcRole> {
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    let meta = fs::metadata(&proc_dir).ok()?;
    if meta.uid() != current_uid {
        return None;
    }

    let comm_raw = fs::read_to_string(proc_dir.join("comm")).ok()?;
    let comm = comm_raw.trim();

    if comm == "gsr-ui" {
        return Some(ProcRole::Ui);
    }

    // Linux truncates /proc/<pid>/comm to 15 bytes ("gpu-screen-reco").
    if comm.starts_with("gpu-screen-rec") {
        let args = read_cmdline(&proc_dir)?;
        let is_gsr_bin = args
            .first()
            .and_then(|a| Path::new(a).file_name())
            .and_then(OsStr::to_str)
            .is_some_and(|bin| bin == "gpu-screen-recorder");
        if is_gsr_bin {
            let parsed = parse_gsr_args(&args);
            let ro_dir = parsed.ro_dir.as_deref().map(PathBuf::from);
            let recording = classify_parsed_gsr(&parsed, pid);
            return Some(ProcRole::Gsr { recording, ro_dir });
        }
    }

    None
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

fn has_media_extension(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".mp4", ".mkv", ".mov", ".webm", ".flv", ".ts", ".avi", ".m4v", ".mp3", ".ogg", ".opus",
        ".flac",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn strip_deleted_suffix(target: &str) -> &str {
    target.strip_suffix(" (deleted)").unwrap_or(target)
}

fn is_portal_doc_dir(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|s| s.starts_with("/run/user/") && s.contains("/doc/"))
}

#[cfg(test)]
fn classify_gsr_recording(args: &[String], pid: u32) -> bool {
    let parsed = parse_gsr_args(args);
    classify_parsed_gsr(&parsed, pid)
}

fn classify_parsed_gsr(parsed: &ParsedGsrArgs, pid: u32) -> bool {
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

fn is_recording_fd_target(raw_target: &str, ro_dir: &Path, ro_canonical: &Path) -> bool {
    let clean = strip_deleted_suffix(raw_target);
    let target = Path::new(clean);
    if !target.is_absolute() {
        return false;
    }

    if clean.starts_with("/dev/")
        || clean.starts_with("/proc/")
        || clean.starts_with("/sys/")
        || clean.starts_with("/memfd:")
        || clean.to_ascii_lowercase().ends_with(".gsr")
        || has_image_extension(clean)
    {
        return false;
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
        return false;
    }

    let in_ro_dir = target.starts_with(ro_dir)
        || fs::canonicalize(target)
            .map(|c| c.starts_with(ro_canonical))
            .unwrap_or(false);

    if in_ro_dir {
        return true;
    }

    // Flatpak GSR using XDG Document Portal passes `/run/user/<uid>/doc/<id>/...` as `-ro`,
    // while `/proc/<pid>/fd` on the host resolves to the real backing path on disk.
    is_portal_doc_dir(ro_dir)
        && has_media_extension(clean)
        && !clean.starts_with("/tmp/")
        && !clean.starts_with("/var/tmp/")
        && !clean.starts_with("/run/")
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
        let Some(target_str) = target.to_str() else {
            continue;
        };
        if !is_recording_fd_target(target_str, ro_dir, &ro_canonical) {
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
    const O_PATH: u32 = 0o10000000;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("flags:") {
            let trimmed = rest.trim();
            if let Ok(flags) = u32::from_str_radix(trimmed, 8) {
                // O_RDONLY == 0, O_WRONLY == 1, O_RDWR == 2; mode 3 and O_PATH are not writable.
                return matches!(flags & 0o3, 1 | 2) && (flags & O_PATH) == 0;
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
/// - Native mode: `inotify` on `-ro` + filtered D-Bus `StatusNotifierItem.NewIcon` + cached `/proc` checks on `spawn_blocking`.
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

struct RoDirectoryWatcher {
    watcher: Option<RecommendedWatcher>,
    watched_dir: Option<PathBuf>,
}

impl RoDirectoryWatcher {
    fn new(tx: tokio::sync::mpsc::Sender<()>) -> Self {
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res
                && is_relevant_ro_event(&event.kind)
            {
                let _ = tx.try_send(());
            }
        })
        .ok();

        Self {
            watcher,
            watched_dir: None,
        }
    }

    fn sync_dir(&mut self, next_dir: Option<&PathBuf>) {
        if self.watched_dir.as_ref() == next_dir {
            return;
        }
        let Some(watcher) = self.watcher.as_mut() else {
            return;
        };
        if let Some(prev) = self.watched_dir.take() {
            let _ = watcher.unwatch(&prev);
        }
        if let Some(dir) = next_dir
            && dir.is_dir()
            && watcher.watch(dir, RecursiveMode::Recursive).is_ok()
        {
            self.watched_dir = Some(dir.clone());
        }
    }
}

fn is_relevant_ro_event(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(ModifyKind::Name(_))
            | EventKind::Access(AccessKind::Close(AccessMode::Write))
    )
}

async fn run_native_watcher_loop(sender: &mut futures::channel::mpsc::Sender<GsrStatus>) {
    let scanner = Arc::new(Mutex::new(NativeProcScanner::new()));
    let (ro_tx, mut ro_rx) = tokio::sync::mpsc::channel::<()>(8);
    let mut ro_watcher = RoDirectoryWatcher::new(ro_tx);

    let (mut last, initial_ro) = poll_scanner_blocking(&scanner, true).await;
    ro_watcher.sync_dir(initial_ro.as_ref());
    if sender.send(last).await.is_err() {
        return;
    }

    let mut sni_stream = connect_sni_wakeup_stream().await;
    let mut ignored_sni_senders: HashSet<String> = HashSet::new();
    let mut next_sni_reconnect = Instant::now() + SNI_RECONNECT_BACKOFF;

    let mut ticker = tokio::time::interval(FULL_SCAN_INTERVAL_IDLE);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        let mut force_full = false;

        tokio::select! {
            _ = ticker.tick() => {
                if sni_stream.is_none() && Instant::now() >= next_sni_reconnect {
                    sni_stream = connect_sni_wakeup_stream().await;
                    next_sni_reconnect = Instant::now() + SNI_RECONNECT_BACKOFF;
                }
            }
            _ = native_wakeup().notified() => {
                force_full = true;
            }
            Some(()) = ro_rx.recv() => {
                tokio::time::sleep(Duration::from_millis(60)).await;
                while ro_rx.try_recv().is_ok() {}
            }
            msg_opt = next_sni_message(&mut sni_stream) => {
                match msg_opt {
                    None => {
                        sni_stream = None;
                        ignored_sni_senders.clear();
                        next_sni_reconnect = Instant::now() + SNI_RECONNECT_BACKOFF;
                        continue;
                    }
                    Some(msg) => {
                        let ignore = match (&sni_stream, msg.header().sender(), msg.header().path()) {
                            (Some((conn, _)), Some(sender_name), Some(obj_path)) => {
                                should_ignore_sni_sender(
                                    conn,
                                    sender_name.as_str(),
                                    obj_path.as_str(),
                                    &mut ignored_sni_senders,
                                )
                                .await
                            }
                            _ => false,
                        };
                        if ignore {
                            continue;
                        }
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        drain_sni_stream(&mut sni_stream);
                        force_full = true;
                    }
                }
            }
        }

        let (current, ro_dir) = poll_scanner_blocking(&scanner, force_full).await;
        ro_watcher.sync_dir(ro_dir.as_ref());

        if current != last {
            last = current;
            if sender.send(current).await.is_err() {
                break;
            }
        }
    }
}

async fn poll_scanner_blocking(
    scanner: &Arc<Mutex<NativeProcScanner>>,
    force_full: bool,
) -> (GsrStatus, Option<PathBuf>) {
    let scanner = Arc::clone(scanner);
    tokio::task::spawn_blocking(move || {
        scanner
            .lock()
            .map(|mut guard| guard.poll(force_full))
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default()
}

async fn run_host_watcher_loop(sender: &mut futures::channel::mpsc::Sender<GsrStatus>) {
    let mut last: Option<GsrStatus> = None;
    let mut backoff = WATCHER_BACKOFF_INITIAL;

    loop {
        let started_at = Instant::now();
        let mut received_valid_status = false;

        let child_res = runtime::host_watch_command("python3", &["-u", "-c", HOST_WATCHER_PY])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn();

        match child_res {
            Ok(mut child) => {
                let stderr_handle = child.stderr.take().map(|mut err_pipe| {
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut limited = (&mut err_pipe).take(4096);
                        let _ = limited.read_to_end(&mut buf).await;
                        String::from_utf8_lossy(&buf).trim().to_string()
                    })
                });

                if let Some(stdout) = child.stdout.take() {
                    let mut lines = BufReader::new(stdout).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if let Some(status) = parse_status_line(&line) {
                            received_valid_status = true;
                            if last != Some(status) {
                                last = Some(status);
                                if sender.send(status).await.is_err() {
                                    let _ = child.kill().await;
                                    return;
                                }
                            }
                        }
                    }
                }
                let status = child.wait().await;
                let stderr_msg = match stderr_handle {
                    Some(handle) => handle.await.unwrap_or_default(),
                    None => String::new(),
                };
                if !stderr_msg.is_empty() {
                    eprintln!("cosmic-ext-applet-gsr: host watcher stderr: {stderr_msg}");
                } else if let Ok(exit_status) = status
                    && !exit_status.success()
                {
                    eprintln!("cosmic-ext-applet-gsr: host watcher exited with {exit_status}");
                }
            }
            Err(err) => {
                eprintln!("cosmic-ext-applet-gsr: host watcher failed to start: {err}");
            }
        }

        if received_valid_status || started_at.elapsed() >= Duration::from_secs(10) {
            backoff = WATCHER_BACKOFF_INITIAL;
        } else {
            backoff = (backoff * 2).min(WATCHER_BACKOFF_MAX);
        }

        tokio::time::sleep(backoff).await;
    }
}

async fn connect_sni_wakeup_stream() -> Option<(zbus::Connection, zbus::MessageStream)> {
    let conn = zbus::Connection::session().await.ok()?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.kde.StatusNotifierItem")
        .ok()?
        .member("NewIcon")
        .ok()?
        .build();
    let stream = zbus::MessageStream::for_match_rule(rule, &conn, None)
        .await
        .ok()?;
    Some((conn, stream))
}

async fn next_sni_message(
    stream: &mut Option<(zbus::Connection, zbus::MessageStream)>,
) -> Option<zbus::Message> {
    match stream {
        Some((_, s)) => match s.next().await {
            Some(Ok(msg)) => Some(msg),
            Some(Err(_)) | None => None,
        },
        None => futures::future::pending().await,
    }
}

fn drain_sni_stream(stream: &mut Option<(zbus::Connection, zbus::MessageStream)>) {
    let Some((_, s)) = stream.as_mut() else {
        return;
    };
    while let Some(Some(_)) = futures::StreamExt::next(s).now_or_never() {}
}

use futures::FutureExt;

async fn should_ignore_sni_sender(
    conn: &zbus::Connection,
    sender: &str,
    path: &str,
    ignored_senders: &mut HashSet<String>,
) -> bool {
    if ignored_senders.contains(sender) {
        return true;
    }

    let reply = tokio::time::timeout(
        Duration::from_millis(120),
        conn.call_method(
            Some(sender),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.kde.StatusNotifierItem", "Id"),
        ),
    )
    .await;

    if let Ok(Ok(msg)) = reply
        && let Ok(val) = msg.body().deserialize::<zbus::zvariant::OwnedValue>()
        && let Ok(id_str) = <&str>::try_from(&val)
    {
        let lower = id_str.to_ascii_lowercase();
        let is_gsr = lower.contains("gsr") || lower.contains("gpu-screen-recorder");
        if !is_gsr {
            if ignored_senders.len() >= 64 {
                ignored_senders.clear();
            }
            ignored_senders.insert(sender.to_string());
            return true;
        }
    }

    false
}

/// Run an action against `gsr-ui-cli`.
pub async fn perform_action(action: GsrAction) -> Result<(), AppletError> {
    let Some(backend) = detect_backend_cached_async().await else {
        return Err(AppletError::GsrMissing);
    };

    if matches!(action, GsrAction::StartUi) {
        ensure_ui_running(&backend, true).await?;
        notify_native_watcher();
        return Ok(());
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

    // Wait briefly for the COSMIC applet popup surface to close before capturing screenshots.
    let is_screenshot = matches!(
        action,
        GsrAction::ScreenshotMonitor | GsrAction::ScreenshotRegion
    );
    if is_screenshot {
        tokio::time::sleep(Duration::from_millis(180)).await;
    }

    match run_cli(&backend, cli_cmd).await {
        Ok(()) => {
            notify_native_watcher();
            Ok(())
        }
        Err(first_err) => {
            if is_cli_running(&backend).await {
                invalidate_backend_cache();
                return Err(AppletError::CommandFailed(first_err));
            }

            if matches!(
                action,
                GsrAction::SaveReplay
                    | GsrAction::ToggleRecord {
                        currently_recording: true
                    }
            ) {
                return Err(AppletError::GsrUiNotRunning);
            }

            ensure_ui_running(&backend, false).await?;
            if let Err(retry_err) = run_cli(&backend, cli_cmd).await {
                invalidate_backend_cache();
                return Err(AppletError::CommandFailed(retry_err));
            }
            notify_native_watcher();
            Ok(())
        }
    }
}

async fn is_cli_running(backend: &GsrBackend) -> bool {
    let mut cmd = build_cli_command(backend, "status");
    let future = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    tokio::time::timeout(CLI_TIMEOUT, future)
        .await
        .is_ok_and(|res| res.is_ok_and(|s| s.success()))
}

async fn ensure_ui_running(backend: &GsrBackend, check_first: bool) -> Result<(), AppletError> {
    if check_first && is_cli_running(backend).await {
        return Ok(());
    }

    match backend {
        GsrBackend::Native { ui_path, .. } => {
            let ui_str = ui_path.to_string_lossy();
            runtime::spawn_host_detached(ui_str.as_ref(), &["launch-daemon"])
                .await
                .map_err(AppletError::CommandFailed)?;
        }
        GsrBackend::Flatpak => {
            runtime::spawn_host_detached("flatpak", &["run", FLATPAK_APP_ID, "launch-daemon"])
                .await
                .map_err(AppletError::CommandFailed)?;
        }
    }

    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(150)).await;
        if is_cli_running(backend).await {
            return Ok(());
        }
    }

    Err(AppletError::GsrStartTimeout)
}

async fn run_cli(backend: &GsrBackend, subcommand: &str) -> Result<(), String> {
    let mut cmd = build_cli_command(backend, subcommand);
    let future = cmd.stdin(Stdio::null()).output();
    let output = tokio::time::timeout(CLI_TIMEOUT, future)
        .await
        .map_err(|_| format!("gsr-ui-cli {subcommand} timed out"))?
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
        let args = vec!["gpu-screen-recorder".into(), "--list-monitors".into()];
        assert!(!classify_gsr_recording(&args, 0));
    }

    #[test]
    fn parse_fdinfo_flags_octal_and_opath() {
        assert!(parse_fdinfo_writable("pos:\t1024\nflags:\t02100001\nmnt_id:\t64\n"));
        assert!(parse_fdinfo_writable("pos:\t0\nflags:\t0100002\n"));
        assert!(!parse_fdinfo_writable("pos:\t0\nflags:\t0100000\n"));
        // Mode 3 (ioctl-only) and O_PATH must not count as writable.
        assert!(!parse_fdinfo_writable("pos:\t0\nflags:\t0100003\n"));
        assert!(!parse_fdinfo_writable("pos:\t0\nflags:\t010000001\n"));
        assert!(!parse_fdinfo_writable("pos:\t0\n"));
    }

    #[test]
    fn deleted_gsr_and_images_ignored() {
        let ro = Path::new("/home/user/Videos/Records");
        assert!(!is_recording_fd_target(
            "/home/user/Videos/Records/buffer.gsr (deleted)",
            ro,
            ro,
        ));
        assert!(!is_recording_fd_target(
            "/home/user/Videos/Records/Screenshot.png (deleted)",
            ro,
            ro,
        ));
        assert!(!is_recording_fd_target(
            "/home/user/Videos/Records/Replay_2026.mp4 (deleted)",
            ro,
            ro,
        ));
        assert!(is_recording_fd_target(
            "/home/user/Videos/Records/Video_2026.mp4",
            ro,
            ro,
        ));
    }

    #[test]
    fn portal_doc_ro_dir_matches_host_video_file() {
        let ro = Path::new("/run/user/1000/doc/abcdef12/Records");
        assert!(is_recording_fd_target(
            "/home/user/Videos/Records/Video_2026-12-10.mp4",
            ro,
            ro,
        ));
        assert!(!is_recording_fd_target(
            "/home/user/Videos/Records/Replay_2026-12-10.mp4",
            ro,
            ro,
        ));
        assert!(!is_recording_fd_target(
            "/tmp/shader_cache.bin",
            ro,
            ro,
        ));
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

    #[test]
    fn python_host_watcher_script_valid_and_testable() {
        let py_test = r#"
import importlib.util, os, sys
spec = importlib.util.spec_from_file_location("hw", sys.argv[1])
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
assert mod.is_under_dir("/foo/bar.mp4", "/")
assert mod.is_under_dir("/a/b/c.mp4", "/a/b")
assert not mod.is_under_dir("/a/bc/d.mp4", "/a/b")
assert mod.strip_deleted_suffix("/x/y.gsr (deleted)") == "/x/y.gsr"
assert mod.is_portal_doc_dir("/run/user/1000/doc/abc123/Records")
"#;
        let script_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/host_watcher.py");
        let output = std::process::Command::new("python3")
            .args(["-B", "-c", py_test])
            .arg(&script_path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "python test failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
