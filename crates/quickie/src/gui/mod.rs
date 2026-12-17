//! Graphical UI built on GPUI (Zed's UI framework) with GPUI Kit components.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogId;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, Sizable, StyledExt, Theme, ThemeMode, WindowExt, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use quickie_core::{
    Device, DeviceType, IncomingRequest, Payload, ReceiveEvent, TextKind, human_size,
};

use crate::backend::{Backend, Command, Event};
use crate::model::{Hint, Model, Transfer, TransferKey, TransferState, describe_payload};
use crate::settings::{Settings, ThemePref};

mod settings_page;

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Send,
        Smartphone,
        Laptop,
        Tablet,
        Monitor,
        File,
        Folder,
        FilePlus,
        FolderPlus,
        X,
        RefreshCw,
        Type,
        Link,
        Bluetooth,
        Download,
        Upload,
        ExternalLink,
        Sun,
        Moon,
        CircleCheck,
        CircleX,
        Radar,
        Copy,
        FolderOpen,
        Plus,
        Wifi,
        Settings,
        Terminal,
        Power,
        MousePointerClick,
        AppWindow,
        PanelBottom
    ]
);

const LOGO: &str = "brand/quickie.svg";

/// Default component icons plus the extra Lucide icons this app uses.
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == LOGO {
            return Ok(Some(Cow::Borrowed(crate::integrate::ICON_SVG.as_bytes())));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

/// Keeps the tokio runtime (which drives the protocol) alive for the app's lifetime.
struct Runtime(#[allow(dead_code)] tokio::runtime::Runtime);
impl Global for Runtime {}

/// The desktop's light/dark preference, read at start-up.
///
/// GPUI reads it from the XDG settings portal too, but asynchronously: until
/// that reply arrives every window reports a light appearance. Syncing the
/// theme once when the window opened therefore gave light or dark depending on
/// which came first. This starts its own read before GPUI starts up and waits
/// (briefly) for it when the window opens, so the first frame is right; live
/// changes, and a reply slower than the wait, arrive through
/// `observe_window_appearance`.
struct SystemAppearance {
    reply: std::sync::mpsc::Receiver<Option<bool>>,
    deadline: Instant,
}

impl SystemAppearance {
    /// Longest the window waits for the portal (it normally answers in a few ms).
    const WAIT: Duration = Duration::from_millis(500);

    fn query(rt: &tokio::runtime::Runtime) -> Self {
        let (tx, reply) = std::sync::mpsc::channel();
        rt.spawn(async move {
            let _ = tx.send(portal_prefers_dark().await);
        });
        Self {
            reply,
            deadline: Instant::now() + Self::WAIT,
        }
    }

    /// Whether the desktop prefers dark; `None` if unknown or not answered in time.
    fn wait(self) -> Option<bool> {
        self.reply
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
            .ok()
            .flatten()
    }
}

/// `org.freedesktop.appearance color-scheme` from the settings portal.
#[cfg(target_os = "linux")]
async fn portal_prefers_dark() -> Option<bool> {
    use ashpd::desktop::settings::{ColorScheme, Settings};
    // A private connection, not ashpd's shared one: zbus binds a connection to
    // the runtime it was created on (tokio here), and GPUI uses the shared one
    // from its own, non-tokio threads.
    let connection = ashpd::zbus::Connection::session().await.ok()?;
    let settings = Settings::with_connection(connection).await.ok()?;
    let scheme = settings.color_scheme().await.ok()?;
    Some(scheme == ColorScheme::PreferDark)
}

/// Elsewhere GPUI's appearance is known synchronously.
#[cfg(not(target_os = "linux"))]
async fn portal_prefers_dark() -> Option<bool> {
    None
}

fn appearance_is_dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// Switch the theme to what `pref` and the desktop's preference ask for.
fn apply_theme(pref: ThemePref, system_dark: bool, window: &mut Window, cx: &mut App) {
    let dark = pref.is_dark(system_dark);
    if cx.theme().is_dark() != dark {
        let mode = if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, Some(window), cx);
    }
}

/// The logo as the window icon. Only X11 reads it; Wayland compositors use the
/// icon of the desktop file named after the app id.
fn window_icon() -> Option<Arc<image::RgbaImage>> {
    image::load_from_memory_with_format(crate::integrate::ICON_PNG_64, image::ImageFormat::Png)
        .map(|img| Arc::new(img.into_rgba8()))
        .inspect_err(|e| tracing::warn!("window icon: {e}"))
        .ok()
}

pub fn run(
    rt: tokio::runtime::Runtime,
    settings: Settings,
    initial: Vec<PathBuf>,
    send_mode: bool,
    open_settings: bool,
) {
    let handle = rt.handle().clone();
    let system_appearance = SystemAppearance::query(&rt);
    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx| {
            cx.set_global(Runtime(rt));
            gpui_kit::init(cx);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(480.), px(760.)),
                    cx,
                ))),
                window_min_size: Some(size(px(360.), px(480.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(if send_mode {
                        "Send with Quick Share".into()
                    } else {
                        "Quickie".into()
                    }),
                    ..Default::default()
                }),
                // Same for every window (main, tray-opened, Dolphin "send"):
                // it's how the taskbar finds quickie.desktop and its icon.
                app_id: Some(crate::integrate::APP_ID.into()),
                icon: window_icon(),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                let portal = system_appearance.wait();
                tracing::debug!(
                    "desktop prefers dark: {portal:?}; window appearance: {:?}; theme: {:?}",
                    window.appearance(),
                    settings.theme
                );
                let system_dark = portal.unwrap_or_else(|| appearance_is_dark(window.appearance()));
                cx.new(|cx| {
                    let mut view = QuickieView::new(
                        window,
                        cx,
                        &handle,
                        settings,
                        initial,
                        send_mode,
                        system_dark,
                    );
                    if open_settings {
                        view.page = Page::Settings;
                    }
                    view
                })
            })
            .detach_and_log_err(cx);

            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Main,
    Settings,
}

