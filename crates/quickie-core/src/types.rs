use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::endpoint::{DeviceType, random_endpoint_id};

/// How this machine presents itself to other devices.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalDevice {
    pub endpoint_id: String,
    pub name: String,
    pub device_type: DeviceType,
}

impl LocalDevice {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            endpoint_id: random_endpoint_id(),
            name: name.into(),
            device_type: DeviceType::Laptop,
        }
    }

    /// Uses the machine's hostname as the visible name.
    pub fn from_system() -> Self {
        Self::new(system_device_name())
    }
}

/// Best-effort human readable machine name.
pub fn system_device_name() -> String {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    let host = host.split('.').next().unwrap_or("").trim().to_owned();
    if host.is_empty() || host == "localhost" {
        "Quickie".to_owned()
    } else {
        host
    }
}

/// A Quick Share receiver found on the local network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub endpoint_id: String,
    pub name: String,
    pub device_type: DeviceType,
    /// Where the receiver listens (IPv6 link-local entries carry their scope id).
    pub addresses: Vec<SocketAddr>,
}

impl Device {
    /// Candidate socket addresses, best first: IPv4, then routable IPv6, then link-local.
    pub fn socket_addrs(&self) -> Vec<SocketAddr> {
        let mut addrs = self.addresses.clone();
        addrs.sort_by_key(|a| {
            let link_local = matches!(a, SocketAddr::V6(v6) if v6.ip().is_unicast_link_local());
            (!a.is_ipv4(), link_local, a.ip().is_loopback())
        });
        addrs.dedup();
        addrs
    }

    pub fn ips(&self) -> Vec<IpAddr> {
        self.socket_addrs().iter().map(|a| a.ip()).collect()
    }
}

/// What to send.
#[derive(Debug, Clone)]
pub enum Payload {
    /// Files and/or directories (directories are sent recursively).
    Files(Vec<PathBuf>),
    /// Plain text (shows up as a text snippet / copy-to-clipboard on the receiver).
    Text(String),
    /// A link (the receiver offers to open it).
    Url(String),
}

impl Payload {
    /// Guess the payload kind from free-form input: existing paths become
    /// files, `http(s)://…` becomes a URL, anything else is text.
    pub fn guess(input: &str) -> Self {
        let p = PathBuf::from(input);
        if p.exists() {
            Self::Files(vec![p])
        } else if input.starts_with("http://") || input.starts_with("https://") {
            Self::Url(input.trim().to_owned())
        } else {
            Self::Text(input.to_owned())
        }
    }
}

/// Metadata about one file in a transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
    pub mime_type: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    Text,
    Url,
    Address,
    PhoneNumber,
}

/// Progress/state notifications for an outgoing transfer.
#[derive(Debug, Clone, PartialEq)]
pub enum SendEvent {
    Connecting,
    /// Handshake done: show this PIN so the user can compare it with the receiver.
    Connected {
        pin: String,
    },
    /// Waiting for the user on the other device to accept.
    AwaitingConsent,
    Accepted,
    Progress {
        sent: u64,
        total: u64,
    },
    Completed,
}
