//! Find Quick Share receivers on the local network via mDNS.

use std::collections::HashMap;
use std::net::{SocketAddr, SocketAddrV6};

use mdns_sd::{ScopedIp, ServiceDaemon, ServiceEvent};

use crate::endpoint::{EndpointInfo, SERVICE_TYPE, endpoint_id_from_instance};
use crate::error::Result;
use crate::types::Device;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryEvent {
    /// A receiver appeared or its details changed.
    Found(Device),
    /// A receiver went away.
    Lost { endpoint_id: String },
}

/// Browses for receivers until dropped.
pub struct Discovery {
    daemon: ServiceDaemon,
    rx: mdns_sd::Receiver<ServiceEvent>,
    ignore_endpoint: Option<String>,
    /// Address records can arrive in several resolutions; keep the union.
    known: HashMap<String, Device>,
}

impl Discovery {
    /// `ignore_endpoint`: our own endpoint id, so we don't list ourselves while also receiving.
    pub fn start(ignore_endpoint: Option<String>) -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let rx = daemon.browse(SERVICE_TYPE)?;
        Ok(Self {
            daemon,
            rx,
            ignore_endpoint,
            known: HashMap::new(),
        })
    }

    pub async fn next(&mut self) -> Option<DiscoveryEvent> {
        loop {
            let ev = self.rx.recv_async().await.ok()?;
            if let Some(ev) = self.translate(ev) {
                return Some(ev);
            }
        }
    }

    fn translate(&mut self, ev: ServiceEvent) -> Option<DiscoveryEvent> {
        match ev {
            ServiceEvent::ServiceResolved(info) => {
                let endpoint_id = endpoint_id_from_fullname(info.get_fullname())?;
                if self.ignore_endpoint.as_deref() == Some(endpoint_id.as_str()) {
                    return None;
                }
                let raw = crate::endpoint::decode_b64url(info.get_property_val_str("n")?)?;
                let ep = EndpointInfo::parse(&raw)?;
                // Short records carry no name: fall back to the mDNS host name.
                let name = ep.name.unwrap_or_else(|| {
                    let host = info
                        .get_hostname()
                        .trim_end_matches('.')
                        .trim_end_matches(".local");
                    if host.is_empty() {
                        format!("Device {endpoint_id}")
                    } else {
                        host.to_owned()
                    }
                });
                let port = info.get_port();
                let addresses: Vec<SocketAddr> = info
                    .get_addresses()
                    .iter()
                    .map(|a| match a {
                        ScopedIp::V4(v4) => SocketAddr::new((*v4.addr()).into(), port),
                        ScopedIp::V6(v6) => {
                            SocketAddrV6::new(*v6.addr(), port, 0, v6.scope_id().index).into()
                        }
                        other => SocketAddr::new(other.to_ip_addr(), port),
                    })
                    .collect();
                let device = self
                    .known
                    .entry(endpoint_id.clone())
                    .or_insert_with(|| Device {
                        endpoint_id,
                        name: name.clone(),
                        device_type: ep.device_type,
                        addresses: vec![],
                    });
                // A changed port means the receiver restarted: old addresses are stale.
                if device.addresses.first().is_some_and(|a| a.port() != port) {
                    device.addresses.clear();
                }
                device.name = name;
                device.device_type = ep.device_type;
                device.addresses.extend(addresses);
                device.addresses.sort();
                device.addresses.dedup();
                Some(DiscoveryEvent::Found(device.clone()))
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                let endpoint_id = endpoint_id_from_fullname(&fullname)?;
                self.known.remove(&endpoint_id);
                Some(DiscoveryEvent::Lost { endpoint_id })
            }
            _ => None,
        }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.daemon.stop_browse(SERVICE_TYPE);
        let _ = self.daemon.shutdown();
    }
}

fn endpoint_id_from_fullname(fullname: &str) -> Option<String> {
    let instance = fullname.strip_suffix(SERVICE_TYPE)?.strip_suffix('.')?;
    endpoint_id_from_instance(instance)
}
