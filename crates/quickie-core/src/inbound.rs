//! Receiving: advertise over mDNS, accept connections, ask for consent and
//! write incoming files to disk.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceInfo};
use prost::Message;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::crypto::Ukey2Server;
use crate::endpoint::{DeviceType, EndpointInfo, SERVICE_TYPE, mdns_instance_name};
use crate::error::{Error, Result};
use crate::proto::conn::{OfflineFrame, v1_frame};
use crate::proto::share::{self, connection_response_frame::Status, text_metadata};
use crate::transport::{
    Incoming, SecureWriter, connection_accept, paired_key_encryption, paired_key_result,
    read_frame, sharing_frame, spawn_reader, write_frame,
};
use crate::types::{FileInfo, LocalDevice, TextKind};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub struct ReceiverOptions {
    pub local: LocalDevice,
    pub download_dir: PathBuf,
    /// TCP port to listen on; 0 picks a free one.
    pub port: u16,
}

/// A text/link received from another device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedText {
    pub kind: TextKind,
    pub content: String,
}

#[derive(Debug, Clone)]
pub enum ReceiveEvent {
    Listening {
        port: u16,
    },
    /// Someone wants to send something; call `accept()` or `reject()`.
    Request(IncomingRequest),
    Progress {
        id: u64,
        received: u64,
        total: u64,
    },
    Completed {
        id: u64,
        files: Vec<PathBuf>,
        text: Option<ReceivedText>,
    },
    Failed {
        id: u64,
        error: String,
    },
}

/// An incoming transfer awaiting the user's decision. Cheap to clone.
#[derive(Debug, Clone)]
pub struct IncomingRequest {
    pub id: u64,
    pub sender: String,
    pub device_type: DeviceType,
    pub pin: String,
    pub files: Vec<FileInfo>,
    /// Kind and title of a text/link payload, if that's what is offered.
    pub text: Option<(TextKind, String)>,
    pub total_size: u64,
    decision: Arc<Mutex<Option<oneshot::Sender<bool>>>>,
}

impl IncomingRequest {
    pub fn accept(&self) {
        self.decide(true)
    }
    pub fn reject(&self) {
        self.decide(false)
    }
    fn decide(&self, yes: bool) {
        if let Some(tx) = self.decision.lock().unwrap().take() {
            let _ = tx.send(yes);
        }
    }
    /// One-line human description, e.g. "3 files (12.4 MB)".
    pub fn summary(&self) -> String {
        if let Some((kind, title)) = &self.text {
            let what = match kind {
                TextKind::Url => "a link",
                TextKind::Address => "an address",
                TextKind::PhoneNumber => "a phone number",
                TextKind::Text => "some text",
            };
            return format!("{what}: {title}");
        }
        match self.files.as_slice() {
            [one] => format!("{} ({})", one.name, crate::human_size(one.size)),
            many => format!(
                "{} files ({})",
                many.len(),
                crate::human_size(self.total_size)
            ),
        }
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Advertises this device over mDNS until dropped.
pub struct Advertiser {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Advertiser {
    pub fn start(local: &LocalDevice, port: u16) -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let instance = mdns_instance_name(&local.endpoint_id);
        let host = format!("quickie-{}.local.", local.endpoint_id.to_ascii_lowercase());
        let txt = EndpointInfo::new(local.name.clone(), local.device_type).to_txt_value();
        let info = ServiceInfo::new(
            SERVICE_TYPE,
            &instance,
            &host,
            "",
            port,
            &[("n", txt.as_str())][..],
        )?
        .enable_addr_auto();
        let fullname = info.get_fullname().to_owned();
        daemon.register(info)?;
        Ok(Self { daemon, fullname })
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

/// Listen on both IPv4 and IPv6 (phones may resolve either address family).
/// Falls back to IPv4-only where IPv6 is unavailable.
fn bind_dual_stack(port: u16) -> Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let v6 = || -> std::io::Result<std::net::TcpListener> {
        let s = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
        s.set_only_v6(false)?;
        s.set_reuse_address(true)?;
        s.bind(&std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)).into())?;
        s.listen(128)?;
        Ok(s.into())
    };
    let std_listener = match v6() {
        Ok(l) => l,
        Err(e) => {
            tracing::debug!("IPv6 listen failed ({e}); using IPv4 only");
            std::net::TcpListener::bind(("0.0.0.0", port))?
        }
    };
    std_listener.set_nonblocking(true)?;
    Ok(TcpListener::from_std(std_listener)?)
}

/// Listen for incoming transfers until `cancel` fires.
pub async fn run_receiver(
    opts: ReceiverOptions,
    events: mpsc::UnboundedSender<ReceiveEvent>,
    cancel: CancellationToken,
) -> Result<()> {
    let listener = bind_dual_stack(opts.port)?;
    let port = listener.local_addr()?.port();
    let _adv = Advertiser::start(&opts.local, port)?;
    let _ = events.send(ReceiveEvent::Listening { port });
    tracing::info!("listening on port {port} as {:?}", opts.local.name);

    loop {
        let (stream, peer) = tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            r = listener.accept() => r?,
        };
        tracing::debug!("connection from {peer}");
        let events = events.clone();
        let dir = opts.download_dir.clone();
        let cancel = cancel.child_token();
        tokio::spawn(async move {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let mut state = Transfer::default();
            let res = handle_connection(id, stream, &dir, &events, &cancel, &mut state).await;
            match res {
                Ok(()) => {}
                // Declined by us or abandoned before consent: nothing worth reporting.
                Err(_) if !state.announced => {}
                Err(e) => {
                    state.cleanup_partial();
                    let _ = events.send(ReceiveEvent::Failed {
                        id,
                        error: e.to_string(),
                    });
                }
            }
        });
    }
}

