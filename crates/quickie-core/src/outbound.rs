//! Sending: connect to a receiver, handshake, introduce the payload, wait for
//! consent and stream it.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use prost::Message;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{Instant, interval, timeout};
use tokio_util::sync::CancellationToken;

use crate::crypto::Ukey2Client;
use crate::endpoint::EndpointInfo;
use crate::error::{Error, RejectReason, Result};
use crate::proto::conn::{self, ConnectionRequestFrame, OfflineFrame, v1_frame};
use crate::proto::share::{self, connection_response_frame::Status, file_metadata, text_metadata};
use crate::transport::{
    CHUNK_SIZE, Incoming, SecureWriter, connection_accept, paired_key_encryption,
    paired_key_result, random_id, read_frame, sharing_frame, spawn_reader, v1, write_frame,
};
use crate::types::{LocalDevice, Payload, SendEvent};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const KEEP_ALIVE_EVERY: Duration = Duration::from_secs(10);

struct OutgoingFile {
    path: PathBuf,
    name: String,
    payload_id: i64,
    size: u64,
}

/// Expand files and directories into a flat list of (path, name, parent folder).
fn collect_files(paths: &[PathBuf]) -> Result<Vec<(PathBuf, String, Option<String>)>> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(PathBuf, String, Option<String>)>) -> Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                walk(&path, &format!("{rel}/{name}"), out)?;
            } else if path.is_file() {
                out.push((path, name, Some(rel.to_owned())));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    for p in paths {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| Error::Other(format!("invalid path: {}", p.display())))?;
        if p.is_dir() {
            walk(p, &name, &mut out)?;
        } else if p.is_file() {
            out.push((p.clone(), name, None));
        } else {
            return Err(Error::Other(format!("not found: {}", p.display())));
        }
    }
    if out.is_empty() {
        return Err(Error::Other("nothing to send (empty selection)".into()));
    }
    Ok(out)
}

fn sanitize_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if matches!(
                c,
                '/' | '\\' | '?' | '%' | '*' | ':' | '|' | '"' | '<' | '>' | '='
            ) {
                '_'
            } else {
                c
            }
        })
        .collect()
}

fn file_kind(mime: &str, name: &str) -> file_metadata::Type {
    if mime.starts_with("image/") {
        file_metadata::Type::Image
    } else if mime.starts_with("video/") {
        file_metadata::Type::Video
    } else if mime.starts_with("audio/") {
        file_metadata::Type::Audio
    } else if name.to_ascii_lowercase().ends_with(".apk") {
        file_metadata::Type::AndroidApp
    } else {
        file_metadata::Type::Unknown
    }
}

