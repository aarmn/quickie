//! Length-prefixed framing, and the encrypted connection halves used after
//! the UKEY2 handshake.

use std::collections::HashMap;

use prost::Message;
use rand::Rng;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;

use crate::crypto::{Opener, Sealer};
use crate::error::{Error, Result};
use crate::proto::conn::{
    self, ConnectionResponseFrame, DisconnectionFrame, KeepAliveFrame, OfflineFrame, OsInfo,
    PayloadTransferFrame, V1Frame, os_info, payload_transfer_frame as ptf, v1_frame,
};
use crate::proto::share;

/// Upper bound for a single frame; matches other implementations.
pub const MAX_FRAME: usize = 5 * 1024 * 1024;
/// File chunk size.
pub const CHUNK_SIZE: usize = 512 * 1024;

pub async fn read_frame<R: AsyncReadExt + Unpin>(r: &mut R) -> Result<Vec<u8>> {
    let len = match r.read_u32().await {
        Ok(n) => n as usize,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(Error::Closed),
        Err(e) => return Err(e.into()),
    };
    if len > MAX_FRAME {
        return Err(Error::Protocol("frame too large"));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            Error::Closed
        } else {
            e.into()
        }
    })?;
    Ok(buf)
}

pub async fn write_frame<W: AsyncWriteExt + Unpin>(w: &mut W, data: &[u8]) -> Result<()> {
    let mut buf = Vec::with_capacity(data.len() + 4);
    buf.extend_from_slice(&(data.len() as u32).to_be_bytes());
    buf.extend_from_slice(data);
    w.write_all(&buf).await?;
    Ok(())
}

pub fn random_id() -> i64 {
    rand::thread_rng().gen_range(1..i64::MAX)
}

pub fn v1(kind: v1_frame::FrameType, fill: impl FnOnce(&mut V1Frame)) -> OfflineFrame {
    let mut v1 = V1Frame {
        r#type: Some(kind as i32),
        ..Default::default()
    };
    fill(&mut v1);
    OfflineFrame {
        version: Some(conn::offline_frame::Version::V1 as i32),
        v1: Some(v1),
    }
}

pub fn local_os() -> os_info::OsType {
    if cfg!(target_os = "linux") {
        os_info::OsType::Linux
    } else if cfg!(target_os = "windows") {
        os_info::OsType::Windows
    } else if cfg!(target_os = "macos") {
        os_info::OsType::Apple
    } else {
        os_info::OsType::UnknownOsType
    }
}

/// Plaintext connection-level "accept" sent by both sides right after UKEY2.
#[allow(deprecated)] // `status` is deprecated upstream but peers still read it
pub fn connection_accept() -> OfflineFrame {
    v1(v1_frame::FrameType::ConnectionResponse, |f| {
        f.connection_response = Some(ConnectionResponseFrame {
            status: Some(0),
            response: Some(conn::connection_response_frame::ResponseStatus::Accept as i32),
            os_info: Some(OsInfo {
                r#type: Some(local_os() as i32),
            }),
            ..Default::default()
        });
    })
}

pub fn sharing_frame(
    kind: share::v1_frame::FrameType,
    fill: impl FnOnce(&mut share::V1Frame),
) -> share::Frame {
    let mut v1 = share::V1Frame {
        r#type: Some(kind as i32),
        ..Default::default()
    };
    fill(&mut v1);
    share::Frame {
        version: Some(share::frame::Version::V1 as i32),
        v1: Some(v1),
    }
}

pub fn paired_key_encryption() -> share::Frame {
    let mut rng = rand::thread_rng();
    let mut secret_id_hash = vec![0u8; 6];
    let mut signed_data = vec![0u8; 72];
    rng.fill(&mut secret_id_hash[..]);
    rng.fill(&mut signed_data[..]);
    sharing_frame(share::v1_frame::FrameType::PairedKeyEncryption, |f| {
        f.paired_key_encryption = Some(share::PairedKeyEncryptionFrame {
            secret_id_hash: Some(secret_id_hash),
            signed_data: Some(signed_data),
            ..Default::default()
        });
    })
}

