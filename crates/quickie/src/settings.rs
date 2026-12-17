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
    /// GUI color scheme.
    pub theme: ThemePref,
}

/// GUI color scheme: follow the desktop's light/dark preference or force one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    /// Follow the desktop (and its live changes).
    #[default]
    System,
    Light,
    Dark,
}

// Used by the GUI and TUI; the CLI only parses and stores the value.
#[cfg_attr(not(all(feature = "gui", feature = "tui")), allow(dead_code))]
impl ThemePref {
    pub const ALL: [ThemePref; 3] = [ThemePref::System, ThemePref::Light, ThemePref::Dark];

    pub fn label(self) -> &'static str {
        match self {
            ThemePref::System => "System",
            ThemePref::Light => "Light",
            ThemePref::Dark => "Dark",
        }
    }

    /// The next choice, for UIs that cycle through them.
    pub fn next(self) -> Self {
        match self {
            ThemePref::System => ThemePref::Light,
            ThemePref::Light => ThemePref::Dark,
            ThemePref::Dark => ThemePref::System,
        }
    }

    /// Whether to draw dark, given whether the desktop prefers dark.
    pub fn is_dark(self, system_dark: bool) -> bool {
        match self {
            ThemePref::System => system_dark,
            ThemePref::Light => false,
            ThemePref::Dark => true,
        }
    }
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
            theme: ThemePref::System,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_is_optional_and_lowercase() {
        // Files written before the setting existed still load, with the default.
        let old = r#"{"device_name":"x","endpoint_id":"ABCD","port":0}"#;
        let s: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(s.theme, ThemePref::System);
        assert_eq!(s.device_name, "x");

        let s: Settings = serde_json::from_str(r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(s.theme, ThemePref::Dark);
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["theme"], "dark");
    }

    #[test]
    fn theme_cycle_and_resolution() {
        let mut t = ThemePref::System;
        for _ in 0..ThemePref::ALL.len() {
            t = t.next();
        }
        assert_eq!(t, ThemePref::System);
        assert!(ThemePref::System.is_dark(true));
        assert!(!ThemePref::System.is_dark(false));
        assert!(ThemePref::Dark.is_dark(false));
        assert!(!ThemePref::Light.is_dark(true));
    }
}