/// Send `payload` to the receiver at `addr`. `on_event` receives progress;
/// cancel the token to abort (the receiver is told the transfer was cancelled).
pub async fn send_to(
    local: &LocalDevice,
    addr: SocketAddr,
    payload: Payload,
    cancel: CancellationToken,
    mut on_event: impl FnMut(SendEvent) + Send,
) -> Result<()> {
    // Prepare the introduction before touching the network so path errors surface early.
    let mut files = Vec::new();
    let mut text: Option<(i64, Vec<u8>)> = None;
    let mut intro = share::IntroductionFrame::default();
    let mut total: u64 = 0;
    match &payload {
        Payload::Files(paths) => {
            for (path, name, parent) in collect_files(paths)? {
                let size = std::fs::metadata(&path)?.len();
                let mime = mime_guess::from_path(&path)
                    .first_or_octet_stream()
                    .essence_str()
                    .to_owned();
                let payload_id = random_id();
                intro.file_metadata.push(share::FileMetadata {
                    name: Some(sanitize_name(&name)),
                    r#type: Some(file_kind(&mime, &name) as i32),
                    payload_id: Some(payload_id),
                    size: Some(size as i64),
                    mime_type: Some(mime),
                    id: Some(random_id()),
                    parent_folder: parent,
                    ..Default::default()
                });
                total += size;
                files.push(OutgoingFile {
                    path,
                    name: sanitize_name(&name),
                    payload_id,
                    size,
                });
            }
        }
        Payload::Text(t) | Payload::Url(t) => {
            let is_url = matches!(payload, Payload::Url(_));
            let payload_id = random_id();
            let title: String = if is_url {
                t.split("://")
                    .nth(1)
                    .and_then(|r| r.split('/').next())
                    .unwrap_or("Link")
                    .to_owned()
            } else {
                t.chars().take(40).collect()
            };
            intro.text_metadata.push(share::TextMetadata {
                text_title: Some(title),
                r#type: Some(if is_url {
                    text_metadata::Type::Url
                } else {
                    text_metadata::Type::Text
                } as i32),
                payload_id: Some(payload_id),
                size: Some(t.len() as i64),
                id: Some(random_id()),
                ..Default::default()
            });
            total = t.len() as u64;
            text = Some((payload_id, t.as_bytes().to_vec()));
        }
    }

    on_event(SendEvent::Connecting);
    let stream = tokio::select! {
        _ = cancel.cancelled() => return Err(Error::Cancelled),
        r = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)) => r.map_err(|_| Error::Timeout("connecting"))??,
    };
    stream.set_nodelay(true)?;
    let (mut r, mut w) = stream.into_split();

    // --- Plaintext phase: connection request + UKEY2 ---
    let keys = tokio::select! {
        _ = cancel.cancelled() => return Err(Error::Cancelled),
        r = timeout(HANDSHAKE_TIMEOUT, async {
            let info = EndpointInfo::new(local.name.clone(), local.device_type).serialize();
            let request = v1(v1_frame::FrameType::ConnectionRequest, |f| {
                f.connection_request = Some(ConnectionRequestFrame {
                    endpoint_id: Some(local.endpoint_id.clone()),
                    endpoint_name: Some(local.name.clone().into_bytes()),
                    endpoint_info: Some(info),
                    mediums: vec![conn::connection_request_frame::Medium::WifiLan as i32],
                    ..Default::default()
                });
            });
            write_frame(&mut w, &request.encode_to_vec()).await?;

            let client = Ukey2Client::new();
            write_frame(&mut w, &client.client_init).await?;
            let server_init = read_frame(&mut r).await?;
            let finish = client.client_finish.clone();
            let keys = client.finish(&server_init)?;
            write_frame(&mut w, &finish).await?;
            write_frame(&mut w, &connection_accept().encode_to_vec()).await?;
            await_connection_response(&mut r).await?;
            Ok::<_, Error>(keys)
        }) => r.map_err(|_| Error::Timeout("connecting securely"))??,
    };
    on_event(SendEvent::Connected {
        pin: keys.pin.clone(),
    });

    // --- Encrypted phase ---
    let mut writer = SecureWriter::new(w, keys.sender);
    let mut rx = spawn_reader(r, keys.receiver);
    let result = run_session(
        &mut writer,
        &mut rx,
        intro,
        files,
        text,
        total,
        &cancel,
        &mut on_event,
    )
    .await;
    match &result {
        Err(Error::Cancelled) => {
            let _ = writer.send_cancel().await;
            let _ = writer.disconnect().await;
        }
        Err(_) => {
            let _ = writer.disconnect().await;
        }
        Ok(()) => {}
    }
    result
}

async fn await_connection_response<R: AsyncReadExt + Unpin>(r: &mut R) -> Result<()> {
    loop {
        let frame = OfflineFrame::decode(read_frame(r).await?.as_slice())?;
        let Some(v1) = frame.v1 else { continue };
        match v1.r#type() {
            v1_frame::FrameType::ConnectionResponse => {
                let resp = v1.connection_response.unwrap_or_default();
                return if resp.response() == conn::connection_response_frame::ResponseStatus::Accept
                {
                    Ok(())
                } else {
                    Err(Error::Rejected(RejectReason::Declined))
                };
            }
            v1_frame::FrameType::Disconnection => return Err(Error::Closed),
            _ => continue,
        }
    }
}

/// Wait for the next sharing frame, answering keep-alives and honouring cancellation.
async fn next_sharing(
    writer: &mut SecureWriter,
    rx: &mut mpsc::Receiver<Incoming>,
    cancel: &CancellationToken,
) -> Result<share::V1Frame> {
    let mut ka = interval(KEEP_ALIVE_EVERY);
    ka.reset_at(Instant::now() + KEEP_ALIVE_EVERY);
    loop {
        let item = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            _ = ka.tick() => { writer.send_keep_alive(false).await?; continue; }
            item = rx.recv() => item.unwrap_or(Incoming::Disconnected),
        };
        match handle_common(writer, item).await? {
            Some(frame) => return Ok(frame),
            None => continue,
        }
    }
}