pub fn paired_key_result() -> share::Frame {
    sharing_frame(share::v1_frame::FrameType::PairedKeyResult, |f| {
        f.paired_key_result = Some(share::PairedKeyResultFrame {
            status: Some(share::paired_key_result_frame::Status::Unable as i32),
            ..Default::default()
        });
    })
}

/// Write half of an established, encrypted connection.
pub struct SecureWriter {
    w: OwnedWriteHalf,
    sealer: Sealer,
}

impl SecureWriter {
    pub fn new(w: OwnedWriteHalf, sealer: Sealer) -> Self {
        Self { w, sealer }
    }

    pub async fn send_offline(&mut self, frame: &OfflineFrame) -> Result<()> {
        let sealed = self.sealer.seal(&frame.encode_to_vec());
        write_frame(&mut self.w, &sealed).await
    }

    /// Sharing-layer frames travel as BYTES payloads (one data chunk + an empty last chunk).
    pub async fn send_sharing(&mut self, frame: &share::Frame) -> Result<()> {
        self.send_bytes(random_id(), &frame.encode_to_vec()).await
    }

    pub async fn send_bytes(&mut self, id: i64, data: &[u8]) -> Result<()> {
        let total = data.len() as i64;
        self.send_chunk(
            id,
            ptf::payload_header::PayloadType::Bytes,
            None,
            total,
            0,
            data.to_vec(),
            false,
        )
        .await?;
        self.send_chunk(
            id,
            ptf::payload_header::PayloadType::Bytes,
            None,
            total,
            total,
            Vec::new(),
            true,
        )
        .await
    }

    /// `file_name` goes into the payload header too; some receivers require it.
    pub async fn send_file_chunk(
        &mut self,
        id: i64,
        file_name: &str,
        total: i64,
        offset: i64,
        body: Vec<u8>,
        last: bool,
    ) -> Result<()> {
        self.send_chunk(
            id,
            ptf::payload_header::PayloadType::File,
            Some(file_name),
            total,
            offset,
            body,
            last,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)] // mirrors the protobuf fields 1:1
    async fn send_chunk(
        &mut self,
        id: i64,
        kind: ptf::payload_header::PayloadType,
        file_name: Option<&str>,
        total: i64,
        offset: i64,
        body: Vec<u8>,
        last: bool,
    ) -> Result<()> {
        let frame = v1(v1_frame::FrameType::PayloadTransfer, |f| {
            f.payload_transfer = Some(PayloadTransferFrame {
                packet_type: Some(ptf::PacketType::Data as i32),
                payload_header: Some(ptf::PayloadHeader {
                    id: Some(id),
                    r#type: Some(kind as i32),
                    total_size: Some(total),
                    is_sensitive: Some(false),
                    file_name: file_name.map(str::to_owned),
                    ..Default::default()
                }),
                payload_chunk: Some(ptf::PayloadChunk {
                    flags: Some(if last { 1 } else { 0 }),
                    offset: Some(offset),
                    body: Some(body),
                    ..Default::default()
                }),
                ..Default::default()
            });
        });
        self.send_offline(&frame).await
    }

    pub async fn send_keep_alive(&mut self, ack: bool) -> Result<()> {
        let frame = v1(v1_frame::FrameType::KeepAlive, |f| {
            f.keep_alive = Some(KeepAliveFrame {
                ack: Some(ack),
                ..Default::default()
            });
        });
        self.send_offline(&frame).await
    }

    pub async fn send_cancel(&mut self) -> Result<()> {
        self.send_sharing(&sharing_frame(share::v1_frame::FrameType::Cancel, |_| {}))
            .await
    }

    /// Send a disconnection frame and half-close the socket.
    pub async fn disconnect(&mut self) -> Result<()> {
        let frame = v1(v1_frame::FrameType::Disconnection, |f| {
            f.disconnection = Some(DisconnectionFrame::default());
        });
        let res = self.send_offline(&frame).await;
        let _ = self.w.shutdown().await;
        res
    }
}

