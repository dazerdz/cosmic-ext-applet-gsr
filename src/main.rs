// SPDX-License-Identifier: GPL-3.0-only

mod app;
mod error;
mod folders;
mod gsr;
mod i18n;
mod notify_dbus;
mod runtime;

fn print_help() {
    println!(
        "{name} {version}\nCOSMIC panel applet for GPU Screen Recorder\n\nUSAGE:\n    {name} [OPTIONS]\n\nOPTIONS:\n    -h, --help       Print help information\n    -V, --version    Print version information\n        --status     Print detected GSR backend, status, and XDG folders",
        name = env!("CARGO_PKG_NAME"),
        version = env!("CARGO_PKG_VERSION"),
    );
}

fn main() -> cosmic::iced::Result {
    match std::env::args().nth(1).as_deref() {
        Some("--help" | "-h") => {
            print_help();
            return Ok(());
        }
        Some("--version" | "-V") => {
            println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("--status") => {
            let (status, backend) = gsr::probe_status_and_backend();
            let pics = folders::resolve_folder(folders::UserFolder::Pictures);
            let vids = folders::resolve_folder(folders::UserFolder::Videos);
            let sandbox = if runtime::in_flatpak() {
                "flatpak"
            } else {
                "native"
            };
            println!("sandbox={sandbox}");
            println!("host_bridge={}", runtime::use_host_bridge());
            println!("installed={}", status.is_installed);
            println!("ui_running={}", status.ui_running);
            println!("is_recording={}", status.is_recording);
            println!("replay_running={}", status.replay_running);
            if status.host_python_missing {
                println!("host_python_missing=true");
            }
            println!("backend={backend:?}");
            println!("pictures_dir={}", pics.display());
            println!("videos_dir={}", vids.display());
            return Ok(());
        }
        _ => {}
    }

    let requested_languages = i18n_embed::DesktopLanguageRequester::requested_languages();
    i18n::init(&requested_languages);

    cosmic::applet::run::<app::AppModel>(())
}