struct IncomingFile {
    path: PathBuf,
    size: u64,
    written: u64,
    handle: Option<tokio::fs::File>,
}

#[derive(Default)]
struct Transfer {
    announced: bool,
    files: HashMap<i64, IncomingFile>,
    completed: Vec<PathBuf>,
}

impl Transfer {
    fn cleanup_partial(&mut self) {
        for f in self.files.values() {
            if f.handle.is_some() || f.written < f.size {
                let _ = std::fs::remove_file(&f.path);
            }
        }
        self.files.clear();
    }
}

fn text_kind(t: text_metadata::Type) -> TextKind {
    match t {
        text_metadata::Type::Url => TextKind::Url,
        text_metadata::Type::Address => TextKind::Address,
        text_metadata::Type::PhoneNumber => TextKind::PhoneNumber,
        _ => TextKind::Text,
    }
}

/// Make a sender-supplied name safe to use as a single path component.
fn safe_component(name: &str) -> Option<String> {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == '\0' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Destination path inside `dir`, honouring a (sanitised) parent folder.
fn destination(dir: &Path, parent: Option<&str>, name: &str) -> PathBuf {
    let mut path = dir.to_path_buf();
    if let Some(parent) = parent {
        for comp in Path::new(parent).components() {
            if let Component::Normal(c) = comp
                && let Some(c) = safe_component(&c.to_string_lossy())
            {
                path.push(c);
            }
        }
    }
    path.push(safe_component(name).unwrap_or_else(|| "file".into()));
    path
}

/// Append " (n)" before the extension until the path is free.
pub fn unique_path(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
    (1..)
        .map(|n| parent.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .expect("unbounded iterator")
}

async fn handle_connection(
    id: u64,
    stream: TcpStream,
    dir: &Path,
    events: &mpsc::UnboundedSender<ReceiveEvent>,
    cancel: &CancellationToken,
    state: &mut Transfer,
) -> Result<()> {
    stream.set_nodelay(true)?;
    let (mut r, mut w) = stream.into_split();

    let (sender, keys) = timeout(HANDSHAKE_TIMEOUT, async {
        // 1. ConnectionRequest (plaintext) carrying the sender's endpoint info.
        let req = OfflineFrame::decode(read_frame(&mut r).await?.as_slice())?;
        let request = req
            .v1
            .and_then(|v| v.connection_request)
            .ok_or(Error::Protocol("expected a connection request"))?;
        let mut info = request
            .endpoint_info
            .as_deref()
            .and_then(EndpointInfo::parse)
            .ok_or(Error::Protocol("connection request without endpoint info"))?;
        if info.name.is_none() {
            info.name = request
                .endpoint_name
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).trim().to_owned())
                .filter(|n| !n.is_empty());
        }
        // 2. UKEY2.
        let client_init = read_frame(&mut r).await?;
        let server = Ukey2Server::new(&client_init)?;
        write_frame(&mut w, &server.server_init).await?;
        let client_finish = read_frame(&mut r).await?;
        let keys = server.finish(&client_finish)?;
        // 3. Plaintext connection responses.
        loop {
            let f = OfflineFrame::decode(read_frame(&mut r).await?.as_slice())?;
            if f.v1.as_ref().map(|v| v.r#type()) == Some(v1_frame::FrameType::ConnectionResponse) {
                break;
            }
        }
        write_frame(&mut w, &connection_accept().encode_to_vec()).await?;
        Ok::<_, Error>((info, keys))
    })
    .await
    .map_err(|_| Error::Timeout("handshaking"))??;

    let pin = keys.pin.clone();
    let mut writer = SecureWriter::new(w, keys.sender);
    let mut rx = spawn_reader(r, keys.receiver);
    writer.send_sharing(&paired_key_encryption()).await?;

    let mut text_payload: Option<(i64, TextKind)> = None;
    let mut total: u64 = 0;
    let mut received: u64 = 0;
    let mut decision_rx: Option<oneshot::Receiver<bool>> = None;

    loop {
        let item = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = writer.send_cancel().await;
                let _ = writer.disconnect().await;
                return Err(Error::Cancelled);
            }
            d = async { decision_rx.as_mut().unwrap().await }, if decision_rx.is_some() => {
                decision_rx = None;
                let accept = d.unwrap_or(false);
                if accept {
                    for f in state.files.values_mut() {
                        if let Some(parent) = f.path.parent() {
                            tokio::fs::create_dir_all(parent).await?;
                        }
                        f.path = unique_path(f.path.clone());
                        f.handle = Some(tokio::fs::File::create(&f.path).await?);
                    }
                }
                let status = if accept { Status::Accept } else { Status::Reject };
                writer.send_sharing(&sharing_frame(share::v1_frame::FrameType::Response, |f| {
                    f.connection_response = Some(share::ConnectionResponseFrame { status: Some(status as i32), ..Default::default() });
                })).await?;
                if !accept {
                    state.announced = false;
                    let _ = writer.disconnect().await;
                    return Ok(());
                }
                continue;
            }
            item = rx.recv() => item.unwrap_or(Incoming::Disconnected),
        };

        match item {
            Incoming::KeepAlive { ack } => {
                if !ack {
                    writer.send_keep_alive(true).await?;
                }
            }
            Incoming::Disconnected => {
                // Successful transfers return from `finish` before this point, so a
                // disconnect after announcing means the transfer did not complete.
                return if state.announced {
                    Err(Error::Closed)
                } else {
                    Ok(())
                };
            }
            Incoming::Error(e) => return Err(e),
            Incoming::FileChunk {
                id: pid,
                offset,
                body,
                last,
            } => {
                let f = state
                    .files
                    .get_mut(&pid)
                    .ok_or(Error::Protocol("chunk for unknown file"))?;
                let handle = f
                    .handle
                    .as_mut()
                    .ok_or(Error::Protocol("file data before consent"))?;
                if offset as u64 != f.written {
                    return Err(Error::Protocol("unexpected file offset"));
                }
                if f.written + body.len() as u64 > f.size {
                    return Err(Error::Protocol("file larger than announced"));
                }
                handle.write_all(&body).await?;
                f.written += body.len() as u64;
                received += body.len() as u64;
                if !body.is_empty() {
                    let _ = events.send(ReceiveEvent::Progress {
                        id,
                        received,
                        total,
                    });
                }
                if last {
                    let mut h = f.handle.take().expect("checked above");
                    h.flush().await?;
                    drop(h);
                    state.completed.push(f.path.clone());
                    if state.files.values().all(|f| f.handle.is_none()) && text_payload.is_none() {
                        finish(id, state, None, events, &mut writer).await;
                        return Ok(());
                    }
                }
            }
            Incoming::Bytes { id: pid, data } => {
                if let Some((tid, kind)) = text_payload
                    && tid == pid
                {
                    let text = ReceivedText {
                        kind,
                        content: String::from_utf8_lossy(&data).into_owned(),
                    };
                    finish(id, state, Some(text), events, &mut writer).await;
                    return Ok(());
                }
                let Some(frame) = Incoming::sharing(&data).and_then(|f| f.v1) else {
                    continue;
                };
                use share::v1_frame::FrameType as F;
                match frame.r#type() {
                    F::PairedKeyEncryption => writer.send_sharing(&paired_key_result()).await?,
                    F::PairedKeyResult => {}
                    F::Cancel => return Err(Error::CancelledByPeer),
                    F::Introduction => {
                        let intro = frame.introduction.unwrap_or_default();
                        let mut files_info = Vec::new();
                        for fm in &intro.file_metadata {
                            let path = destination(dir, fm.parent_folder.as_deref(), fm.name());
                            let size = fm.size().max(0) as u64;
                            total += size;
                            files_info.push(FileInfo {
                                name: fm.name().to_owned(),
                                size,
                                mime_type: fm.mime_type().to_owned(),
                            });
                            state.files.insert(
                                fm.payload_id(),
                                IncomingFile {
                                    path,
                                    size,
                                    written: 0,
                                    handle: None,
                                },
                            );
                        }
                        let text = intro.text_metadata.first().map(|t| {
                            text_payload = Some((t.payload_id(), text_kind(t.r#type())));
                            total += t.size().max(0) as u64;
                            (text_kind(t.r#type()), t.text_title().to_owned())
                        });
                        if files_info.is_empty() && text.is_none() {
                            // Wi-Fi credentials, apps, streams…: not supported.
                            writer
                                .send_sharing(&sharing_frame(F::Response, |f| {
                                    f.connection_response = Some(share::ConnectionResponseFrame {
                                        status: Some(Status::UnsupportedAttachmentType as i32),
                                        ..Default::default()
                                    });
                                }))
                                .await?;
                            let _ = writer.disconnect().await;
                            return Ok(());
                        }
                        let (tx, drx) = oneshot::channel();
                        decision_rx = Some(drx);
                        state.announced = true;
                        let _ = events.send(ReceiveEvent::Request(IncomingRequest {
                            id,
                            sender: sender
                                .name
                                .clone()
                                .unwrap_or_else(|| "Unknown device".into()),
                            device_type: sender.device_type,
                            pin: pin.clone(),
                            files: files_info,
                            text,
                            total_size: total,
                            decision: Arc::new(Mutex::new(Some(tx))),
                        }));
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn finish(
    id: u64,
    state: &mut Transfer,
    text: Option<ReceivedText>,
    events: &mpsc::UnboundedSender<ReceiveEvent>,
    writer: &mut SecureWriter,
) {
    let files = std::mem::take(&mut state.completed);
    state.files.clear();
    let _ = events.send(ReceiveEvent::Completed { id, files, text });
    let _ = writer.disconnect().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_names_stay_inside_dir() {
        let dir = Path::new("/tmp/dl");
        assert_eq!(
            destination(dir, None, "../../etc/passwd"),
            dir.join(".._.._etc_passwd".trim_start_matches('.'))
        );
        assert_eq!(
            destination(dir, Some("../../x/y"), "a.txt"),
            dir.join("x/y/a.txt")
        );
        assert_eq!(destination(dir, Some("/abs"), "..."), dir.join("abs/file"));
        assert!(destination(dir, None, ".bashrc").starts_with(dir));
    }
}
