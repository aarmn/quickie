//! Plain command-line commands: `send`, `receive`, `discover`.

use std::io::{IsTerminal, Read, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use indicatif::{ProgressBar, ProgressStyle};
use quickie_core::{
    CancellationToken, Device, Discovery, DiscoveryEvent, IncomingRequest, Payload, ReceiveEvent,
    ReceiverOptions, SendEvent, TextKind, human_size,
};
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout_at};

use crate::settings::Settings;

pub struct SendArgs {
    pub paths: Vec<PathBuf>,
    pub text: Option<String>,
    pub url: Option<String>,
    pub to: Option<String>,
    pub addr: Option<SocketAddr>,
    pub wait: Duration,
}

fn ctrl_c_token() -> CancellationToken {
    let token = CancellationToken::new();
    let t = token.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            t.cancel();
        }
    });
    token
}

fn payload_from(args: &SendArgs) -> Result<Payload> {
    match (&args.text, &args.url, args.paths.is_empty()) {
        (Some(t), None, true) => {
            let text = if t == "-" {
                let mut s = String::new();
                std::io::stdin().read_to_string(&mut s)?;
                s
            } else {
                t.clone()
            };
            Ok(Payload::Text(text))
        }
        (None, Some(u), true) => Ok(Payload::Url(u.clone())),
        (None, None, false) => {
            for p in &args.paths {
                if !p.exists() {
                    bail!("{} does not exist", p.display());
                }
            }
            Ok(Payload::Files(args.paths.clone()))
        }
        (None, None, true) => bail!("nothing to send: pass files, --text or --url"),
        _ => bail!("send either files, --text or --url, not a mix"),
    }
}

pub(crate) fn matches(device: &Device, query: &str) -> bool {
    device.endpoint_id == query || device.name.to_lowercase().contains(&query.to_lowercase())
}

