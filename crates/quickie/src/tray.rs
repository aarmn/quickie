//! System tray (StatusNotifierItem, the protocol KDE Plasma and most Linux
//! panels speak). `quickie tray` keeps a receiver running in the background;
//! the menu reaches the same features as the window and the CLI.

use std::path::PathBuf;
use std::sync::LazyLock;

use anyhow::{Context, Result};
use ksni::TrayMethods;
use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};

use crate::backend::{Backend, Command, Event};
use crate::model::{Hint, Model};
use crate::settings::Settings;

struct QuickieTray {
    backend: Backend,
    name: String,
    receiving: bool,
    download_dir: PathBuf,
    /// Receiving was paused while a window we opened is running (it receives itself).
    paused_for_window: bool,
}

static ICON: LazyLock<Vec<ksni::Icon>> = LazyLock::new(|| {
    let decode = || -> Option<ksni::Icon> {
        let decoder = png::Decoder::new(std::io::Cursor::new(
            &include_bytes!("../../../assets/quickie-64.png")[..],
        ));
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut buf).ok()?;
        if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
            return None;
        }
        let mut data = buf[..info.buffer_size()].to_vec();
        for px in data.as_chunks_mut::<4>().0 {
            px.rotate_right(1); // RGBA → ARGB (network byte order)
        }
        Some(ksni::Icon {
            width: info.width as i32,
            height: info.height as i32,
            data,
        })
    };
    decode().into_iter().collect()
});

impl QuickieTray {
    /// Open the window. While it runs, the tray stops receiving so the two
    /// don't advertise the same device twice; it resumes when the window closes.
    fn open_window(&mut self, extra: &[&str]) {
        let exe = std::env::current_exe().unwrap_or_else(|_| "quickie".into());
        let was_receiving = self.receiving;
        match std::process::Command::new(exe)
            .arg("gui")
            .args(extra)
            .spawn()
        {
            Ok(mut child) => {
                if was_receiving {
                    self.paused_for_window = true;
                    self.backend.command(Command::SetReceiving(false));
                }
                let backend = self.backend.clone();
                std::thread::spawn(move || {
                    let _ = child.wait();
                    if was_receiving {
                        backend.command(Command::SetReceiving(true));
                    }
                });
            }
            Err(e) => tracing::warn!("couldn't open the window: {e}"),
        }
    }
}

impl ksni::Tray for QuickieTray {
    fn id(&self) -> String {
        "quickie".into()
    }

    fn title(&self) -> String {
        "Quickie".into()
    }

    fn icon_name(&self) -> String {
        // Themed icon when installed (packages / `quickie integrate`), pixmap otherwise.
        "quickie".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        ICON.clone()
    }

    fn status(&self) -> ksni::Status {
        if self.receiving {
            ksni::Status::Active
        } else {
            ksni::Status::Passive
        }
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "Quickie".into(),
            description: self.status_line(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.open_window(&[]);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: self.status_line(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            CheckmarkItem {
                label: "Receive".into(),
                checked: self.receiving || self.paused_for_window,
                enabled: !self.paused_for_window,
                activate: Box::new(|this: &mut Self| {
                    this.backend.command(Command::SetReceiving(!this.receiving));
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Open Quickie".into(),
                icon_name: "quickie".into(),
                activate: Box::new(|this: &mut Self| this.open_window(&[])),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Open download folder".into(),
                icon_name: "folder-download".into(),
                activate: Box::new(|this: &mut Self| {
                    crate::util::open_external(&this.download_dir.display().to_string())
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Settings…".into(),
                icon_name: "configure".into(),
                activate: Box::new(|this: &mut Self| this.open_window(&["--settings"])),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|_| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

impl QuickieTray {
    fn status_line(&self) -> String {
        if self.paused_for_window {
            "Receiving in the Quickie window".into()
        } else if self.receiving {
            format!("Visible as “{}”", self.name)
        } else {
            "Not receiving".into()
        }
    }
}

pub async fn run(settings: Settings) -> Result<()> {
    let (backend, mut events) = Backend::start(&tokio::runtime::Handle::current(), &settings);
    if settings.receive_on_start {
        backend.command(Command::SetReceiving(true));
    }
    let tray = QuickieTray {
        backend,
        name: settings.device_name.clone(),
        receiving: false,
        download_dir: settings.download_dir.clone(),
        paused_for_window: false,
    };
    let handle = tray.spawn().await.context(
        "no system tray available (needs a StatusNotifierItem host such as KDE Plasma's panel)",
    )?;
    eprintln!("Quickie is in the system tray. Ctrl-C to quit.");

    let mut model = Model::default();
    loop {
        let ev = tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            ev = events.recv() => match ev { Some(ev) => ev, None => break },
        };
        if let Event::Receiving { on, ref error } = ev {
            if let Some(e) = error {
                tracing::warn!("receiving stopped: {e}");
            }
            handle
                .update(move |t: &mut QuickieTray| {
                    t.receiving = on;
                    if on {
                        t.paused_for_window = false;
                    }
                })
                .await;
        }
        match model.apply(ev) {
            Some(Hint::Incoming(req)) => crate::cli::ask_via_notification(req),
            Some(Hint::Received(key)) => {
                if let Some(t) = model.transfer(key) {
                    crate::cli::notify_completed(&t.saved, t.text.as_ref(), &settings.download_dir);
                }
            }
            Some(Hint::AutoAccepted(_)) | Some(Hint::SendDone { .. }) | None => {}
        }
    }
    handle.shutdown().await;
    Ok(())
}
