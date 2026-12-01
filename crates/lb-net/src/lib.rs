//! lanbridge networking.
//!
//! * [`identity`]: the long-term device key, generated on first run.
//! * [`pairing`]: first contact, authenticated by the six digit code.
//! * [`session`]: the encrypted connection between two paired devices.
//! * [`Net`]: the running service the app talks to. It listens, discovers
//!   peers on the LAN, keeps paired peers connected and publishes a
//!   [`Snapshot`] of everything the UI shows.
//!
//! Everything machine specific (device key, paired devices, listening port)
//! lives in the per-user settings folder, never in the source tree.

mod config;
mod discovery;
mod error;
pub mod identity;
mod manager;
pub mod pairing;
pub mod session;
mod wire;

pub use config::default_dir;
pub use error::NetError;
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
}
