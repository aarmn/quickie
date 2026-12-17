//! Endpoint identity: endpoint IDs, the "endpoint info" blob and the mDNS
//! service name / TXT record used by Quick Share.

use base64::Engine;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use rand::Rng;
use serde::{Deserialize, Serialize};

/// mDNS service type advertised by every Quick Share receiver.
/// `FC9F5ED42C8A` is the truncated SHA-256 of the Nearby Sharing service id.
pub const SERVICE_TYPE: &str = "_FC9F5ED42C8A._tcp.local.";

/// Protocol constant: "PCP" byte used in the mDNS instance name.
const PCP: u8 = 0x23;
/// First three bytes of the service id hash, embedded in the instance name.
const SERVICE_ID_HASH: [u8; 3] = [0xFC, 0x9F, 0x5E];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum DeviceType {
    #[default]
    Unknown,
    Phone,
    Tablet,
    Laptop,
}

impl DeviceType {
    pub fn from_raw(v: u8) -> Self {
        match v {
            1 => Self::Phone,
            2 => Self::Tablet,
            3 => Self::Laptop,
            _ => Self::Unknown,
        }
    }
    pub fn raw(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Phone => 1,
            Self::Tablet => 2,
            Self::Laptop => 3,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "device",
            Self::Phone => "phone",
            Self::Tablet => "tablet",
            Self::Laptop => "computer",
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            Self::Phone => "📱",
            Self::Tablet => "📟",
            Self::Laptop => "💻",
            Self::Unknown => "📡",
        }
    }
}

/// Random 4-character alphanumeric endpoint id.
pub fn random_endpoint_id() -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut rng = rand::thread_rng();
    (0..4)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

/// Decoded endpoint info.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointInfo {
    /// `None` when the device advertises itself as hidden (contacts-only).
    pub name: Option<String>,
    pub device_type: DeviceType,
}

impl EndpointInfo {
    pub fn new(name: impl Into<String>, device_type: DeviceType) -> Self {
        Self {
            name: Some(name.into()),
            device_type,
        }
    }

    /// Layout: 1 byte `Version(3)|Visibility(1)|DeviceType(3)|Reserved(1)`,
    /// 16 random bytes, 1 byte name length, UTF-8 name.
    pub fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(18 + 64);
        out.push(self.device_type.raw() << 1);
        let mut salt = [0u8; 16];
        rand::thread_rng().fill(&mut salt);
        out.extend_from_slice(&salt);
        let name = self.name.as_deref().unwrap_or("");
        // Truncate at a char boundary so the name stays valid UTF-8.
        let mut end = name.len().min(255);
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        out.push(end as u8);
        out.extend_from_slice(&name.as_bytes()[..end]);
        out
    }

    /// Some phones (notably Samsung) send only the 17-byte header without a
    /// name; that parses with `name: None` and callers fall back to another name.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 17 {
            return None;
        }
        let device_type = DeviceType::from_raw((data[0] >> 1) & 0x07);
        let name = data
            .get(17)
            .and_then(|&len| data.get(18..18 + len as usize))
            .and_then(|bytes| {
                let s = String::from_utf8_lossy(bytes).trim().to_owned();
                (!s.is_empty()).then_some(s)
            });
        Some(Self { name, device_type })
    }

    pub fn to_txt_value(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.serialize())
    }
}

/// mDNS instance name for our endpoint id.
pub fn mdns_instance_name(endpoint_id: &str) -> String {
    let id = endpoint_id.as_bytes();
    let mut bytes = vec![PCP];
    bytes.extend_from_slice(&id[..4]);
    bytes.extend_from_slice(&SERVICE_ID_HASH);
    bytes.extend_from_slice(&[0, 0]);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Extract the endpoint id from a discovered mDNS instance name, verifying
/// that it belongs to Quick Share.
pub fn endpoint_id_from_instance(instance: &str) -> Option<String> {
    let bytes = decode_b64url(instance)?;
    if bytes.len() < 8 || bytes[0] != PCP || bytes[5..8] != SERVICE_ID_HASH {
        return None;
    }
    std::str::from_utf8(&bytes[1..5]).ok().map(str::to_owned)
}

/// URL-safe base64, tolerant of missing or present padding.
pub fn decode_b64url(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    URL_SAFE_NO_PAD
        .decode(s.trim_end_matches('='))
        .ok()
        .or_else(|| URL_SAFE.decode(s).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_info_roundtrip() {
        let info = EndpointInfo::new("My Laptop ✨", DeviceType::Laptop);
        let parsed = EndpointInfo::parse(&info.serialize()).unwrap();
        assert_eq!(parsed, info);
    }

    #[test]
    fn short_samsung_style_record_parses() {
        let mut data = vec![1 << 1];
        data.extend_from_slice(&[7u8; 16]);
        let info = EndpointInfo::parse(&data).unwrap();
        assert_eq!(info.device_type, DeviceType::Phone);
        assert_eq!(info.name, None);
    }

    #[test]
    fn instance_name_roundtrip() {
        let id = "aB3z";
        assert_eq!(
            endpoint_id_from_instance(&mdns_instance_name(id)).as_deref(),
            Some(id)
        );
        assert_eq!(endpoint_id_from_instance("not-quickshare"), None);
    }

    #[test]
    fn long_name_truncates_on_char_boundary() {
        let name = "é".repeat(200); // 400 bytes
        let parsed =
            EndpointInfo::parse(&EndpointInfo::new(name, DeviceType::Phone).serialize()).unwrap();
        assert_eq!(parsed.name.unwrap().len(), 254);
    }
}