/// Decoded traffic from the peer.
#[derive(Debug)]
pub enum Incoming {
    /// A completed BYTES payload (sharing frames and text both arrive this way).
    Bytes {
        id: i64,
        data: Vec<u8>,
    },
    FileChunk {
        id: i64,
        offset: i64,
        body: Vec<u8>,
        last: bool,
    },
    KeepAlive {
        ack: bool,
    },
    Disconnected,
    Error(Error),
}

impl Incoming {
    /// Try to interpret a BYTES payload as a sharing-layer frame.
    pub fn sharing(data: &[u8]) -> Option<share::Frame> {
        share::Frame::decode(data).ok().filter(|f| f.v1.is_some())
    }
}

/// Spawn a task that reads, decrypts and reassembles incoming frames.
/// The channel closes after `Disconnected` or `Error`.
pub fn spawn_reader(mut r: OwnedReadHalf, mut opener: Opener) -> mpsc::Receiver<Incoming> {
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        let mut buffers: HashMap<i64, Vec<u8>> = HashMap::new();
        loop {
            let item = match read_frame(&mut r).await.and_then(|raw| opener.open(&raw)) {
                Ok(plain) => match decode_offline(&plain, &mut buffers) {
                    Ok(Some(item)) => item,
                    Ok(None) => continue,
                    Err(e) => Incoming::Error(e),
                },
                Err(Error::Closed) => Incoming::Disconnected,
                Err(e) => Incoming::Error(e),
            };
            let terminal = matches!(item, Incoming::Disconnected | Incoming::Error(_));
            if tx.send(item).await.is_err() || terminal {
                break;
            }
        }
    });
    rx
}

fn decode_offline(plain: &[u8], buffers: &mut HashMap<i64, Vec<u8>>) -> Result<Option<Incoming>> {
    let frame = OfflineFrame::decode(plain)?;
    let Some(v1) = frame.v1 else { return Ok(None) };
    match v1.r#type() {
        v1_frame::FrameType::KeepAlive => Ok(Some(Incoming::KeepAlive {
            ack: v1.keep_alive.map(|k| k.ack()).unwrap_or(false),
        })),
        v1_frame::FrameType::Disconnection => Ok(Some(Incoming::Disconnected)),
        v1_frame::FrameType::PayloadTransfer => {
            let Some(pt) = v1.payload_transfer else {
                return Ok(None);
            };
            if pt.packet_type() != ptf::PacketType::Data {
                // CONTROL frames carry payload errors / cancellations.
                if let Some(ctl) = pt.control_message
                    && ctl.event() == ptf::control_message::EventType::PayloadCanceled
                {
                    return Err(Error::CancelledByPeer);
                }
                return Ok(None);
            }
            let header = pt
                .payload_header
                .ok_or(Error::Protocol("payload without header"))?;
            let chunk = pt
                .payload_chunk
                .ok_or(Error::Protocol("payload without chunk"))?;
            let last = chunk.flags() & 1 == 1;
            let id = header.id();
            match header.r#type() {
                ptf::payload_header::PayloadType::Bytes => {
                    if header.total_size() as usize > MAX_FRAME {
                        return Err(Error::Protocol("bytes payload too large"));
                    }
                    let buf = buffers.entry(id).or_default();
                    if chunk.offset() as usize != buf.len() {
                        buffers.remove(&id);
                        return Err(Error::Protocol("unexpected payload chunk offset"));
                    }
                    buf.extend_from_slice(chunk.body());
                    if last {
                        let data = buffers.remove(&id).unwrap_or_default();
                        return Ok(Some(Incoming::Bytes { id, data }));
                    }
                    Ok(None)
                }
                ptf::payload_header::PayloadType::File => Ok(Some(Incoming::FileChunk {
                    id,
                    offset: chunk.offset(),
                    body: chunk.body.unwrap_or_default(),
                    last,
                })),
                _ => Ok(None),
            }
        }
        _ => Ok(None),
    }
}
