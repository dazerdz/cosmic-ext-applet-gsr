import os
import shutil
import sys
import time

FLATPAK_ID = "com.dec05eba.gpu_screen_recorder"
INFO_FLAGS = {
    "--help",
    "-h",
    "--version",
    "--info",
    "--list-capture-options",
    "--list-monitors",
    "--list-audio-devices",
    "--list-application-audio",
    "--list-v4l2-devices",
}
IMAGE_EXTS = (".png", ".jpg", ".jpeg", ".webp", ".jxl", ".bmp")
MEDIA_EXTS = (
    ".mp4",
    ".mkv",
    ".mov",
    ".webm",
    ".flv",
    ".ts",
    ".avi",
    ".m4v",
    ".mp3",
    ".ogg",
    ".opus",
    ".flac",
)
O_PATH = 0o10000000
POLL_INTERVAL_SEC = 0.5
FULL_RESCAN_TICKS = 6
BACKEND_REFRESH_TICKS = 20


def is_exec(path):
    return os.path.isfile(path) and os.access(path, os.X_OK)


def find_executable(name):
    found = shutil.which(name)
    if found:
        return found
    for prefix in ("/usr/bin", "/usr/local/bin"):
        candidate = os.path.join(prefix, name)
        if is_exec(candidate):
            return candidate
    return None


def is_flatpak_installed(app_id=FLATPAK_ID):
    if os.path.exists(f"/var/lib/flatpak/app/{app_id}"):
        return True
    data_home = os.environ.get("XDG_DATA_HOME") or os.path.expanduser("~/.local/share")
    return os.path.exists(os.path.join(data_home, "flatpak", "app", app_id))


def detect_backend():
    cli_path = find_executable("gsr-ui-cli")
    if cli_path:
        ui_path = find_executable("gsr-ui") or "gsr-ui"
        return ("native", cli_path, ui_path)
    if find_executable("flatpak") and is_flatpak_installed():
        return ("flatpak", None, None)
    return None


def has_backend():
    return detect_backend() is not None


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
    if b == os.sep:
        return t.startswith(os.sep)
    return t == b or t.startswith(b + os.sep)


def is_portal_doc_dir(path):
    return path.startswith("/run/user/") and "/doc/" in path


def strip_deleted_suffix(target):
    if target.endswith(" (deleted)"):
        return target[: -len(" (deleted)")]
    return target


def fd_is_writable(fdinfo_path):
    try:
        with open(fdinfo_path, "r", encoding="utf-8", errors="ignore") as f:
            for line in f:
                if line.startswith("flags:"):
                    val = int(line[6:].strip(), 8)
                    return (val & 0o3) in (1, 2) and (val & O_PATH) == 0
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
    portal_doc = is_portal_doc_dir(ro_dir)
    for fd_name in fds:
        try:
            raw_target = os.readlink(os.path.join(fd_dir, fd_name))
        except OSError:
            continue
        target = strip_deleted_suffix(raw_target)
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
        if (
            base.startswith("Replay_")
            or "_Replay_" in base
            or base.startswith("gsr-replay-")
        ):
            continue
        in_ro = is_under_dir(target, ro_dir) or is_under_dir(
            os.path.realpath(target), ro_real
        )
        if not in_ro:
            if not (
                portal_doc
                and lower.endswith(MEDIA_EXTS)
                and not target.startswith(("/tmp/", "/var/tmp/", "/run/"))
            ):
                continue
        if fd_is_writable(os.path.join(fdinfo_dir, fd_name)):
            return True
    return False


def classify_gsr_process(pid, args):
    has_replay, has_info, o_path, ro_dir = parse_args(args)
    if has_info:
        return False
    is_stream = o_path is not None and "://" in o_path
    is_image = o_path is not None and o_path.lower().endswith(IMAGE_EXTS)
    if has_replay or is_stream:
        if ro_dir and has_writable_recording_fd(pid, ro_dir):
            return True
        return False
    return not is_image and o_path is not None


def inspect_pid(pid, uid):
    pid_dir = f"/proc/{pid}"
    try:
        if os.stat(pid_dir).st_uid != uid:
            return None
        with open(f"{pid_dir}/comm", "r", encoding="utf-8", errors="ignore") as f:
            comm = f.read().strip()
    except OSError:
        return None
    if comm == "gsr-ui":
        return ("ui", False)
    if comm.startswith("gpu-screen-rec"):
        try:
            with open(f"{pid_dir}/cmdline", "rb") as f:
                raw = f.read()
        except OSError:
            return None
        args = [p.decode("utf-8", errors="replace") for p in raw.split(b"\x00") if p]
        if not args or os.path.basename(args[0]) != "gpu-screen-recorder":
            return None
        return ("gsr", classify_gsr_process(pid, args))
    return ("other", False)


def scan_proc_full(uid):
    ui_pids = []
    gsr_pids = []
    is_recording = False
    try:
        entries = os.listdir("/proc")
    except OSError:
        return ui_pids, gsr_pids, False
    for name in entries:
        if not name.isdigit():
            continue
        res = inspect_pid(name, uid)
        if not res:
            continue
        kind, rec = res
        if kind == "ui":
            ui_pids.append(name)
        elif kind == "gsr":
            gsr_pids.append(name)
            if rec:
                is_recording = True
    return ui_pids, gsr_pids, is_recording


def check_cached_pids(uid, ui_pids, gsr_pids):
    if not ui_pids and not gsr_pids:
        return None
    is_recording = False
    for pid in ui_pids:
        res = inspect_pid(pid, uid)
        if not res or res[0] != "ui":
            return None
    for pid in gsr_pids:
        res = inspect_pid(pid, uid)
        if not res or res[0] != "gsr":
            return None
        if res[1]:
            is_recording = True
    return bool(ui_pids), is_recording


def main():
    if "--detect-backend" in sys.argv[1:]:
        backend = detect_backend()
        if backend is None:
            return
        if backend[0] == "flatpak":
            sys.stdout.write("flatpak\n")
        else:
            sys.stdout.write(f"native\t{backend[1]}\t{backend[2]}\n")
        sys.stdout.flush()
        return

    uid = os.getuid()
    once = "--once" in sys.argv[1:]
    installed = has_backend()
    last = None
    ticks = 0
    ui_pids = []
    gsr_pids = []
    while True:
        if ticks % BACKEND_REFRESH_TICKS == 0:
            installed = has_backend()

        fast = None
        if not once and ticks % FULL_RESCAN_TICKS != 0:
            fast = check_cached_pids(uid, ui_pids, gsr_pids)

        if fast is not None:
            ui_running, is_recording = fast
        else:
            ui_pids, gsr_pids, is_recording = scan_proc_full(uid)
            ui_running = bool(ui_pids)

        cur = (
            int(installed or ui_running or is_recording),
            int(ui_running),
            int(is_recording),
        )
        if cur != last or once:
            sys.stdout.write(f"STATUS {cur[0]} {cur[1]} {cur[2]}\n")
            sys.stdout.flush()
            last = cur
        if once:
            return
        ticks += 1
        time.sleep(POLL_INTERVAL_SEC)


if __name__ == "__main__":
    try:
        main()
    except (BrokenPipeError, KeyboardInterrupt):
        pass