/// Handles keep-alives/disconnects/cancels; returns sharing frames to the caller.
async fn handle_common(
    writer: &mut SecureWriter,
    item: Incoming,
) -> Result<Option<share::V1Frame>> {
    match item {
        Incoming::KeepAlive { ack: false } => {
            writer.send_keep_alive(true).await?;
            Ok(None)
        }
        Incoming::KeepAlive { ack: true } | Incoming::FileChunk { .. } => Ok(None),
        Incoming::Disconnected => Err(Error::Closed),
        Incoming::Error(e) => Err(e),
        Incoming::Bytes { data, .. } => match Incoming::sharing(&data).and_then(|f| f.v1) {
            Some(v1) if v1.r#type() == share::v1_frame::FrameType::Cancel => {
                Err(Error::CancelledByPeer)
            }
            Some(v1) => Ok(Some(v1)),
            None => Ok(None),
        },
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_session(
    writer: &mut SecureWriter,
    rx: &mut mpsc::Receiver<Incoming>,
    intro: share::IntroductionFrame,
    files: Vec<OutgoingFile>,
    text: Option<(i64, Vec<u8>)>,
    total: u64,
    cancel: &CancellationToken,
    on_event: &mut (impl FnMut(SendEvent) + Send),
) -> Result<()> {
    use share::v1_frame::FrameType as F;

    writer.send_sharing(&paired_key_encryption()).await?;
    // Both sides exchange PairedKeyEncryption then PairedKeyResult. We don't do
    // contact-based certificates, so we always answer UNABLE.
    loop {
        let f = next_sharing(writer, rx, cancel).await?;
        if f.r#type() == F::PairedKeyEncryption {
            break;
        }
    }
    writer.send_sharing(&paired_key_result()).await?;
    loop {
        let f = next_sharing(writer, rx, cancel).await?;
        if f.r#type() == F::PairedKeyResult {
            break;
        }
    }

    writer
        .send_sharing(&sharing_frame(F::Introduction, |f| {
            f.introduction = Some(intro)
        }))
        .await?;
    on_event(SendEvent::AwaitingConsent);

    let response = loop {
        let f = next_sharing(writer, rx, cancel).await?;
        if f.r#type() == F::Response {
            break f.connection_response.unwrap_or_default();
        }
    };
    match response.status() {
        Status::Accept => {}
        Status::Reject => return Err(Error::Rejected(RejectReason::Declined)),
        Status::NotEnoughSpace => return Err(Error::Rejected(RejectReason::NotEnoughSpace)),
        Status::UnsupportedAttachmentType => {
            return Err(Error::Rejected(RejectReason::UnsupportedType));
        }
        Status::TimedOut => return Err(Error::Rejected(RejectReason::TimedOut)),
        Status::Unknown => return Err(Error::Rejected(RejectReason::Unknown)),
    }
    on_event(SendEvent::Accepted);

    let mut sent: u64 = 0;
    if let Some((id, data)) = text {
        writer.send_bytes(id, &data).await?;
        sent = data.len() as u64;
        on_event(SendEvent::Progress { sent, total });
    }

    let mut buf = vec![0u8; CHUNK_SIZE];
    for file in files {
        let mut fh = tokio::fs::File::open(&file.path).await?;
        let mut offset: u64 = 0;
        while offset < file.size {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            // Service any pending peer traffic without blocking the upload.
            while let Ok(item) = rx.try_recv() {
                handle_common(writer, item).await?;
            }
            let want = CHUNK_SIZE.min((file.size - offset) as usize);
            let n = fh.read(&mut buf[..want]).await?;
            if n == 0 {
                return Err(Error::Other(format!(
                    "{} shrank while sending",
                    file.path.display()
                )));
            }
            writer
                .send_file_chunk(
                    file.payload_id,
                    &file.name,
                    file.size as i64,
                    offset as i64,
                    buf[..n].to_vec(),
                    false,
                )
                .await?;
            offset += n as u64;
            sent += n as u64;
            on_event(SendEvent::Progress { sent, total });
        }
        writer
            .send_file_chunk(
                file.payload_id,
                &file.name,
                file.size as i64,
                offset as i64,
                Vec::new(),
                true,
            )
            .await?;
    }

    // Let the receiver close first so the tail of the data isn't lost to a reset.
    let _ = timeout(Duration::from_secs(15), async {
        while let Some(item) = rx.recv().await {
            match item {
                Incoming::KeepAlive { ack: false } => {
                    let _ = writer.send_keep_alive(true).await;
                }
                Incoming::Disconnected | Incoming::Error(_) => break,
                _ => {}
            }
        }
    })
    .await;
    let _ = writer.disconnect().await;
    on_event(SendEvent::Completed);
    Ok(())
}

/// Try each address of a discovered device until one connects.
pub async fn send_to_device(
    local: &LocalDevice,
    device: &crate::types::Device,
    payload: Payload,
    cancel: CancellationToken,
    mut on_event: impl FnMut(SendEvent) + Send,
) -> Result<()> {
    let addrs = device.socket_addrs();
    let mut last = Error::Other(format!("{} has no usable address", device.name));
    for (i, addr) in addrs.iter().enumerate() {
        match send_to(local, *addr, payload.clone(), cancel.clone(), &mut on_event).await {
            // Only fall through to the next address if we never got connected.
            Err(e @ (Error::Io(_) | Error::Timeout("connecting"))) if i + 1 < addrs.len() => {
                tracing::debug!("{addr} failed: {e}; trying next address");
                last = e;
            }
            other => return other,
        }
    }
    Err(last)
}
