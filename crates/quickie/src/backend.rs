//! Long-running async service shared by the TUI and GUI: continuous discovery,
//! optional receiving, and outgoing send jobs. Frontends talk to it through
//! channels, so it works from any executor (GPUI's or tokio's).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use quickie_core::{
    CancellationToken, Device, Discovery, DiscoveryEvent, LocalDevice, Payload, ReceiveEvent,
    ReceiverOptions, SendEvent,
};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::settings::Settings;

#[derive(Debug)]
pub enum Command {
    SetReceiving(bool),
    Send {
        job: u64,
        device: Device,
        payload: Payload,
    },
    Cancel {
        job: u64,
    },
    /// Restart mDNS browsing (clears the device list).
    Rescan,
    /// Apply changed settings (name, folder, port, auto-accept). Restarts receiving if needed.
    UpdateSettings(Box<Settings>),
}

#[derive(Debug, Clone)]
pub enum Event {
    DeviceFound(Device),
    DeviceLost(String),
    DevicesCleared,
    Send {
        job: u64,
        event: SendEvent,
    },
    SendFinished {
        job: u64,
        error: Option<String>,
    },
    Receive(ReceiveEvent),
    /// An incoming request; `auto_accepted` when settings accepted it already.
    Request {
        request: quickie_core::IncomingRequest,
        auto_accepted: bool,
    },
    Receiving {
        on: bool,
        error: Option<String>,
    },
    DiscoveryError(String),
}

#[derive(Clone)]
pub struct Backend {
    tx: UnboundedSender<Command>,
    next_job: Arc<AtomicU64>,
}

impl Backend {
    pub fn start(rt: &Handle, settings: &Settings) -> (Self, UnboundedReceiver<Event>) {
        let (tx, cmd_rx) = unbounded_channel();
        let (ev_tx, ev_rx) = unbounded_channel();
        rt.spawn(run(settings.clone(), tx.clone(), cmd_rx, ev_tx));
        (
            Self {
                tx,
                next_job: Arc::new(AtomicU64::new(1)),
            },
            ev_rx,
        )
    }

    pub fn command(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }

    /// Start sending; returns the job id used in `Event::Send*`.
    pub fn send(&self, device: Device, payload: Payload) -> u64 {
        let job = self.next_job.fetch_add(1, Ordering::Relaxed);
        self.command(Command::Send {
            job,
            device,
            payload,
        });
        job
    }
}

async fn run(
    mut settings: Settings,
    cmd_self: UnboundedSender<Command>,
    mut cmds: UnboundedReceiver<Command>,
    events: UnboundedSender<Event>,
) {
    let mut local: LocalDevice = settings.local_device();
    let auto_accept = Arc::new(std::sync::atomic::AtomicBool::new(settings.auto_accept));
    let app_cancel = CancellationToken::new();
    // Linux: nudge Android phones into advertising over mDNS (no-op elsewhere).
    quickie_core::spawn_ble_wakeup(app_cancel.child_token());

    let own_id = local.endpoint_id.clone();
    let start_discovery =
        |events: &UnboundedSender<Event>| match Discovery::start(Some(own_id.clone())) {
            Ok(d) => Some(d),
            Err(e) => {
                let _ = events.send(Event::DiscoveryError(e.to_string()));
                None
            }
        };
    let mut discovery = start_discovery(&events);
    let mut receiver: Option<(u64, CancellationToken)> = None;
    let mut receiver_gen: u64 = 0;
    let (stopped_tx, mut stopped_rx) = unbounded_channel::<u64>();
    let mut jobs: HashMap<u64, CancellationToken> = HashMap::new();
    let (done_tx, mut done_rx) = unbounded_channel::<u64>();

    loop {
        tokio::select! {
            ev = async {
                match discovery.as_mut() {
                    Some(d) => d.next().await,
                    None => std::future::pending().await,
                }
            } => match ev {
                Some(DiscoveryEvent::Found(d)) => { let _ = events.send(Event::DeviceFound(d)); }
                Some(DiscoveryEvent::Lost { endpoint_id }) => { let _ = events.send(Event::DeviceLost(endpoint_id)); }
                None => discovery = None,
            },
            Some(job) = done_rx.recv() => { jobs.remove(&job); }
            Some(generation) = stopped_rx.recv() => {
                if receiver.as_ref().is_some_and(|(g, _)| *g == generation) {
                    receiver = None;
                }
            }
            cmd = cmds.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    Command::Rescan => {
                        drop(discovery.take()); // shut the old browser down first
                        let _ = events.send(Event::DevicesCleared);
                        discovery = start_discovery(&events);
                    }
                    Command::SetReceiving(true) if receiver.is_none() => {
                        let token = app_cancel.child_token();
                        receiver_gen += 1;
                        let generation = receiver_gen;
                        receiver = Some((generation, token.clone()));
                        let (rtx, mut rrx) = unbounded_channel();
                        let opts = ReceiverOptions {
                            local: local.clone(),
                            download_dir: settings.download_dir.clone(),
                            port: settings.port,
                        };
                        let events2 = events.clone();
                        let auto = auto_accept.clone();
                        tokio::spawn(async move {
                            while let Some(ev) = rrx.recv().await {
                                let ev = match ev {
                                    ReceiveEvent::Listening { .. } => {
                                        let _ = events2.send(Event::Receiving { on: true, error: None });
                                        Event::Receive(ev)
                                    }
                                    ReceiveEvent::Request(request) => {
                                        let auto_accepted = auto.load(Ordering::Relaxed);
                                        if auto_accepted {
                                            request.accept();
                                        }
                                        Event::Request { request, auto_accepted }
                                    }
                                    other => Event::Receive(other),
                                };
                                let _ = events2.send(ev);
                            }
                        });
                        let events3 = events.clone();
                        let stopped_tx = stopped_tx.clone();
                        tokio::spawn(async move {
                            let res = quickie_core::run_receiver(opts, rtx, token).await;
                            let _ = stopped_tx.send(generation);
                            let _ = events3.send(Event::Receiving { on: false, error: res.err().map(|e| e.to_string()) });
                        });
                    }
                    Command::SetReceiving(false) => {
                        if let Some((_, t)) = receiver.take() { t.cancel(); }
                    }
                    Command::SetReceiving(true) => {}
                    Command::Send { job, device, payload } => {
                        let token = app_cancel.child_token();
                        jobs.insert(job, token.clone());
                        let local = local.clone();
                        let events = events.clone();
                        let done_tx = done_tx.clone();
                        tokio::spawn(async move {
                            let ev2 = events.clone();
                            let res = quickie_core::send_to_device(&local, &device, payload, token, move |event| {
                                let _ = ev2.send(Event::Send { job, event });
                            }).await;
                            let _ = events.send(Event::SendFinished { job, error: res.err().map(|e| e.to_string()) });
                            let _ = done_tx.send(job);
                        });
                    }
                    Command::UpdateSettings(new) => {
                        auto_accept.store(new.auto_accept, Ordering::Relaxed);
                        let restart = new.device_name != settings.device_name
                            || new.download_dir != settings.download_dir
                            || new.port != settings.port;
                        settings = *new;
                        local = settings.local_device();
                        if restart && let Some((_, t)) = receiver.take() {
                            t.cancel();
                            // Re-enter receiving with the new identity/folder/port once the
                            // old listener has shut down.
                            let cmd_self = cmd_self.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                                let _ = cmd_self.send(Command::SetReceiving(true));
                            });
                        }
                    }
                    Command::Cancel { job } => {
                        if let Some(t) = jobs.get(&job) { t.cancel(); }
                    }
                }
            }
        }
    }
    app_cancel.cancel();
}
