//! Frontend-agnostic UI state built from backend events (shared by TUI and GUI).

use std::collections::VecDeque;
use std::path::PathBuf;

use quickie_core::{Device, IncomingRequest, ReceiveEvent, ReceivedText, SendEvent, human_size};

use crate::backend::Event;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferKey {
    Out(u64),
    In(u64),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TransferState {
    Connecting,
    /// Waiting for the other side to accept.
    WaitingForPeer,
    /// Waiting for *us* to accept.
    WaitingForUs,
    Transferring,
    Done,
    Failed(String),
}

impl TransferState {
    pub fn is_active(&self) -> bool {
        !matches!(self, Self::Done | Self::Failed(_))
    }
}

#[derive(Debug, Clone)]
pub struct Transfer {
    pub key: TransferKey,
    pub peer: String,
    pub what: String,
    pub pin: Option<String>,
    pub done: u64,
    pub total: u64,
    pub state: TransferState,
    pub saved: Vec<PathBuf>,
    pub text: Option<ReceivedText>,
}

impl Transfer {
    pub fn outgoing(&self) -> bool {
        matches!(self.key, TransferKey::Out(_))
    }
    /// 0.0 ..= 1.0
    pub fn fraction(&self) -> f32 {
        match self.state {
            TransferState::Done => 1.0,
            _ if self.total == 0 => 0.0,
            _ => (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32,
        }
    }
    pub fn status_line(&self) -> String {
        match &self.state {
            TransferState::Connecting => "Connecting…".into(),
            TransferState::WaitingForPeer => "Waiting for the other device to accept…".into(),
            TransferState::WaitingForUs => "Waiting for you to accept".into(),
            TransferState::Transferring => {
                format!("{} of {}", human_size(self.done), human_size(self.total))
            }
            TransferState::Done if self.outgoing() => "Sent".into(),
            TransferState::Done => match (&self.text, self.saved.len()) {
                (Some(_), _) => "Received".into(),
                (None, 1) => format!("Saved to {}", crate::util::tilde(&self.saved[0])),
                (None, n) => format!(
                    "{n} files saved to {}",
                    crate::util::tilde(&crate::util::reveal_dir(
                        &self.saved,
                        std::path::Path::new(".")
                    ))
                ),
            },
            TransferState::Failed(e) => {
                let mut c = e.chars();
                c.next()
                    .map(|f| f.to_uppercase().chain(c).collect())
                    .unwrap_or_default()
            }
        }
    }
}

/// Things a frontend should react to beyond re-rendering.
#[derive(Debug, Clone)]
pub enum Hint {
    Incoming(IncomingRequest),
    AutoAccepted(IncomingRequest),
    Received(TransferKey),
    SendDone { peer: String, error: Option<String> },
}

#[derive(Default)]
pub struct Model {
    pub devices: Vec<Device>,
    pub transfers: Vec<Transfer>,
    pub pending: VecDeque<IncomingRequest>,
    pub receiving: bool,
    pub receive_error: Option<String>,
    pub discovery_error: Option<String>,
}

impl Model {
    pub fn transfer_mut(&mut self, key: TransferKey) -> Option<&mut Transfer> {
        self.transfers.iter_mut().find(|t| t.key == key)
    }

    pub fn transfer(&self, key: TransferKey) -> Option<&Transfer> {
        self.transfers.iter().find(|t| t.key == key)
    }

    /// Register an outgoing job (call right after `Backend::send`).
    pub fn add_outgoing(&mut self, job: u64, device: &Device, what: String) {
        self.transfers.insert(
            0,
            Transfer {
                key: TransferKey::Out(job),
                peer: device.name.clone(),
                what,
                pin: None,
                done: 0,
                total: 0,
                state: TransferState::Connecting,
                saved: vec![],
                text: None,
            },
        );
    }

    /// Remove finished transfers from the list.
    pub fn clear_finished(&mut self) {
        self.transfers.retain(|t| t.state.is_active());
    }

    /// The user answered the request at the front of the queue (or a specific one).
    pub fn take_pending(&mut self, id: u64) -> Option<IncomingRequest> {
        let idx = self.pending.iter().position(|r| r.id == id)?;
        self.pending.remove(idx)
    }

    pub fn apply(&mut self, ev: Event) -> Option<Hint> {
        match ev {
            Event::DeviceFound(d) => {
                match self
                    .devices
                    .iter_mut()
                    .find(|x| x.endpoint_id == d.endpoint_id)
                {
                    Some(x) => *x = d,
                    None => self.devices.push(d),
                }
                self.devices.sort_by_key(|d| d.name.to_lowercase());
                None
            }
            Event::DeviceLost(id) => {
                self.devices.retain(|d| d.endpoint_id != id);
                None
            }
            Event::DevicesCleared => {
                self.devices.clear();
                None
            }
            Event::DiscoveryError(e) => {
                self.discovery_error = Some(e);
                None
            }
            Event::Receiving { on, error } => {
                self.receiving = on;
                self.receive_error = error;
                None
            }
            Event::Send { job, event } => {
                let t = self.transfer_mut(TransferKey::Out(job))?;
                match event {
                    SendEvent::Connecting => t.state = TransferState::Connecting,
                    SendEvent::Connected { pin } => t.pin = Some(pin),
                    SendEvent::AwaitingConsent => t.state = TransferState::WaitingForPeer,
                    SendEvent::Accepted => t.state = TransferState::Transferring,
                    SendEvent::Progress { sent, total } => {
                        t.state = TransferState::Transferring;
                        t.done = sent;
                        t.total = total;
                    }
                    SendEvent::Completed => t.state = TransferState::Done,
                }
                None
            }
            Event::SendFinished { job, error } => {
                let t = self.transfer_mut(TransferKey::Out(job))?;
                if let Some(e) = &error {
                    t.state = TransferState::Failed(e.clone());
                } else {
                    t.state = TransferState::Done;
                }
                Some(Hint::SendDone {
                    peer: t.peer.clone(),
                    error,
                })
            }
            Event::Receive(ev) => self.apply_receive(ev),
            Event::Request {
                request,
                auto_accepted,
            } => {
                self.transfers.insert(
                    0,
                    Transfer {
                        key: TransferKey::In(request.id),
                        peer: request.sender.clone(),
                        what: request.summary(),
                        pin: Some(request.pin.clone()),
                        done: 0,
                        total: request.total_size,
                        state: if auto_accepted {
                            TransferState::Transferring
                        } else {
                            TransferState::WaitingForUs
                        },
                        saved: vec![],
                        text: None,
                    },
                );
                if auto_accepted {
                    Some(Hint::AutoAccepted(request))
                } else {
                    self.pending.push_back(request.clone());
                    Some(Hint::Incoming(request))
                }
            }
        }
    }

    fn apply_receive(&mut self, ev: ReceiveEvent) -> Option<Hint> {
        match ev {
            ReceiveEvent::Listening { .. } => None,
            // The backend turns requests into `Event::Request`.
            ReceiveEvent::Request(_) => None,
            ReceiveEvent::Progress {
                id,
                received,
                total,
            } => {
                let t = self.transfer_mut(TransferKey::In(id))?;
                t.state = TransferState::Transferring;
                t.done = received;
                t.total = total;
                None
            }
            ReceiveEvent::Completed { id, files, text } => {
                self.pending.retain(|r| r.id != id);
                let t = self.transfer_mut(TransferKey::In(id))?;
                t.state = TransferState::Done;
                t.saved = files;
                t.text = text;
                Some(Hint::Received(TransferKey::In(id)))
            }
            ReceiveEvent::Failed { id, error } => {
                self.pending.retain(|r| r.id != id);
                let t = self.transfer_mut(TransferKey::In(id))?;
                t.state = TransferState::Failed(error);
                None
            }
        }
    }
}

/// Short description of an outgoing payload, e.g. "photo.jpg" or "3 items".
pub fn describe_payload(p: &quickie_core::Payload) -> String {
    match p {
        quickie_core::Payload::Files(f) if f.len() == 1 => f[0]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "1 item".into()),
        quickie_core::Payload::Files(f) => format!("{} items", f.len()),
        quickie_core::Payload::Text(t) => {
            let s: String = t.chars().take(32).collect();
            if t.chars().count() > 32 {
                format!("“{s}…”")
            } else {
                format!("“{s}”")
            }
        }
        quickie_core::Payload::Url(u) => u.clone(),
    }
}