/// Discover devices for up to `wait`, then pick one (by `--to`, automatically
/// if there's only one, or by asking).
async fn pick_device(settings: &Settings, to: Option<&str>, wait: Duration) -> Result<Device> {
    let mut discovery = Discovery::start(Some(settings.endpoint_id.clone()))?;
    let wake = CancellationToken::new();
    quickie_core::spawn_ble_wakeup(wake.clone());
    let _stop_wake = wake.drop_guard();

    eprintln!(
        "🔎 Looking for nearby devices… (on Android: open Quick Share, set visibility to Everyone)"
    );
    let deadline = Instant::now() + wait;
    let mut found: Vec<Device> = Vec::new();
    let mut settle: Option<Instant> = None;
    loop {
        // Once something shows up, give others a moment to appear too.
        let until = settle.map_or(deadline, |s| s.min(deadline));
        match timeout_at(until, discovery.next()).await {
            Ok(Some(DiscoveryEvent::Found(d))) => {
                if let Some(q) = to
                    && matches(&d, q)
                {
                    // Give the remaining address records a moment to arrive.
                    let mut best = d;
                    let grace = Instant::now() + Duration::from_millis(600);
                    while let Ok(Some(DiscoveryEvent::Found(more))) =
                        timeout_at(grace, discovery.next()).await
                    {
                        if more.endpoint_id == best.endpoint_id {
                            best = more;
                        }
                    }
                    return Ok(best);
                }
                if !found.iter().any(|x| x.endpoint_id == d.endpoint_id) {
                    found.push(d);
                }
                settle.get_or_insert(Instant::now() + Duration::from_millis(1500));
            }
            Ok(Some(DiscoveryEvent::Lost { endpoint_id })) => {
                found.retain(|d| d.endpoint_id != endpoint_id)
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    if let Some(q) = to {
        bail!("no device matching {q:?} found within {}s", wait.as_secs());
    }
    match found.len() {
        0 => bail!(
            "no devices found within {}s. Make sure the receiver is on the same network and visible.",
            wait.as_secs()
        ),
        1 => Ok(found.remove(0)),
        _ if !std::io::stdin().is_terminal() => {
            bail!("several devices found; choose one with --to")
        }
        _ => {
            for (i, d) in found.iter().enumerate() {
                eprintln!(
                    "  [{}] {} {}  ({})",
                    i + 1,
                    d.device_type.icon(),
                    d.name,
                    d.device_type.label()
                );
            }
            loop {
                eprint!("Send to which device? [1-{}]: ", found.len());
                std::io::stderr().flush()?;
                let mut line = String::new();
                std::io::stdin().read_line(&mut line)?;
                if let Ok(n) = line.trim().parse::<usize>()
                    && (1..=found.len()).contains(&n)
                {
                    return Ok(found.swap_remove(n - 1));
                }
            }
        }
    }
}

pub async fn send(settings: &Settings, args: SendArgs) -> Result<()> {
    let payload = payload_from(&args)?;
    let local = settings.local_device();
    let cancel = ctrl_c_token();

    let bar = ProgressBar::new(0);
    bar.set_style(
        ProgressStyle::with_template(
            "{spinner} {msg:30} [{bar:30}] {bytes}/{total_bytes} {bytes_per_sec}",
        )
        .expect("valid template")
        .progress_chars("█▉▊▋▌▍▎▏ "),
    );
    let on_event = {
        let bar = bar.clone();
        move |e: SendEvent| match e {
            SendEvent::Connecting => bar.set_message("connecting…"),
            SendEvent::Connected { pin } => {
                bar.println(format!("🔐 PIN {pin} — check it matches the other screen"));
            }
            SendEvent::AwaitingConsent => {
                bar.enable_steady_tick(Duration::from_millis(120));
                bar.set_message("waiting for the other device to accept…");
            }
            SendEvent::Accepted => bar.set_message("sending"),
            SendEvent::Progress { sent, total } => {
                bar.set_length(total);
                bar.set_position(sent);
            }
            SendEvent::Completed => bar.set_message("done"),
        }
    };

    let result = if let Some(addr) = args.addr {
        quickie_core::send_to(&local, addr, payload, cancel, on_event).await
    } else {
        let device = pick_device(settings, args.to.as_deref(), args.wait).await?;
        eprintln!(
            "➡  Sending to {} {}",
            device.device_type.icon(),
            device.name
        );
        quickie_core::send_to_device(&local, &device, payload, cancel, on_event).await
    };
    match result {
        Ok(()) => {
            bar.finish_with_message("✅ sent");
            Ok(())
        }
        Err(e) => {
            bar.abandon_with_message("❌ failed");
            Err(e.into())
        }
    }
}

pub async fn discover(settings: &Settings, wait: Duration, json: bool) -> Result<()> {
    let mut discovery = Discovery::start(Some(settings.endpoint_id.clone()))?;
    let wake = CancellationToken::new();
    quickie_core::spawn_ble_wakeup(wake.clone());
    let _stop_wake = wake.drop_guard();
    if !json {
        eprintln!(
            "🔎 Listening for Quick Share devices for {}s…",
            wait.as_secs()
        );
    }
    let deadline = Instant::now() + wait;
    while let Ok(Some(ev)) = timeout_at(deadline, discovery.next()).await {
        match ev {
            DiscoveryEvent::Found(d) if json => println!(
                "{}",
                serde_json::json!({
                    "event": "found", "id": d.endpoint_id, "name": d.name, "type": d.device_type.label(),
                    "addresses": d.socket_addrs().iter().map(|a| a.to_string()).collect::<Vec<_>>(),
                })
            ),
            DiscoveryEvent::Found(d) => {
                let addrs: Vec<String> = d.socket_addrs().iter().map(|a| a.to_string()).collect();
                println!(
                    "{} {:<24} id={} {}",
                    d.device_type.icon(),
                    d.name,
                    d.endpoint_id,
                    addrs.join(" ")
                );
            }
            DiscoveryEvent::Lost { endpoint_id } if json => {
                println!(
                    "{}",
                    serde_json::json!({"event": "lost", "id": endpoint_id})
                )
            }
            DiscoveryEvent::Lost { endpoint_id } => println!("   (gone: {endpoint_id})"),
        }
    }
    Ok(())
}

pub struct ReceiveArgs {
    pub dir: Option<PathBuf>,
    pub yes: bool,
    pub notify: bool,
    pub port: u16,
    pub once: bool,
}

pub async fn receive(settings: &Settings, args: ReceiveArgs) -> Result<()> {
    let dir = args
        .dir
        .clone()
        .unwrap_or_else(|| settings.download_dir.clone());
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let cancel = ctrl_c_token();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let port = if args.port != 0 {
        args.port
    } else {
        settings.port
    };
    let auto_accept = args.yes || settings.auto_accept;
    let opts = ReceiverOptions {
        local: settings.local_device(),
        download_dir: dir.clone(),
        port,
    };
    let server = tokio::spawn(quickie_core::run_receiver(opts, tx, cancel.clone()));

    let interactive =
        !args.notify && !(args.yes || settings.auto_accept) && std::io::stdin().is_terminal();
    let mut bar: Option<ProgressBar> = None;
    while let Some(ev) = tokio::select! { _ = cancel.cancelled() => None, ev = rx.recv() => ev } {
        match ev {
            ReceiveEvent::Listening { port } => eprintln!(
                "📡 Visible as {:?} (port {port}). Saving to {}. Ctrl-C to stop.",
                settings.device_name,
                crate::util::tilde(&dir)
            ),
            ReceiveEvent::Request(req) => {
                eprintln!("\n📥 {} wants to send {}", req.sender, req.summary());
                eprintln!("   PIN {}", req.pin);
                for f in req.files.iter().take(10) {
                    eprintln!("   • {} ({})", f.name, human_size(f.size));
                }
                if req.files.len() > 10 {
                    eprintln!("   … and {} more", req.files.len() - 10);
                }
                if auto_accept {
                    eprintln!("   auto-accepted");
                    req.accept();
                } else if args.notify {
                    ask_via_notification(req);
                } else if interactive {
                    let req2 = req.clone();
                    let yes = tokio::task::spawn_blocking(move || {
                        eprint!("   Accept? [y/N] ");
                        let _ = std::io::stderr().flush();
                        let mut line = String::new();
                        std::io::stdin().read_line(&mut line).ok();
                        matches!(line.trim(), "y" | "Y" | "yes")
                    })
                    .await
                    .unwrap_or(false);
                    if yes { req2.accept() } else { req2.reject() }
                } else {
                    eprintln!("   declined (non-interactive; use --yes or --notify)");
                    req.reject();
                }
            }
            ReceiveEvent::Progress {
                received, total, ..
            } => {
                let b = bar.get_or_insert_with(|| {
                    let b = ProgressBar::new(total);
                    b.set_style(
                        ProgressStyle::with_template(
                            "   [{bar:30}] {bytes}/{total_bytes} {bytes_per_sec}",
                        )
                        .expect("valid template")
                        .progress_chars("█▉▊▋▌▍▎▏ "),
                    );
                    b
                });
                b.set_length(total);
                b.set_position(received);
            }
            ReceiveEvent::Completed { files, text, .. } => {
                if let Some(b) = bar.take() {
                    b.finish_and_clear();
                }
                for f in &files {
                    eprintln!("   ✅ {}", crate::util::tilde(f));
                }
                if let Some(t) = &text {
                    match t.kind {
                        TextKind::Url => eprintln!("   🔗 {}", t.content),
                        _ => eprintln!("   📝 received text:"),
                    }
                    // Text goes to stdout so it can be piped.
                    println!("{}", t.content);
                }
                if args.notify {
                    notify_completed(&files, text.as_ref(), &dir);
                }
                if args.once {
                    cancel.cancel();
                }
            }
            ReceiveEvent::Failed { error, .. } => {
                if let Some(b) = bar.take() {
                    b.abandon();
                }
                eprintln!("   ❌ {error}");
                if args.once {
                    cancel.cancel();
                }
            }
        }
    }
    cancel.cancel();
    server.await??;
    Ok(())
}

/// Ask through a desktop notification with Accept/Decline buttons.
#[cfg(target_os = "linux")]
pub(crate) fn ask_via_notification(req: IncomingRequest) {
    std::thread::spawn(move || {
        let shown = notify_rust::Notification::new()
            .appname("Quickie")
            .summary(&format!("Quick Share from {}", req.sender))
            .body(&format!("{}\nPIN {}", req.summary(), req.pin))
            .icon("document-send")
            .action("accept", "Accept")
            .action("decline", "Decline")
            .timeout(notify_rust::Timeout::Never)
            .show();
        match shown {
            Ok(handle) => handle.wait_for_action(|action| {
                if action == "accept" {
                    req.accept()
                } else {
                    req.reject()
                }
            }),
            Err(e) => {
                tracing::warn!("notification failed ({e}); declining");
                req.reject();
            }
        }
    });
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn ask_via_notification(req: IncomingRequest) {
    tracing::warn!("--notify is only supported on Linux; declining");
    req.reject();
}

#[cfg(target_os = "linux")]
pub(crate) fn notify_completed(
    files: &[PathBuf],
    text: Option<&quickie_core::ReceivedText>,
    dir: &std::path::Path,
) {
    let files = files.to_vec();
    let text = text.cloned();
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        let mut n = notify_rust::Notification::new();
        n.appname("Quickie").icon("document-save");
        let open_target;
        if let Some(t) = &text {
            n.summary(if t.kind == TextKind::Url {
                "Link received"
            } else {
                "Text received"
            })
            .body(&t.content);
            open_target = (t.kind == TextKind::Url).then(|| t.content.clone());
            if open_target.is_some() {
                n.action("open", "Open link");
            }
        } else {
            let summary = match files.len() {
                1 => format!(
                    "Received {}",
                    files[0].file_name().unwrap_or_default().to_string_lossy()
                ),
                n => format!("Received {n} files"),
            };
            n.summary(&summary)
                .body(&crate::util::tilde(&dir))
                .action("open", "Show in folder");
            open_target = Some(crate::util::reveal_dir(&files, &dir).display().to_string());
        }
        if let Ok(handle) = n.show()
            && let Some(target) = open_target
        {
            handle.wait_for_action(|a| {
                if a == "open" {
                    crate::util::open_external(&target);
                }
            });
        }
    });
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn notify_completed(
    _: &[PathBuf],
    _: Option<&quickie_core::ReceivedText>,
    _: &std::path::Path,
) {
}