pub struct QuickieView {
    backend: Backend,
    model: Model,
    settings: Settings,
    files: Vec<PathBuf>,
    texts: Vec<String>,
    text_input: Entity<InputState>,
    /// Opened from the file manager: send, then close.
    send_mode: bool,
    send_mode_jobs: Vec<u64>,
    dialogs: HashMap<u64, DialogId>,
    page: Page,
    /// Settings page inputs.
    name_input: Entity<InputState>,
    port_input: Entity<InputState>,
    /// "Send to an address" input (same as `quickie send --addr`).
    addr_input: Entity<InputState>,
    integration_busy: Option<crate::integrate::Part>,
    /// Outcome of the last integration change: (ok, message).
    integration_result: Option<(bool, String)>,
    /// The desktop prefers a dark appearance (followed when the theme setting is "system").
    system_dark: bool,
    /// The window appearance GPUI last reported (see `observe_window_appearance` below).
    gpui_appearance: WindowAppearance,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl QuickieView {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rt: &tokio::runtime::Handle,
        settings: Settings,
        initial: Vec<PathBuf>,
        send_mode: bool,
        system_dark: bool,
    ) -> Self {
        apply_theme(settings.theme, system_dark, window, cx);
        // Follow the desktop's light/dark switches. GPUI also calls this on
        // decoration and configure events, when its appearance may still be
        // the light default from before the portal answered; only an actual
        // change of what it reports is news.
        let gpui_appearance = window.appearance();
        let sub_appearance = cx.observe_window_appearance(window, |this, window, cx| {
            let appearance = window.appearance();
            if appearance == this.gpui_appearance {
                return;
            }
            this.gpui_appearance = appearance;
            this.system_dark = appearance_is_dark(appearance);
            tracing::debug!("desktop appearance changed: dark = {}", this.system_dark);
            apply_theme(this.settings.theme, this.system_dark, window, cx);
        });

        let (backend, mut events) = Backend::start(rt, &settings);
        if settings.receive_on_start && !send_mode {
            backend.command(Command::SetReceiving(true));
        }

        let text_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Text or a link to send…"));
        let sub = cx.subscribe_in(&text_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.add_text(window, cx);
            }
        });

        let name_input =
            cx.new(|cx| InputState::new(window, cx).default_value(settings.device_name.clone()));
        let port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("any")
                .default_value(if settings.port == 0 {
                    String::new()
                } else {
                    settings.port.to_string()
                })
        });
        let addr_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("IP:port, e.g. 192.168.1.20:40123"));
        let sub_name = cx.subscribe_in(&name_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.save_identity(window, cx);
            }
        });
        let sub_port = cx.subscribe_in(&port_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.save_identity(window, cx);
            }
        });
        let sub_addr = cx.subscribe_in(&addr_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.send_to_address(window, cx);
            }
        });

        // Pump backend events into the view on the UI thread.
        let pump = cx.spawn_in(window, async move |this, cx| {
            while let Some(ev) = events.recv().await {
                if this
                    .update_in(cx, |this, window, cx| this.on_backend(ev, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        Self {
            backend,
            model: Model::default(),
            settings,
            files: initial,
            texts: Vec::new(),
            text_input,
            send_mode,
            send_mode_jobs: Vec::new(),
            dialogs: HashMap::new(),
            page: Page::Main,
            name_input,
            port_input,
            addr_input,
            integration_busy: None,
            integration_result: None,
            system_dark,
            gpui_appearance,
            _tasks: vec![pump],
            _subscriptions: vec![sub, sub_name, sub_port, sub_addr, sub_appearance],
        }
    }

    // ---------- actions ----------

    fn add_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.text_input.read(cx).value().trim().to_string();
        if value.is_empty() {
            return;
        }
        self.texts.push(value);
        self.text_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        cx.notify();
    }

    fn pick(&mut self, directories: bool, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: true,
            prompt: Some(if directories {
                "Add folders".into()
            } else {
                "Add files".into()
            }),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    for p in paths {
                        if !this.files.contains(&p) {
                            this.files.push(p);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Header button: flip between light and dark. Landing on what the desktop
    /// prefers means "follow the system" again, so it never pins the system's
    /// own choice; the settings page can force either.
    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dark = !cx.theme().is_dark();
        let pref = if dark == self.system_dark {
            ThemePref::System
        } else if dark {
            ThemePref::Dark
        } else {
            ThemePref::Light
        };
        self.set_theme(pref, window, cx);
    }

    fn has_payload(&self) -> bool {
        !self.files.is_empty() || !self.texts.is_empty()
    }

    fn send_to(&mut self, device: Device, window: &mut Window, cx: &mut Context<Self>) {
        // Include whatever is typed but not yet added.
        self.add_text(window, cx);
        if !self.has_payload() {
            window.push_notification(
                Notification::warning("Add files or text to send first."),
                cx,
            );
            return;
        }
        let mut payloads = Vec::new();
        if !self.files.is_empty() {
            payloads.push(Payload::Files(self.files.clone()));
        }
        for t in &self.texts {
            payloads.push(if t.starts_with("http://") || t.starts_with("https://") {
                Payload::Url(t.clone())
            } else {
                Payload::Text(t.clone())
            });
        }
        for p in payloads {
            let what = describe_payload(&p);
            let job = self.backend.send(device.clone(), p);
            self.model.add_outgoing(job, &device, what);
            if self.send_mode {
                self.send_mode_jobs.push(job);
            }
        }
        if !self.send_mode {
            self.files.clear();
            self.texts.clear();
        }
        cx.notify();
    }

    /// Send to a receiver that wasn't discovered (same as `quickie send --addr`).
    fn send_to_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.addr_input.read(cx).value().trim().to_string();
        match raw.parse::<std::net::SocketAddr>() {
            Ok(addr) => {
                let device = Device {
                    endpoint_id: raw.clone(),
                    name: raw,
                    device_type: DeviceType::Unknown,
                    addresses: vec![addr],
                };
                self.send_to(device, window, cx);
            }
            Err(_) => window.push_notification(
                Notification::warning("Enter an address like 192.168.1.20:40123"),
                cx,
            ),
        }
    }

    // ---------- backend events ----------

    fn on_backend(&mut self, ev: Event, window: &mut Window, cx: &mut Context<Self>) {
        // A request that ends while its dialog is open (sender cancelled): close it.
        if let Event::Receive(ReceiveEvent::Failed { id, .. } | ReceiveEvent::Completed { id, .. }) =
            &ev
            && let Some(dialog) = self.dialogs.remove(id)
        {
            window.close_dialog_by_id(dialog, cx);
        }
        if let Event::Receiving { error: Some(e), .. } = &ev {
            window.push_notification(Notification::error(format!("Can't receive: {e}")), cx);
        }
        if let Some(hint) = self.model.apply(ev) {
            match hint {
                Hint::Incoming(req) => self.ask(req, window, cx),
                Hint::AutoAccepted(req) => window.push_notification(
                    Notification::info(req.summary())
                        .title(format!("Receiving from {}", req.sender))
                        .in_app_and_system(),
                    cx,
                ),
                Hint::Received(key) => self.on_received(key, window, cx),
                Hint::SendDone { peer, error } => self.on_sent(peer, error, window, cx),
            }
        }
        cx.notify();
    }

    fn ask(&mut self, req: IncomingRequest, window: &mut Window, cx: &mut Context<Self>) {
        let title = format!("{} wants to share", req.sender);
        let body = format!(
            "{}\n\nPIN {} — make sure it matches the other device.",
            req.summary(),
            req.pin
        );
        // The dialog is the in-app prompt; the system notification reaches the
        // user when the window is in the background.
        window.push_notification(
            Notification::info(req.summary())
                .title(title.clone())
                .system(),
            cx,
        );
        let view = cx.entity().downgrade();
        let id = req.id;
        let dialog = window.open_alert_dialog(cx, move |alert, _, _| {
            let (accept_req, reject_req) = (req.clone(), req.clone());
            let (v1, v2) = (view.clone(), view.clone());
            alert
                .title(title.clone())
                .description(body.clone())
                .ok_text("Accept")
                .cancel_text("Decline")
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    accept_req.accept();
                    let _ = v1.update(cx, |this, cx| {
                        this.model.take_pending(id);
                        this.dialogs.remove(&id);
                        cx.notify();
                    });
                    true
                })
                .on_cancel(move |_, _, cx| {
                    reject_req.reject();
                    let _ = v2.update(cx, |this, cx| {
                        this.model.take_pending(id);
                        this.dialogs.remove(&id);
                        if let Some(t) = this.model.transfer_mut(TransferKey::In(id)) {
                            t.state = TransferState::Failed("Declined".into());
                        }
                        cx.notify();
                    });
                    true
                })
        });
        self.dialogs.insert(id, dialog);
        window.activate_window();
    }

    fn on_received(&mut self, key: TransferKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.model.transfer(key) else {
            return;
        };
        let note = match &t.text {
            Some(text) if text.kind == TextKind::Url => {
                Notification::success(text.content.clone()).title(format!("Link from {}", t.peer))
            }
            Some(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.content.clone()));
                Notification::success("Copied to clipboard").title(format!("Text from {}", t.peer))
            }
            None => {
                Notification::success(t.status_line()).title(format!("Received from {}", t.peer))
            }
        };
        window.push_notification(note.in_app_and_system(), cx);
    }

    fn on_sent(
        &mut self,
        peer: String,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &error {
            None => window.push_notification(Notification::success(format!("Sent to {peer}")), cx),
            Some(e) => window.push_notification(
                Notification::error(e.clone()).title(format!("Couldn't send to {peer}")),
                cx,
            ),
        }
        // From the file manager: close shortly after everything went through.
        if self.send_mode && !self.send_mode_jobs.is_empty() {
            let all_ok = self.send_mode_jobs.iter().all(|job| {
                self.model
                    .transfer(TransferKey::Out(*job))
                    .is_some_and(|t| t.state == TransferState::Done)
            });
            if all_ok {
                cx.spawn(async move |_, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(1500))
                        .await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }
        }
    }

    // ---------- rendering ----------

    fn render_header(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.is_dark();
        let subtitle = if self.send_mode {
            "Pick a device to send to".to_string()
        } else {
            format!("Visible as “{}”", self.settings.device_name)
        };
        h_flex()
            .px_4()
            .py_3()
            .gap_3()
            .border_b_1()
            .border_color(theme.border)
            .child(img(LOGO).size_9().flex_shrink_0())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_semibold().child("Quickie"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(subtitle),
                    ),
            )
            .when(!self.send_mode, |this| {
                this.child(
                    Switch::new("receiving")
                        .checked(self.model.receiving)
                        .label("Receive")
                        .tooltip("Let nearby devices send to you")
                        .on_change(cx.listener(|this, on: &bool, _, cx| {
                            this.backend.command(Command::SetReceiving(*on));
                            cx.notify();
                        })),
                )
            })
            .when(!self.send_mode, |this| {
                let on_settings = self.page == Page::Settings;
                this.child(
                    Button::new("settings")
                        .ghost()
                        .small()
                        .icon(if on_settings {
                            IconName::X
                        } else {
                            IconName::Settings
                        })
                        .tooltip(if on_settings {
                            "Close settings"
                        } else {
                            "Settings"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.page = if this.page == Page::Main {
                                Page::Settings
                            } else {
                                Page::Main
                            };
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("theme")
                    .ghost()
                    .small()
                    .icon(if is_dark {
                        IconName::Sun
                    } else {
                        IconName::Moon
                    })
                    .tooltip(if is_dark {
                        "Switch to light theme"
                    } else {
                        "Switch to dark theme"
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_theme(window, cx))),
            )
            .map(|this| {
                let _ = window;
                this
            })
    }

    fn section_title(label: &'static str, cx: &App) -> Div {
        h_flex().justify_between().items_center().child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(cx.theme().muted_foreground)
                .child(label.to_uppercase()),
        )
    }

    fn render_payload(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, drop_bg, muted) = (theme.border, theme.drop_target, theme.muted_foreground);
        let empty = !self.has_payload();

        let mut items = v_flex().gap_1();
        for (i, path) in self.files.iter().enumerate() {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let is_dir = path.is_dir();
            let detail = if is_dir {
                "folder".to_string()
            } else {
                std::fs::metadata(path)
                    .map(|m| human_size(m.len()))
                    .unwrap_or_default()
            };
            items = items.child(item_row(
                SharedString::from(format!("file-{i}")),
                if is_dir {
                    IconName::Folder
                } else {
                    IconName::File
                },
                name,
                detail,
                cx.listener(move |this, _, _, cx| {
                    if i < this.files.len() {
                        this.files.remove(i);
                    }
                    cx.notify();
                }),
                cx,
            ));
        }
        for (i, text) in self.texts.iter().enumerate() {
            let is_url = text.starts_with("http://") || text.starts_with("https://");
            items = items.child(item_row(
                SharedString::from(format!("text-{i}")),
                if is_url {
                    IconName::Link
                } else {
                    IconName::Type
                },
                describe_payload(&if is_url {
                    Payload::Url(text.clone())
                } else {
                    Payload::Text(text.clone())
                }),
                if is_url { "link".into() } else { "text".into() },
                cx.listener(move |this, _, _, cx| {
                    if i < this.texts.len() {
                        this.texts.remove(i);
                    }
                    cx.notify();
                }),
                cx,
            ));
        }

        v_flex()
            .gap_2()
            .child(Self::section_title("Send", cx))
            .child(
                v_flex()
                    .id("dropzone")
                    .p_3()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_dashed()
                    .border_color(border)
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style.bg(drop_bg).border_color(drop_bg)
                    })
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                        for p in paths.paths() {
                            if !this.files.contains(p) {
                                this.files.push(p.clone());
                            }
                        }
                        cx.notify();
                    }))
                    .when(empty, |this| {
                        this.child(
                            v_flex()
                                .py_3()
                                .items_center()
                                .gap_1()
                                .text_color(muted)
                                .child(Icon::new(IconName::Upload).size_6())
                                .child(div().text_sm().child("Drop files or folders here")),
                        )
                    })
                    .when(!empty, |this| this.child(items))
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_center()
                            .child(
                                Button::new("add-files")
                                    .small()
                                    .outline()
                                    .icon(IconName::FilePlus)
                                    .label("Files")
                                    .on_click(cx.listener(|this, _, _, cx| this.pick(false, cx))),
                            )
                            .child(
                                Button::new("add-folder")
                                    .small()
                                    .outline()
                                    .icon(IconName::FolderPlus)
                                    .label("Folder")
                                    .on_click(cx.listener(|this, _, _, cx| this.pick(true, cx))),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.text_input).small()))
                    .child(
                        Button::new("add-text")
                            .small()
                            .icon(IconName::Plus)
                            .tooltip("Add text")
                            .on_click(cx.listener(|this, _, window, cx| this.add_text(window, cx))),
                    ),
            )
    }

    fn render_devices(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (hover_bg, muted) = (theme.accent, theme.muted_foreground);
        let can_send = self.has_payload() || !self.text_input.read(cx).value().trim().is_empty();

        let mut list = v_flex().gap_1();
        if self.model.devices.is_empty() {
            let hint = match &self.model.discovery_error {
                Some(e) => format!("Discovery failed: {e}"),
                None => "On Android, open Quick Share and set visibility to “Everyone”. Both devices must be on the same network.".into(),
            };
            list = list.child(
                v_flex()
                    .py_4()
                    .px_2()
                    .items_center()
                    .gap_2()
                    .text_color(muted)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(IconName::Radar).size_4())
                            .child("Looking for devices…"),
                    )
                    .child(div().text_xs().text_center().child(hint)),
            );
        }
        for device in &self.model.devices {
            let d = device.clone();
            let d2 = device.clone();
            list = list.child(
                h_flex()
                    .id(SharedString::from(format!("dev-{}", device.endpoint_id)))
                    .px_2()
                    .py_2()
                    .gap_3()
                    .rounded_md()
                    .items_center()
                    .hover(move |s| s.bg(hover_bg))
                    .when(can_send, |this| this.cursor_pointer())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.has_payload() || !this.text_input.read(cx).value().trim().is_empty()
                        {
                            this.send_to(d.clone(), window, cx);
                        }
                    }))
                    .child(Icon::new(device_icon(device.device_type)).size_5())
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_medium().truncate().child(device.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(device.device_type.label()),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("send-{}", device.endpoint_id)))
                            .primary()
                            .small()
                            .icon(IconName::Send)
                            .label("Send")
                            .disabled(!can_send)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.send_to(d2.clone(), window, cx)
                            })),
                    ),
            );
        }

        let list = list.child(
            h_flex()
                .gap_2()
                .pt_1()
                .child(div().flex_1().child(Input::new(&self.addr_input).small()))
                .child(
                    Button::new("send-addr")
                        .small()
                        .outline()
                        .icon(IconName::Send)
                        .tooltip("Send to this address (device not discovered)")
                        .disabled(!can_send)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.send_to_address(window, cx)),
                        ),
                ),
        );
        v_flex()
            .gap_2()
            .child(
                Self::section_title("Nearby devices", cx).child(
                    Button::new("rescan")
                        .ghost()
                        .xsmall()
                        .icon(IconName::RefreshCw)
                        .tooltip("Search again")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.backend.command(Command::Rescan);
                            cx.notify();
                        })),
                ),
            )
            .child(list)
    }

    fn render_transfers(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let any_finished = self.model.transfers.iter().any(|t| !t.state.is_active());
        let mut list = v_flex().gap_2();
        for t in &self.model.transfers {
            list = list.child(self.transfer_row(t, cx));
        }
        v_flex()
            .gap_2()
            .child(
                Self::section_title("Transfers", cx).when(any_finished, |this| {
                    this.child(
                        Button::new("clear")
                            .ghost()
                            .xsmall()
                            .label("Clear")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.model.clear_finished();
                                cx.notify();
                            })),
                    )
                }),
            )
            .child(list)
    }

    fn transfer_row(&self, t: &Transfer, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let status_color = match &t.state {
            TransferState::Done => theme.success,
            TransferState::Failed(_) => theme.danger,
            TransferState::WaitingForUs => theme.warning,
            _ => muted,
        };
        let key = t.key;
        let id_str = match key {
            TransferKey::Out(n) => format!("out-{n}"),
            TransferKey::In(n) => format!("in-{n}"),
        };

        let mut actions = h_flex().gap_1();
        match (&t.state, key) {
            (s, TransferKey::Out(job)) if s.is_active() => {
                actions = actions.child(
                    Button::new(SharedString::from(format!("cancel-{id_str}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .tooltip("Cancel")
                        .on_click(cx.listener(move |this, _, _, _| {
                            this.backend.command(Command::Cancel { job })
                        })),
                );
            }
            (TransferState::Done, TransferKey::In(_)) => {
                if let Some(text) = t.text.clone() {
                    let is_url = text.kind == TextKind::Url;
                    actions = actions.child(
                        Button::new(SharedString::from(format!("copy-{id_str}")))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Copy)
                            .tooltip("Copy")
                            .on_click({
                                let content = text.content.clone();
                                move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        content.clone(),
                                    ))
                                }
                            }),
                    );
                    if is_url {
                        actions = actions.child(
                            Button::new(SharedString::from(format!("open-{id_str}")))
                                .ghost()
                                .xsmall()
                                .icon(IconName::ExternalLink)
                                .tooltip("Open link")
                                .on_click(move |_, _, cx| cx.open_url(&text.content)),
                        );
                    }
                } else if !t.saved.is_empty() {
                    let first = t.saved[0].clone();
                    let single = t.saved.len() == 1;
                    actions = actions.child(
                        Button::new(SharedString::from(format!("reveal-{id_str}")))
                            .ghost()
                            .xsmall()
                            .icon(IconName::FolderOpen)
                            .tooltip("Show in folder")
                            .on_click(move |_, _, cx| cx.reveal_path(&first)),
                    );
                    if single {
                        let file = t.saved[0].clone();
                        actions = actions.child(
                            Button::new(SharedString::from(format!("openf-{id_str}")))
                                .ghost()
                                .xsmall()
                                .icon(IconName::ExternalLink)
                                .tooltip("Open")
                                .on_click(move |_, _, cx| cx.open_with_system(&file)),
                        );
                    }
                }
            }
            _ => {}
        }

        let mut details = t.what.clone();
        if let Some(pin) = &t.pin
            && t.state.is_active()
        {
            details = format!("{details} · PIN {pin}");
        }

        v_flex()
            .p_2()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(if t.outgoing() {
                            IconName::Upload
                        } else {
                            IconName::Download
                        })
                        .size_4()
                        .text_color(status_color),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(div().font_medium().child(t.peer.clone()))
                                    .child(div().text_color(muted).truncate().child(details)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(status_color)
                                    .truncate()
                                    .child(t.status_line()),
                            ),
                    )
                    .child(actions),
            )
            .when(t.state == TransferState::Transferring, |this| {
                this.child(
                    Progress::new(SharedString::from(format!("progress-{id_str}")))
                        .value(t.fraction() * 100.0),
                )
            })
    }
}

