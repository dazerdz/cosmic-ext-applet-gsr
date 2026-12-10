// SPDX-License-Identifier: GPL-3.0-only

//! COSMIC panel applet UI and event loop.

use std::time::{Duration, Instant};

use crate::error::AppletError;
use crate::fl;
use crate::folders::{UserFolder, open_user_folder};
use crate::gsr::{
    GsrAction, GsrStatus, perform_action, poll_gsr_status_async, status_subscription,
};
use crate::notify_dbus::notify_error;
use crate::runtime;
use cosmic::applet::{menu_button, padded_control};
use cosmic::cosmic_theme::Spacing;
use cosmic::iced::widget::{column, container, row, stack};
use cosmic::iced::{
    Alignment, Background, Border, Color, Length, Limits, Padding, Shadow, Subscription, window,
};
use cosmic::prelude::*;
use cosmic::surface;
use cosmic::theme;
use cosmic::widget::button::Catalog as ButtonCatalog;
use cosmic::widget::{button, divider, icon, space, text};

const ICON_SYMBOLIC_SVG: &[u8] = include_bytes!("../resources/icon-symbolic.svg");
const RECORDING_DOT_COLOR: Color = Color::from_rgb8(0xE5, 0x39, 0x35);
const POPUP_OPENING_TIMEOUT: Duration = Duration::from_secs(2);

pub struct AppModel {
    core: cosmic::Core,
    icon_handle: icon::Handle,
    popup: Option<window::Id>,
    popup_opening_since: Option<Instant>,
    gsr_action_in_flight: bool,
    folder_action_in_flight: bool,
    status_loaded: bool,
    status: GsrStatus,
    last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Message {
    TogglePopup,
    PopupClosed(window::Id),
    StatusUpdated(GsrStatus),
    RunGsr(GsrAction),
    ReplayUnavailable,
    OpenFolder(UserFolder),
    GsrActionFinished(Result<(), AppletError>),
    FolderActionFinished(Result<(), AppletError>),
    NotificationSent,
}

impl cosmic::Application for AppModel {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Message;

    const APP_ID: &'static str = "io.github.dazerdz.CosmicExtAppletGsr";

    fn core(&self) -> &cosmic::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    fn init(
        core: cosmic::Core,
        _flags: Self::Flags,
    ) -> (Self, Task<cosmic::Action<Self::Message>>) {
        let app = Self {
            core,
            icon_handle: icon::from_svg_bytes(ICON_SYMBOLIC_SVG).symbolic(true),
            popup: None,
            popup_opening_since: None,
            gsr_action_in_flight: false,
            folder_action_in_flight: false,
            status_loaded: false,
            status: GsrStatus::default(),
            last_error: None,
        };
        let initial_poll = Task::perform(poll_gsr_status_async(), |status| {
            cosmic::action::app(Message::StatusUpdated(status))
        });
        (app, initial_poll)
    }

    fn on_close_requested(&self, id: window::Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn view(&self) -> Element<'_, Self::Message> {
        let suggested = self.core.applet.suggested_size(true);
        let (major_pad, minor_pad) = self.core.applet.suggested_padding(true);
        let (h_pad, v_pad) = if self.core.applet.is_horizontal() {
            (major_pad, minor_pad)
        } else {
            (minor_pad, major_pad)
        };

        let btn: Element<'_, Message> = self
            .core
            .applet
            .icon_button_from_handle(self.icon_handle.clone())
            .on_press(Message::TogglePopup)
            .into();

        let button_with_badge: Element<'_, Message> = if self.status.is_recording {
            let dot_size = (f32::from(suggested.0) * 0.36).clamp(6.0, 10.0);
            let dot = container(space::vertical().height(Length::Fixed(0.0)))
                .width(Length::Fixed(dot_size))
                .height(Length::Fixed(dot_size))
                .class(cosmic::style::Container::Custom(Box::new(|theme| {
                    let cosmic = theme.cosmic();
                    container::Style {
                        text_color: Some(Color::TRANSPARENT),
                        background: Some(Background::Color(RECORDING_DOT_COLOR)),
                        border: Border {
                            radius: 999.0.into(),
                            width: 1.0,
                            color: cosmic.background(theme.transparent).base.into(),
                        },
                        shadow: Shadow::default(),
                        icon_color: Some(Color::TRANSPARENT),
                        snap: true,
                    }
                })));

            let top_pad = (f32::from(v_pad) - 2.0).max(1.0);
            let right_pad = (f32::from(h_pad) - 2.0).max(1.0);
            let overlay = container(dot)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::End)
                .align_y(Alignment::Start)
                .padding(Padding {
                    top: top_pad,
                    right: right_pad,
                    bottom: 0.0,
                    left: 0.0,
                });

