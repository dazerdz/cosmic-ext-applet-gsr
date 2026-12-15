# GPU Screen Recorder Applet

A native [COSMIC](https://system76.com/cosmic) panel applet that acts as a quick control bridge for **GPU Screen Recorder** (`gpu-screen-recorder-ui` / `gsr-ui-cli`).

![Applet dropdown menu in idle state](resources/screenshots/menu-idle.png)

![Applet dropdown menu and red recording dot indicator](resources/screenshots/menu-recording.png)

## Features

- **Panel Status Indicator:** Displays a crisp red recording dot on the top-right corner of the panel icon whenever recording is active—even when started externally via keyboard shortcuts, `gsr-ui`, or CLI (`gsr-ui-cli`).
- **COSMIC Popup:** Clean two-block dropdown menu built with `libcosmic` (`surface::action::app_popup`), with no hover tooltip cluttering the panel icon:
  - **Controls:**
    1. **Start / Stop recording** (`start-record` / `stop-record`) — updates dynamically based on live state.
    2. **Save replay** (`replay-save`) — visually muted when Instant Replay is inactive; clicking it in that state sends a desktop notification reminding you to enable Instant Replay in GPU Screen Recorder.
    3. **Take screenshot (monitor)** (`take-screenshot`) — closes the popup and waits briefly (180 ms) before capturing so the applet menu stays out of your screenshot.
    4. **Take screenshot (region)** (`take-screenshot-region`) — closes the popup and waits briefly (180 ms) before opening region selection.
  - **Folders (XDG portable for any user & language):**
    5. **Pictures folder** (`XDG_PICTURES_DIR`)
    6. **Videos folder** (`XDG_VIDEOS_DIR`)
    Folders open non-blockingly via `gio open` with a detached `xdg-open` fallback.
- **Closed-State Prompt & Live Launch:** When `gsr-ui` is not running (or unavailable), the popup displays a compact status prompt with a **Launch GSR** button that stays open while starting (`launch-daemon`, or `--command=gsr-ui` for the Flatpak backend) and transitions directly into the full menu once ready.
- **Native & Flatpak Support:** Automatically detects native `gsr-ui-cli` in `$PATH` or the Flathub Flatpak (`com.dec05eba.gpu_screen_recorder`, cached with a short TTL), and works both natively and from inside a Flatpak sandbox via `flatpak-spawn --host`.
- **Localized UI & Error Notifications:** Built-in English (`en`) and Spanish (`es`) translations. If an action fails after the popup closes (or if host `python3` is missing in Flatpak mode), a localized desktop notification is sent via `org.freedesktop.Notifications` / XDG Portal.

## How State Detection Works

Because GPU Screen Recorder does not expose a D-Bus control/status API, the applet combines multiple lightweight signals:

- **Native mode:**
  - `inotify` (`notify`) watches on the active recording output directory (`-ro`, avoiding portal FUSE paths).
  - Filtered D-Bus `StatusNotifierItem.NewIcon` signals when the tray icon is enabled.
  - Cached `/proc` + `fdinfo` inspection (including Document Portal `-ro` paths) so live state works even when `show_tray_icon` is disabled in `gsr-ui`, and accurately distinguishes Instant Replay background buffering from active recording.
- **Flatpak sandbox mode:**
  - Runs an adaptive host-side `/proc` watcher ([`scripts/host_watcher.py`](scripts/host_watcher.py)) via `flatpak-spawn --host --watch-bus`, and resolves/opens host XDG folders via [`scripts/host_folders.sh`](scripts/host_folders.sh).
  - Requires `org.freedesktop.Flatpak` D-Bus permission and `python3` on the host system.

## Requirements

### Runtime

- COSMIC Desktop (`cosmic-panel`)
- `gpu-screen-recorder` and `gpu-screen-recorder-ui` (`gsr-ui` / `gsr-ui-cli`), either native or via Flatpak (`com.dec05eba.gpu_screen_recorder`)
- `python3` on the host system when running the applet itself as a Flatpak

### Build Dependencies

- `rust` / `cargo`
- `just`
- System development headers/tools: `wayland-devel`, `libxkbcommon-devel`, `fontconfig-devel`, `dbus-devel` (and `appstreamcli` if validating AppStream metadata)

## Build, Install & Uninstall

### Per-user installation (`~/.local`, no root required)

```bash
git clone https://github.com/dazerdz/cosmic-ext-applet-gsr.git
cd cosmic-ext-applet-gsr
just install-user
```

To uninstall a per-user installation:

```bash
just uninstall-user
```

### System-wide installation (`/usr/local`)

```bash
just build-release
sudo just prefix=/usr/local install
```

After installation, add **GPU Screen Recorder Applet** in **COSMIC Settings → Desktop → Panel → Configure applets**.

## Diagnostics

You can inspect the detected sandbox mode, GPU Screen Recorder backend, live recording/replay state, and resolved XDG folders without launching the panel applet:

```bash
cosmic-ext-applet-gsr --status
```

Other CLI flags: `--version` (`-V`) and `--help` (`-h`).

## License

Licensed under the [GNU General Public License v3.0](LICENSE) (`GPL-3.0-only`).

## Engineering & AI Disclosure

While **Google Antigravity** handled code generation, this project was not built on autopilot. Every architectural choice, integration constraint, failure-recovery strategy, and real-environment test was intentionally directed, verified, and refined by the author—prioritizing reliability and maintainability over speed.
