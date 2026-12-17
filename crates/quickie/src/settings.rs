//! Persistent user settings (`$XDG_CONFIG_HOME/quickie/settings.json`).

use std::path::PathBuf;

use quickie_core::{DeviceType, LocalDevice};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Name other devices see.
    pub device_name: String,
    /// Where received files go.
    pub download_dir: PathBuf,
    /// Kept stable so phones recognise us across restarts.
    pub endpoint_id: String,
    /// GUI/TUI: start in receive mode.
    pub receive_on_start: bool,
    /// Accept incoming transfers without asking.
    pub auto_accept: bool,
    /// TCP port for receiving; 0 picks a free one.
    pub port: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device_name: quickie_core::system_device_name(),
            download_dir: quickie_core::default_download_dir(),
            endpoint_id: quickie_core::endpoint::random_endpoint_id(),
            receive_on_start: true,
            auto_accept: false,
            port: 0,
        }
    }
}

impl Settings {
    pub fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("quickie").join("settings.json"))
    }

    /// Load settings, creating the file with defaults on first run.
    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(s) => match serde_json::from_str::<Self>(&s) {
                Ok(mut s) => {
                    if s.endpoint_id.len() != 4 {
                        s.endpoint_id = quickie_core::endpoint::random_endpoint_id();
                    }
                    s
                }
                Err(e) => {
                    tracing::warn!("ignoring invalid {}: {e}", path.display());
                    Self::default()
                }
            },
            Err(_) => {
                let s = Self::default();
                let _ = s.save();
                s
            }
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = Self::path() else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(
            path,
            serde_json::to_string_pretty(self).expect("serializable"),
        )
    }

    pub fn local_device(&self) -> LocalDevice {
        LocalDevice {
            endpoint_id: self.endpoint_id.clone(),
            name: self.device_name.clone(),
            device_type: DeviceType::Laptop,
        }
    }
}
