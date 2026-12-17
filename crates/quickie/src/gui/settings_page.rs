//! Settings page: identity, receiving behaviour, appearance and desktop
//! integration. Mirrors `quickie config …` and `quickie integrate …` on the
//! command line.

use gpui_kit::assets::IconName;
use gpui_kit::base::Selectable as _;
use gpui_kit::component::button::{Button, ButtonGroup};
use gpui_kit::component::input::Input;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, Sizable, StyledExt, WindowExt, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::QuickieView;
use crate::backend::Command;
use crate::integrate::{self, Part};
use crate::settings::ThemePref;

impl QuickieView {
    fn apply_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.settings.save() {
            window.push_notification(
                Notification::error(format!("Couldn't save settings: {e}")),
                cx,
            );
        }
        self.backend
            .command(Command::UpdateSettings(Box::new(self.settings.clone())));
        cx.notify();
    }

    /// Commit the name and port inputs (on Enter or when they lose focus).
    pub(super) fn save_identity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().trim().to_string();
        let port_text = self.port_input.read(cx).value().trim().to_string();
        let port = if port_text.is_empty() {
            Some(0)
        } else {
            port_text.parse::<u16>().ok()
        };
        let Some(port) = port else {
            window.push_notification(
                Notification::warning("Port must be a number between 1 and 65535"),
                cx,
            );
            return;
        };
        if name.is_empty() || (name == self.settings.device_name && port == self.settings.port) {
            return;
        }
        self.settings.device_name = name;
        self.settings.port = port;
        self.apply_settings(window, cx);
        window.push_notification(Notification::success("Saved"), cx);
    }

    /// Set, apply and save the theme (same as `quickie config --theme`).
    pub(super) fn set_theme(
        &mut self,
        pref: ThemePref,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.theme = pref;
        super::apply_theme(pref, self.system_dark, window, cx);
        self.apply_settings(window, cx);
    }

    fn pick_download_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Save received files to".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(dir) = paths.pop()
            {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.settings.download_dir = dir;
                    this.apply_settings(window, cx);
                });
            }
        })
        .detach();
    }

    fn set_integration(&mut self, part: Part, on: bool, cx: &mut Context<Self>) {
        self.integration_busy = Some(part);
        cx.notify();
        let job = cx.background_spawn(async move {
            if on {
                integrate::install(part)
            } else {
                integrate::remove(part)
            }
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.integration_busy = None;
                this.integration_result = Some(match result {
                    Ok(_) if on => (true, format!("{} installed", part.title())),
                    Ok(_) => (true, format!("{} removed", part.title())),
                    Err(e) => (false, format!("{}: {e}", part.title())),
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);

        let row = |icon: IconName, title: &str, description: String, control: AnyElement| {
            h_flex()
                .gap_3()
                .py_2()
                .items_center()
                .child(Icon::new(icon).size_4().text_color(muted))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().font_medium().child(title.to_owned()))
                        .child(div().text_xs().text_color(muted).child(description)),
                )
                .child(control)
        };
        let card = || {
            v_flex()
                .px_3()
                .py_1()
                .rounded_lg()
                .border_1()
                .border_color(border)
        };

        // --- This device ---
        let identity = card()
            .child(
                v_flex()
                    .py_2()
                    .gap_1()
                    .child(div().text_sm().font_medium().child("Device name"))
                    .child(Input::new(&self.name_input).small())
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("What phones show in their share sheet. Enter to save."),
                    ),
            )
            .child(row(
                IconName::FolderOpen,
                "Download folder",
                crate::util::tilde(&self.settings.download_dir),
                Button::new("pick-dir")
                    .small()
                    .outline()
                    .label("Change…")
                    .on_click(cx.listener(|this, _, window, cx| this.pick_download_dir(window, cx)))
                    .into_any_element(),
            ))
            .child(row(
                IconName::Wifi,
                "Port",
                "TCP port for receiving; empty picks a free one".into(),
                div()
                    .w_24()
                    .child(Input::new(&self.port_input).small())
                    .into_any_element(),
            ));

        // --- Receiving ---
        let receiving = card()
            .child(row(
                IconName::Power,
                "Receive on start",
                "Become visible as soon as Quickie opens".into(),
                Switch::new("receive-on-start")
                    .checked(self.settings.receive_on_start)
                    .on_change(cx.listener(|this, on: &bool, window, cx| {
                        this.settings.receive_on_start = *on;
                        this.apply_settings(window, cx);
                    }))
                    .into_any_element(),
            ))
            .child(row(
                IconName::CircleCheck,
                "Accept automatically",
                "Don't ask before receiving (only use on trusted networks)".into(),
                Switch::new("auto-accept")
                    .checked(self.settings.auto_accept)
                    .on_change(cx.listener(|this, on: &bool, window, cx| {
                        this.settings.auto_accept = *on;
                        this.apply_settings(window, cx);
                    }))
                    .into_any_element(),
            ));

        // --- Appearance ---
        let current = self.settings.theme;
        let appearance = card().child(row(
            IconName::Sun,
            "Theme",
            if current == ThemePref::System {
                "Follows your desktop's light/dark setting".into()
            } else {
                format!("Always {}", current.label().to_lowercase())
            },
            ButtonGroup::new("theme-pref")
                .outline()
                .small()
                .children(ThemePref::ALL.map(|pref| {
                    Button::new(SharedString::from(format!("theme-{}", pref.label())))
                        .label(pref.label())
                        .selected(pref == current)
                }))
                .on_click(cx.listener(|this, clicked: &Vec<usize>, window, cx| {
                    if let Some(&pref) = clicked.first().and_then(|&i| ThemePref::ALL.get(i)) {
                        this.set_theme(pref, window, cx);
                    }
                }))
                .into_any_element(),
        ));

        // --- Desktop integration ---
        let mut integration = card();
        for part in Part::ALL.into_iter().filter(|p| p.available()) {
            let busy = self.integration_busy == Some(part);
            let icon = match part {
                Part::Dolphin => IconName::MousePointerClick,
                Part::Launcher => IconName::AppWindow,
                Part::Completions => IconName::Terminal,
                Part::Tray => IconName::PanelBottom,
                Part::Service => IconName::Radar,
                Part::Mcp => IconName::Bot,
            };
            let mut title = part.title().to_owned();
            if let Some(first) = title.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            integration = integration.child(row(
                icon,
                &title,
                part.description().into(),
                Switch::new(SharedString::from(format!("integrate-{part:?}")))
                    .checked(integrate::is_installed(part))
                    .disabled(self.integration_busy.is_some())
                    .tooltip(if busy {
                        "Working…"
                    } else {
                        "Install or remove"
                    })
                    .on_change(cx.listener(move |this, on: &bool, _, cx| {
                        this.set_integration(part, *on, cx)
                    }))
                    .into_any_element(),
            ));
        }
        let result = self.integration_result.clone();

        let title = |label: &'static str| {
            div()
                .text_xs()
                .font_semibold()
                .text_color(muted)
                .child(label.to_uppercase())
        };
        v_flex()
            .gap_2()
            .child(title("This device"))
            .child(identity)
            .child(div().h_2())
            .child(title("Receiving"))
            .child(receiving)
            .child(div().h_2())
            .child(title("Appearance"))
            .child(appearance)
            .child(div().h_2())
            .child(title("Desktop integration"))
            .child(integration)
            .when_some(result, |this, (ok, msg)| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(if ok {
                            cx.theme().success
                        } else {
                            cx.theme().danger
                        })
                        .child(msg),
                )
            })
            .child(
                div().pt_2().text_xs().text_color(muted).child(
                    "Same as `quickie config …` and `quickie integrate …` on the command line.",
                ),
            )
    }
}