fn device_icon(t: DeviceType) -> IconName {
    match t {
        DeviceType::Phone => IconName::Smartphone,
        DeviceType::Tablet => IconName::Tablet,
        DeviceType::Laptop => IconName::Laptop,
        DeviceType::Unknown => IconName::Monitor,
    }
}

fn item_row(
    id: SharedString,
    icon: IconName,
    name: String,
    detail: String,
    on_remove: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .gap_2()
        .items_center()
        .child(Icon::new(icon).size_4().text_color(muted))
        .child(div().flex_1().min_w_0().text_sm().truncate().child(name))
        .child(div().text_xs().text_color(muted).child(detail))
        .child(
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(IconName::X)
                .tooltip("Remove")
                .on_click(on_remove),
        )
}

impl Render for QuickieView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, fg) = (theme.background, theme.foreground);
        v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .child(self.render_header(window, cx))
            .child(
                div()
                    .id("content")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(v_flex().p_4().gap_5().map(|this| {
                        match self.page {
                            Page::Settings => this.child(self.render_settings(cx)),
                            Page::Main => this
                                .child(self.render_payload(cx))
                                .child(self.render_devices(cx))
                                .when(!self.model.transfers.is_empty(), |this| {
                                    this.child(self.render_transfers(cx))
                                }),
                        }
                    })),
            )
    }
}
