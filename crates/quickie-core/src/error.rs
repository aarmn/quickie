use std::fmt;

/// Why a receiver declined a transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    Declined,
    NotEnoughSpace,
    UnsupportedType,
    TimedOut,
    Unknown,
}

impl fmt::Display for RejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Declined => "the receiver declined",
            Self::NotEnoughSpace => "the receiver does not have enough space",
            Self::UnsupportedType => "the receiver does not support this kind of content",
            Self::TimedOut => "the receiver did not respond in time",
            Self::Unknown => "the receiver rejected the transfer",
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("malformed message: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("protocol error: {0}")]
    Protocol(&'static str),
    #[error("peer aborted the handshake ({0})")]
    Ukey2Alert(String),
    #[error("transfer rejected: {0}")]
    Rejected(RejectReason),
    #[error("transfer cancelled")]
    Cancelled,
    #[error("transfer cancelled by the other device")]
    CancelledByPeer,
    #[error("connection closed by the other device")]
    Closed,
    #[error("timed out while {0}")]
    Timeout(&'static str),
    #[error("mDNS error: {0}")]
    Mdns(#[from] mdns_sd::Error),
    #[error("{0}")]
    Other(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
