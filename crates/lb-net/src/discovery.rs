//! Finding other lanbridge devices on the LAN with mDNS service discovery.
//!
//! Each device advertises `_lanbridge._tcp` with its port and a TXT record
//! holding its public key, name and OS. This is a pure-Rust responder running
//! inside the app: it needs no Bonjour service on Windows and stops with the
//! process.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use lb_proto::{Os, PROTOCOL_VERSION, SERVICE_TYPE};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

pub(crate) enum Event {
    Found(Found),
    /// The advertisement with this full service name went away.
    Lost(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Found {
    /// The device's public key in hex.
    pub id: String,
    pub name: String,
    pub os: Os,
    pub addrs: Vec<SocketAddr>,
    pub fullname: String,
}

pub(crate) struct Discovery {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Discovery {
    /// Starts advertising this device and browsing for others. `on_event` is
    /// called from a background task for every device seen other than this one.
    pub fn start(
        my_id: &str,
        name: &str,
        port: u16,
        on_event: impl Fn(Event) + Send + 'static,
    ) -> Result<Self, mdns_sd::Error> {
        let daemon = ServiceDaemon::new()?;

        // Instance and host names only need to be unique on the LAN; the
        // readable name travels in the TXT record.
        let short = &my_id[..12];
        let props = HashMap::from([
            ("id".to_string(), my_id.to_string()),
            ("name".to_string(), name.to_string()),
            ("os".to_string(), Os::current().as_str().to_string()),
            ("v".to_string(), PROTOCOL_VERSION.to_string()),
        ]);
        let info = ServiceInfo::new(
            SERVICE_TYPE,
            &format!("lanbridge-{short}"),
            &format!("lanbridge-{short}.local."),
            (),
            port,
            props,
        )?
        // Advertise whatever addresses the machine has, and follow changes.
        .enable_addr_auto();
        let fullname = info.get_fullname().to_string();
        daemon.register(info)?;

        let events = daemon.browse(SERVICE_TYPE)?;
        let my_id = my_id.to_string();
        tokio::spawn(async move {
            while let Ok(event) = events.recv_async().await {
                match event {
                    ServiceEvent::ServiceResolved(service) => {
                        let Some(id) = service.get_property_val_str("id") else { continue };
                        if id == my_id || crate::key_from_hex(id).is_none() {
                            continue;
                        }
                        let mut addrs: Vec<SocketAddr> = service
                            .get_addresses_v4()
                            .into_iter()
                            .map(|ip| SocketAddr::new(IpAddr::V4(ip), service.port))
                            .collect();
                        addrs.sort();
                        if addrs.is_empty() {
                            continue;
                        }
                        on_event(Event::Found(Found {
                            id: id.to_string(),
                            name: service.get_property_val_str("name").unwrap_or("Unnamed").to_string(),
                            os: Os::parse(service.get_property_val_str("os").unwrap_or("")),
                            addrs,
                            fullname: service.fullname.clone(),
                        }));
                    }
                    ServiceEvent::ServiceRemoved(_, fullname) => on_event(Event::Lost(fullname)),
                    _ => {}
                }
            }
        });

        Ok(Discovery { daemon, fullname })
    }

    /// Withdraws the advertisement and stops the responder thread. Blocks
    /// briefly so the goodbye packet goes out before the process exits.
    pub fn stop(&self) {
        if let Ok(done) = self.daemon.unregister(&self.fullname) {
            let _ = done.recv_timeout(Duration::from_millis(400));
        }
        if let Ok(done) = self.daemon.shutdown() {
            let _ = done.recv_timeout(Duration::from_millis(400));
        }
    }
}
