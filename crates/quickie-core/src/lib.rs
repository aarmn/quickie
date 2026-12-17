//! A Quick Share (formerly Nearby Share) implementation: discovery over mDNS,
//! the UKEY2 handshake, encrypted framing, and sending/receiving files, text
//! and links. Frontends (CLI, TUI, GUI) live in the `quickie` crate.

pub mod crypto;
pub mod discovery;
pub mod endpoint;
mod error;
pub mod inbound;
pub mod outbound;
pub mod proto;
pub mod transport;
mod types;

#[cfg(all(target_os = "linux", feature = "ble"))]
pub mod ble;

pub use discovery::{Discovery, DiscoveryEvent};
pub use endpoint::DeviceType;
pub use error::{Error, RejectReason, Result};
pub use inbound::{IncomingRequest, ReceiveEvent, ReceivedText, ReceiverOptions, run_receiver};
pub use outbound::{send_to, send_to_device};
pub use tokio_util::sync::CancellationToken;
pub use types::{Device, FileInfo, LocalDevice, Payload, SendEvent, TextKind, system_device_name};

/// Whether this build can emit the BLE wake-up advertisement.
pub const HAS_BLE: bool = cfg!(all(target_os = "linux", feature = "ble"));

/// Start the BLE wake-up advertisement if supported; a no-op otherwise.
/// Returns immediately; the advertisement stops when `cancel` fires.
pub fn spawn_ble_wakeup(cancel: CancellationToken) {
    #[cfg(all(target_os = "linux", feature = "ble"))]
    tokio::spawn(async move {
        if let Err(e) = ble::advertise_wakeup(cancel).await {
            tracing::warn!("BLE wake-up unavailable: {e}");
        }
    });
    #[cfg(not(all(target_os = "linux", feature = "ble")))]
    let _ = cancel;
}

/// Format a byte count, e.g. `12.4 MB`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// The user's download directory (falls back to home, then cwd).
pub fn default_download_dir() -> std::path::PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| ".".into())
}
