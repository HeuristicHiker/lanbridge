//! lanbridge networking.
//!
//! * [`identity`]: the long-term device key, generated on first run.
//! * [`pairing`]: first contact, authenticated by the six digit code.
//! * [`session`]: the encrypted connection between two paired devices.
//! * [`Net`]: the running service the app talks to. It listens, discovers
//!   peers on the LAN, keeps paired peers connected and publishes a
//!   [`Snapshot`] of everything the UI shows.
//!
//! Apart from the cryptography crates this is written against the standard
//! library only: blocking sockets and a handful of threads, which is plenty
//! for the one or two connections the app ever holds.
//!
//! Everything machine specific (device key, paired devices, listening port)
//! lives in the per-user settings folder, never in the source tree.

mod config;
mod discovery;
mod error;
pub mod identity;
mod instance;
mod manager;
pub mod pairing;
pub mod session;
mod wire;

pub use config::default_dir;
pub use error::NetError;
pub use instance::{activate_running, quit_running, InstanceLock};
pub use manager::{Net, Options, PairingView, PeerView, Snapshot};

/// Mixed into every handshake so a lanbridge handshake can never be confused
/// with another protocol's use of the same Noise patterns.
pub(crate) const PROLOGUE: &[u8] = b"lanbridge/1";

pub(crate) fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

pub(crate) fn key_from_hex(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Makes a name received from another device safe to store and show: no
/// control characters or line breaks, and a bounded length.
pub(crate) fn clean_name(name: &str) -> String {
    let cleaned: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "Unnamed device".into()
    } else {
        cleaned.into()
    }
}

/// True for addresses that can only belong to this machine or its local
/// network: loopback, the private ranges (10/8, 172.16/12, 192.168/16) and
/// link-local. Anything else is the internet, a VPN or a carrier network,
/// and lanbridge does not talk to it.
pub(crate) fn is_local_network(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        std::net::IpAddr::V6(ip) => ip.is_loopback(),
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! Helpers shared by the unit tests.

    use std::io::Read;
    use std::net::{TcpListener, TcpStream};

    use lb_proto::{ConnKind, Hello, Os, RoleClaim, MAGIC, PROTOCOL_VERSION};

    /// Two ends of a real TCP connection over loopback.
    pub fn tcp_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (b, _) = listener.accept().unwrap();
        (a, b)
    }

    pub fn hello(name: &str) -> Hello {
        hello_v(name, PROTOCOL_VERSION)
    }

    pub fn hello_v(name: &str, version: u16) -> Hello {
        Hello {
            version,
            os: Os::MacOs,
            name: name.into(),
            build: "test".into(),
            role: RoleClaim { counter: 3, sender_controls: true },
        }
    }

    /// Does what the accept loop does before handing a connection on.
    pub fn skip_preamble(stream: &mut TcpStream, expected: ConnKind) {
        let mut preamble = [0u8; 5];
        stream.read_exact(&mut preamble).unwrap();
        assert_eq!(&preamble[..4], &MAGIC);
        assert_eq!(preamble[4], expected as u8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_and_rejects_junk() {
        let key: [u8; 32] = core::array::from_fn(|i| (i * 7) as u8);
        assert_eq!(key_from_hex(&to_hex(&key)), Some(key));
        assert_eq!(key_from_hex("abc"), None);
        assert_eq!(key_from_hex(&"zz".repeat(32)), None);
        assert_eq!(key_from_hex(&"é".repeat(32)), None);
    }

    #[test]
    fn only_local_network_addresses_are_accepted() {
        let local = ["127.0.0.1", "10.1.2.3", "172.16.0.9", "172.31.255.1", "192.168.0.15", "169.254.10.10", "::1"];
        let remote = ["8.8.8.8", "172.32.0.1", "100.64.0.1", "192.169.0.1", "203.0.113.5", "2001:db8::1", "fe80::1"];
        for ip in local {
            assert!(is_local_network(ip.parse().unwrap()), "{ip}");
        }
        for ip in remote {
            assert!(!is_local_network(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn names_from_other_devices_are_made_safe() {
        assert_eq!(clean_name("  Studio\nMac\u{7}  "), "StudioMac");
        assert_eq!(clean_name("\n\t"), "Unnamed device");
        assert_eq!(clean_name(&"x".repeat(200)).len(), 64);
    }
}
