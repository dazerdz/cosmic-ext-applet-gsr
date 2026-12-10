# GPU Screen Recorder Applet

A native [COSMIC](https://system76.com/cosmic) panel applet that acts as a quick control bridge for **GPU Screen Recorder** (`gpu-screen-recorder-ui` / `gsr-ui-cli`).

![Applet dropdown menu in idle state](resources/screenshots/menu-idle.png)

![Applet dropdown menu and red recording dot indicator](resources/screenshots/menu-recording.png)

## Features

- **Panel Status Indicator:** Displays a crisp red recording dot on the top-right corner of the panel icon whenever recording is active—even when started externally via keyboard shortcuts, `gsr-ui`, or CLI (`gsr-ui-cli`).
- **Two-Block Dropdown Menu:**
  - **Controls:**
    1. Start / Stop recording (updates dynamically based on live status)
    2. Save replay (`replay-save`)
    3. Take screenshot — focused monitor (`take-screenshot`)
    4. Take screenshot — region selection (`take-screenshot-region`)
  - **Folders (XDG portable for any user & language):**
    5. Pictures folder (`XDG_PICTURES_DIR`)
    6. Videos folder (`XDG_VIDEOS_DIR`)
- **Native & Flatpak Support:** Automatically detects native `gsr-ui-cli` in `$PATH` or the Flathub Flatpak (`com.dec05eba.gpu_screen_recorder`), and works both natively and from inside a Flatpak sandbox via `flatpak-spawn --host` (requiring `org.freedesktop.Flatpak` D-Bus permission and `python3` on the host because GPU Screen Recorder does not expose a D-Bus control/status API).
- **Live State Detection:**
  - **Native mode:** Combines `inotify` watches on the recording output directory (`-ro`), filtered D-Bus `StatusNotifierItem` signals (when tray icon is enabled), and cached `/proc` + `fdinfo` inspection (works even when `show_tray_icon` is disabled in `gsr-ui`, and distinguishes Instant Replay background buffering from active recording).
  - **Flatpak sandbox mode:** Runs an adaptive host-side `/proc` watcher via `flatpak-spawn --host --watch-bus` using `python3`.

## Requirements

- COSMIC Desktop (`cosmic-panel`)
- `gpu-screen-recorder` and `gpu-screen-recorder-ui` (`gsr-ui` / `gsr-ui-cli`), either native or via Flatpak (`com.dec05eba.gpu_screen_recorder`)
- `python3` on the host system when running the applet itself as a Flatpak

## Build & Install

### Per-user installation (`~/.local`, no root required)

```bash
git clone https://github.com/dazerdz/cosmic-ext-applet-gsr.git
cd cosmic-ext-applet-gsr
just install-user
```

### System-wide installation (`/usr/local`)

```bash
just build-release
sudo just prefix=/usr/local install
```

After installation, add **GPU Screen Recorder Applet** in **COSMIC Settings → Desktop → Panel → Configure applets**.

## Acknowledgments

This project was developed 100% with artificial intelligence (**Google Antigravity**) under continuous human supervision, direction, and testing.