            stack![btn, overlay].into()
        } else {
            btn
        };

        self.core.applet.autosize_window(button_with_badge).into()
    }

    fn view_window(&self, id: window::Id) -> Element<'_, Self::Message> {
        if self.popup != Some(id) {
            return text("").into();
        }

        let Spacing {
            space_xxs,
            space_xs,
            space_s,
            space_m,
            ..
        } = theme::active().cosmic().spacing;

        if self.status_loaded
            && (self.status.host_python_missing
                || !self.status.is_installed
                || !self.status.ui_running)
        {
            let mut content = column![]
                .spacing(space_s)
                .padding([space_m, space_m])
                .width(Length::Fill)
                .align_x(Alignment::Center);

            if self.status.host_python_missing {
                content = content.push(
                    text::body(fl!("err-python-missing"))
                        .align_x(Alignment::Center)
                        .width(Length::Fill),
                );
            } else if !self.status.is_installed {
                content = content.push(
                    text::body(fl!("gsr-missing"))
                        .align_x(Alignment::Center)
                        .width(Length::Fill),
                );
            } else {
                content = content.push(
                    text::body(fl!("gsr-closed-prompt"))
                        .align_x(Alignment::Center)
                        .width(Length::Fill),
                );

                let launch_label = if self.gsr_action_in_flight {
                    fl!("launching-gsr")
                } else {
                    fl!("start-gsr-ui")
                };

                let launch_button = button::custom(
                    row![
                        symbolic_icon("media-playback-start-symbolic", 16),
                        text::body(launch_label),
                    ]
                    .spacing(space_xxs)
                    .align_y(Alignment::Center),
                )
                .padding([space_xs, space_s])
                .class(cosmic::theme::Button::Standard)
                .on_press_maybe(
                    (!self.gsr_action_in_flight).then_some(Message::RunGsr(GsrAction::StartUi)),
                );

                content = content.push(launch_button);
            }

            if let Some(err) = &self.last_error {
                content = content.push(
                    text::caption(err)
                        .align_x(Alignment::Center)
                        .width(Length::Fill),
                );
            }

            return self.core.applet.popup_container(content).into();
        }

        let can_run_gsr = self.status.is_installed && !self.gsr_action_in_flight;
        let can_save_replay = can_run_gsr && self.status.ui_running && self.status.replay_running;

        // Block 1: GPU Screen Recorder controls
        let record_row = if self.status.is_recording {
            let active_dot = container(space::vertical().height(Length::Fixed(0.0)))
                .width(Length::Fixed(8.0))
                .height(Length::Fixed(8.0))
                .class(cosmic::style::Container::Custom(Box::new(|_| {
                    container::Style {
                        background: Some(Background::Color(RECORDING_DOT_COLOR)),
                        border: Border {
                            radius: 999.0.into(),
                            width: 0.0,
                            color: Color::TRANSPARENT,
                        },
                        ..Default::default()
                    }
                })));

            menu_button(
                row![
                    symbolic_icon("media-playback-stop-symbolic", 16),
                    text::body(fl!("stop-recording")),
                    space::horizontal().width(Length::Fill),
                    active_dot,
                    text::caption(fl!("recording-active")),
                ]
                .spacing(space_xxs)
                .align_y(Alignment::Center),
            )
            .on_press_maybe(can_run_gsr.then_some(Message::RunGsr(
                GsrAction::ToggleRecord {
                    currently_recording: true,
                },
            )))
        } else {
            menu_button(
                row![
                    symbolic_icon("media-record-symbolic", 16),
                    text::body(fl!("start-recording")),
                ]
                .spacing(space_xxs)
                .align_y(Alignment::Center),
            )
            .on_press_maybe(can_run_gsr.then_some(Message::RunGsr(
                GsrAction::ToggleRecord {
                    currently_recording: false,
                },
            )))
        };

        let replay_row = if can_save_replay {
            menu_row(
                "document-save-symbolic",
                fl!("save-replay"),
                Some(Message::RunGsr(GsrAction::SaveReplay)),
                space_xxs,
            )
        } else if can_run_gsr {
            menu_row(
                "document-save-symbolic",
                fl!("save-replay"),
                Some(Message::ReplayUnavailable),
                space_xxs,
            )
            .class(muted_applet_menu_button_class())
        } else {
            menu_row("document-save-symbolic", fl!("save-replay"), None, space_xxs)
                .class(muted_applet_menu_button_class())
        };

        let screenshot_monitor_row = menu_row(
            "camera-photo-symbolic",
            fl!("screenshot-monitor"),
            can_run_gsr.then_some(Message::RunGsr(GsrAction::ScreenshotMonitor)),
            space_xxs,
        );

        let screenshot_region_row = menu_row(
            "image-crop-rotate-symbolic",
            fl!("screenshot-region"),
            can_run_gsr.then_some(Message::RunGsr(GsrAction::ScreenshotRegion)),
            space_xxs,
        );

        // Block 2: Standard XDG folders
        let pictures_row = menu_row(
            "folder-pictures-symbolic",
            fl!("pictures-folder"),
            (!self.folder_action_in_flight)
                .then_some(Message::OpenFolder(UserFolder::Pictures)),
            space_xxs,
        );

        let videos_row = menu_row(
            "folder-videos-symbolic",
            fl!("videos-folder"),
            (!self.folder_action_in_flight).then_some(Message::OpenFolder(UserFolder::Videos)),
            space_xxs,
        );

        let mut content = column![
            record_row,
            replay_row,
            screenshot_monitor_row,
            screenshot_region_row,
            padded_control(divider::horizontal::default()).padding([space_xxs, space_s]),
            pictures_row,
            videos_row,
        ]
        .padding([8, 0]);

        if let Some(err) = &self.last_error {
            content = content.push(padded_control(text::caption(err)));
        }

        self.core.applet.popup_container(content).into()
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        Subscription::run(status_subscription).map(Message::StatusUpdated)
    }

    fn update(&mut self, message: Self::Message) -> Task<cosmic::Action<Self::Message>> {
        match message {
            Message::TogglePopup => {
                if let Some(p) = self.popup.take() {
                    self.popup_opening_since = None;
                    self.last_error = None;
                    return surface::surface_task(surface::action::destroy_popup(p));
                }

                if self
                    .popup_opening_since
                    .is_some_and(|t| t.elapsed() < POPUP_OPENING_TIMEOUT)
                {
                    return Task::none();
                }

                let Some(main_id) = self.core.main_window_id() else {
                    return Task::none();
                };

                self.last_error = None;
                self.popup_opening_since = Some(Instant::now());
                return surface::surface_task(surface::action::app_popup(
                    |_| Default::default(),
                    move |app: &mut AppModel| {
                        let new_id = window::Id::unique();
                        app.popup_opening_since = None;
                        if let Some(old_id) = app.popup.replace(new_id) {
                            eprintln!(
                                "cosmic-ext-applet-gsr: replaced active popup {old_id:?} with {new_id:?}"
                            );
                        }
                        let mut popup_settings = app.core.applet.get_popup_settings(
                            main_id,
                            new_id,
                            None,
                            None,
                            None,
                        );
                        popup_settings.positioner.size_limits = Limits::NONE
                            .min_width(280.0)
                            .max_width(360.0)
                            .min_height(100.0)
                            .max_height(1080.0);
                        popup_settings
                    },
                    None,
                ));
            }
            Message::PopupClosed(id) => {
                self.popup_opening_since = None;
                if self.popup.as_ref() == Some(&id) {
                    self.popup = None;
                    self.last_error = None;
                }
            }
            Message::StatusUpdated(status) => {
                self.status_loaded = true;
                self.status = status;
            }
            Message::RunGsr(action) => {
                if self.gsr_action_in_flight {
                    return Task::none();
                }
                self.gsr_action_in_flight = true;
                self.last_error = None;
                let close_task = if matches!(action, GsrAction::StartUi) {
                    Task::none()
                } else {
                    self.close_popup_task()
                };
                let action_task = Task::perform(perform_action(action), |res| {
                    cosmic::action::app(Message::GsrActionFinished(res))
                });
                return Task::batch([close_task, action_task]);
            }
            Message::ReplayUnavailable => {
                let close_task = self.close_popup_task();
                let summary = fl!("app-title");
                let body = AppletError::ReplayDisabled.to_localized_string();
                let notify_task = Task::perform(
                    async move {
                        notify_error(&summary, &body).await;
                    },
                    |()| cosmic::action::app(Message::NotificationSent),
                );
                return Task::batch([close_task, notify_task]);
            }
            Message::OpenFolder(folder) => {
                if self.folder_action_in_flight {
                    return Task::none();
                }
                self.folder_action_in_flight = true;
                self.last_error = None;
                let close_task = self.close_popup_task();
                let open_task = Task::perform(open_user_folder(folder), |res| {
                    cosmic::action::app(Message::FolderActionFinished(res))
                });
                return Task::batch([close_task, open_task]);
            }
            Message::GsrActionFinished(res) => {
                self.gsr_action_in_flight = false;
                let is_ok = res.is_ok();
                let err_task = self.handle_action_result(res);
                if runtime::use_host_bridge() {
                    let refresh_task = Task::perform(
                        async {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            poll_gsr_status_async().await
                        },
                        |status| cosmic::action::app(Message::StatusUpdated(status)),
                    );
                    return Task::batch([err_task, refresh_task]);
                }
                if is_ok && self.popup.is_some() {
                    let refresh_task = Task::perform(poll_gsr_status_async(), |status| {
                        cosmic::action::app(Message::StatusUpdated(status))
                    });
                    return Task::batch([err_task, refresh_task]);
                }
                return err_task;
            }
            Message::FolderActionFinished(res) => {
                self.folder_action_in_flight = false;
                return self.handle_action_result(res);
            }
            Message::NotificationSent => {}
        }
        Task::none()
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}

impl AppModel {
    fn close_popup_task(&mut self) -> Task<cosmic::Action<Message>> {
        self.popup_opening_since = None;
        if let Some(p) = self.popup.take() {
            surface::surface_task(surface::action::destroy_popup(p))
        } else {
            Task::none()
        }
    }

    fn handle_action_result(&mut self, res: Result<(), AppletError>) -> Task<cosmic::Action<Message>> {
        if let Err(err) = res {
            let localized = err.to_localized_string();
            if self.popup.is_some() {
                self.last_error = Some(localized);
            } else {
                let summary = fl!("app-title");
                return Task::perform(
                    async move {
                        notify_error(&summary, &localized).await;
                    },
                    |()| cosmic::action::app(Message::NotificationSent),
                );
            }
        }
        Task::none()
    }
}

fn muted_applet_menu_button_class() -> cosmic::theme::Button {
    let muted_style = |focused: bool, theme: &cosmic::Theme| {
        let mut style = theme.disabled(&cosmic::theme::Button::AppletMenu);
        let faded = Color::from(theme.cosmic().background(theme.transparent).on).scale_alpha(0.42);
        style.background = Some(Background::Color(Color::TRANSPARENT));
        style.icon_color = Some(faded);
        style.text_color = Some(faded);
        if focused {
            style.outline_width = 1.0;
            style.outline_color = theme.cosmic().accent.base.into();
            style.border_width = 2.0;
            style.border_color = Color::TRANSPARENT;
        }
        style
    };
    cosmic::theme::Button::Custom {
        active: Box::new(muted_style),
        disabled: Box::new(move |theme| muted_style(false, theme)),
        hovered: Box::new(muted_style),
        pressed: Box::new(muted_style),
    }
}

fn symbolic_icon(name: &str, size: u16) -> cosmic::widget::Icon {
    icon::from_name(name).size(size).symbolic(true).icon()
}

fn menu_row<'a>(
    icon_name: &'a str,
    label: String,
    on_press: Option<Message>,
    spacing: u16,
) -> cosmic::widget::Button<'a, Message> {
    menu_button(
        row![symbolic_icon(icon_name, 16), text::body(label)]
            .spacing(spacing)
            .align_y(Alignment::Center),
    )
    .on_press_maybe(on_press)
}
