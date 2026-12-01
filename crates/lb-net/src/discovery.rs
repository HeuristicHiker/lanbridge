//! Finding other lanbridge devices on the LAN.
//!
//! Each device broadcasts a small UDP announcement every few seconds and
//! answers announcements it hears. An announcement carries the device's
//! public key, name, OS and the TCP port it accepts sessions on:
//!
//! ```text
//! "LBD1" | kind (1) | protocol version (2) | TCP port (2) | OS (1)
//!        | public key (32) | name length (1) | name
//! ```
//!
//! Kinds: `1` announce (broadcast), `2` reply (sent straight back to whoever
//! announced, so a newcomer learns of everyone at once), `3` goodbye.
//!
//! Announcements are not authenticated and do not need to be. All one can do
//! is make a device try an address, and the session handshake there succeeds
//! only for a device holding a paired key. The address a device is reached
//! at is taken from where its packet came from, not from anything it claims.
//!
//! Two sockets are used. One listens on the fixed discovery port for
//! broadcasts. The other, bound to the address of the machine's main network
//! interface, sends them: on machines with virtual adapters (WSL, Hyper-V,
//! VPNs) that is what makes the broadcast leave on the real LAN.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use lb_proto::{Os, DISCOVERY_PORT, PROTOCOL_VERSION};

const MAGIC: &[u8; 4] = b"LBD1";
const MAX_NAME: usize = 64;
/// How often the receive threads wake to see whether they should stop.
const POLL: Duration = Duration::from_secs(1);
/// At most one reply per sender in this time, so two devices can never
/// bounce packets off each other in a loop.
const REPLY_EVERY: Duration = Duration::from_secs(1);

pub(crate) enum Event {
    Found { id: [u8; 32], name: String, os: Os, addr: SocketAddr },
    Lost { id: [u8; 32] },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Announce = 1,
    Reply = 2,
    Goodbye = 3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Packet {
    kind: Kind,
    version: u16,
    tcp_port: u16,
    os: Os,
    id: [u8; 32],
    name: String,
}

impl Packet {
    fn encode(&self) -> Vec<u8> {
        let mut name = self.name.as_str();
        while name.len() > MAX_NAME {
            let mut end = name.len() - 1;
            while !name.is_char_boundary(end) {
                end -= 1;
            }
            name = &name[..end];
        }
        let mut out = Vec::with_capacity(43 + name.len());
        out.extend_from_slice(MAGIC);
        out.push(self.kind as u8);
        out.extend_from_slice(&self.version.to_be_bytes());
        out.extend_from_slice(&self.tcp_port.to_be_bytes());
        out.push(self.os.to_byte());
        out.extend_from_slice(&self.id);
        out.push(name.len() as u8);
        out.extend_from_slice(name.as_bytes());
        out
    }

    fn decode(bytes: &[u8]) -> Option<Packet> {
        if bytes.len() < 43 || &bytes[..4] != MAGIC {
            return None;
        }
        let kind = match bytes[4] {
            1 => Kind::Announce,
            2 => Kind::Reply,
            3 => Kind::Goodbye,
            _ => return None,
        };
        let name_len = bytes[42] as usize;
        if name_len > MAX_NAME {
            return None;
        }
        let name = std::str::from_utf8(bytes.get(43..43 + name_len)?).ok()?;
        Some(Packet {
            kind,
            version: u16::from_be_bytes([bytes[5], bytes[6]]),
            tcp_port: u16::from_be_bytes([bytes[7], bytes[8]]),
            os: Os::from_byte(bytes[9]),
            id: bytes[10..42].try_into().ok()?,
            name: crate::clean_name(name),
        })
    }
}

pub(crate) struct Discovery {
    shared: Arc<Shared>,
}

struct Shared {
    me: Packet,
    listener: Option<Arc<UdpSocket>>,
    sender: Mutex<Option<Sender>>,
    /// Bumped whenever the sending socket is replaced; its old receive
    /// thread sees the change and stops.
    generation: AtomicU64,
    closing: AtomicBool,
    replied: Mutex<HashMap<SocketAddr, Instant>>,
    on_event: Box<dyn Fn(Event) + Send + Sync>,
}

struct Sender {
    ip: Ipv4Addr,
    socket: Arc<UdpSocket>,
}

impl Discovery {
    /// Starts listening for other devices. Nothing is sent until
    /// [`Discovery::announce`] is called.
    ///
    /// The second value is why this device cannot hear broadcasts, if it
    /// cannot (usually another program holding the discovery port). It can
    /// still announce itself and hear the replies.
    pub fn start(
        id: [u8; 32],
        name: &str,
        tcp_port: u16,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> (Discovery, Option<io::Error>) {
        let bound = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)).and_then(|socket| {
            socket.set_read_timeout(Some(POLL))?;
            Ok(Arc::new(socket))
        });
        let (listener, problem) = match bound {
            Ok(socket) => (Some(socket), None),
            Err(e) => (None, Some(e)),
        };
        let shared = Arc::new(Shared {
            me: Packet {
                kind: Kind::Announce,
                version: PROTOCOL_VERSION,
                tcp_port,
                os: Os::current(),
                id,
                name: name.to_string(),
            },
            listener,
            sender: Mutex::new(None),
            generation: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            replied: Mutex::new(HashMap::new()),
            on_event: Box::new(on_event),
        });
        if let Some(socket) = shared.listener.clone() {
            let shared = shared.clone();
            spawn("lanbridge-discovery", move || shared.receive(&socket, None));
        }
        (Discovery { shared }, problem)
    }

    /// Broadcasts this device's announcement. Called every few seconds; also
    /// follows the machine onto a new network when its address changes.
    pub fn announce(&self) {
        let shared = &self.shared;
        let Some(socket) = shared.sending_socket() else { return };
        let _ = socket.send_to(&shared.packet(Kind::Announce), (Ipv4Addr::BROADCAST, DISCOVERY_PORT));
    }

    /// Tells the LAN this device is leaving and stops the receive threads.
    pub fn stop(&self) {
        let shared = &self.shared;
        if shared.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(sender) = shared.sender.lock().unwrap().as_ref() {
            let _ = sender.socket.send_to(&shared.packet(Kind::Goodbye), (Ipv4Addr::BROADCAST, DISCOVERY_PORT));
        }
    }
}

impl Shared {
    fn packet(&self, kind: Kind) -> Vec<u8> {
        Packet { kind, ..self.me.clone() }.encode()
    }

    /// The socket announcements go out on, rebuilt if the machine's main
    /// address has changed since it was made.
    fn sending_socket(self: &Arc<Self>) -> Option<Arc<UdpSocket>> {
        let ip = primary_ipv4()?;
        let mut sender = self.sender.lock().unwrap();
        if let Some(current) = sender.as_ref().filter(|s| s.ip == ip) {
            return Some(current.socket.clone());
        }
        let socket = UdpSocket::bind((ip, 0)).ok()?;
        socket.set_broadcast(true).ok()?;
        socket.set_read_timeout(Some(POLL)).ok()?;
        let socket = Arc::new(socket);
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        *sender = Some(Sender { ip, socket: socket.clone() });
        drop(sender);

        // Replies come back to this socket rather than to the discovery port.
        let (shared, receiving) = (self.clone(), socket.clone());
        spawn("lanbridge-discovery-replies", move || shared.receive(&receiving, Some(generation)));
        Some(socket)
    }

    fn receive(&self, socket: &UdpSocket, generation: Option<u64>) {
        let mut buf = [0u8; 512];
        loop {
            if self.closing.load(Ordering::SeqCst) {
                return;
            }
            if generation.is_some_and(|g| g != self.generation.load(Ordering::SeqCst)) {
                return;
            }
            match socket.recv_from(&mut buf) {
                Ok((len, from)) => self.handle(&buf[..len], from),
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                // Windows reports an earlier send's "port unreachable" as an
                // error on the next receive. It is not about this socket.
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    fn handle(&self, bytes: &[u8], from: SocketAddr) {
        if !crate::is_local_network(from.ip()) {
            return;
        }
        let Some(packet) = Packet::decode(bytes) else { return };
        if packet.id == self.me.id {
            return;
        }
        match packet.kind {
            Kind::Goodbye => (self.on_event)(Event::Lost { id: packet.id }),
            Kind::Announce | Kind::Reply => {
                if packet.kind == Kind::Announce {
                    self.reply(from);
                }
                (self.on_event)(Event::Found {
                    id: packet.id,
                    name: packet.name,
                    os: packet.os,
                    // Where the packet really came from, plus the port it
                    // says it accepts sessions on.
                    addr: SocketAddr::new(from.ip(), packet.tcp_port),
                });
            }
        }
    }

    fn reply(&self, to: SocketAddr) {
        {
            let mut replied = self.replied.lock().unwrap();
            let now = Instant::now();
            if replied.get(&to).is_some_and(|at| now.duration_since(*at) < REPLY_EVERY) {
                return;
            }
            if replied.len() > 256 {
                replied.retain(|_, at| now.duration_since(*at) < REPLY_EVERY);
            }
            replied.insert(to, now);
        }
        let reply = self.packet(Kind::Reply);
        let sender = self.sender.lock().unwrap().as_ref().map(|s| s.socket.clone());
        if let Some(socket) = sender.or_else(|| self.listener.clone()) {
            let _ = socket.send_to(&reply, to);
        }
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    // A machine that cannot start a thread cannot run the app at all.
    thread::Builder::new().name(name.into()).spawn(f).expect("thread starts");
}

/// The address of the interface the default route uses: the one other
/// devices on the LAN can reach. `None` without a network.
///
/// Connecting a UDP socket sends nothing; it only asks the OS which local
/// address it would use to reach the given destination (a documentation-only
/// address that is never contacted).
pub(crate) fn primary_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(name: &str) -> Packet {
        Packet {
            kind: Kind::Announce,
            version: PROTOCOL_VERSION,
            tcp_port: 51234,
            os: Os::Windows,
            id: core::array::from_fn(|i| i as u8),
            name: name.into(),
        }
    }

    #[test]
    fn announcements_round_trip() {
        for kind in [Kind::Announce, Kind::Reply, Kind::Goodbye] {
            let p = Packet { kind, ..packet("Workstation") };
            assert_eq!(Packet::decode(&p.encode()), Some(p));
        }
    }

    #[test]
    fn overlong_names_are_cut_to_fit() {
        let decoded = Packet::decode(&packet(&"é".repeat(60)).encode()).unwrap();
        assert_eq!(decoded.name, "é".repeat(32));
    }

    #[test]
    fn junk_and_truncated_packets_are_ignored() {
        let good = packet("Workstation").encode();
        for len in 0..good.len() {
            assert_eq!(Packet::decode(&good[..len]), None, "length {len}");
        }
        let mut wrong_magic = good.clone();
        wrong_magic[0] = b'X';
        assert_eq!(Packet::decode(&wrong_magic), None);
        let mut wrong_kind = good.clone();
        wrong_kind[4] = 9;
        assert_eq!(Packet::decode(&wrong_kind), None);
        let mut bad_text = good.clone();
        bad_text[43] = 0xff;
        assert_eq!(Packet::decode(&bad_text), None);
    }

    #[test]
    fn names_are_cleaned_on_arrival() {
        let decoded = Packet::decode(&packet("Bad\nName").encode()).unwrap();
        assert_eq!(decoded.name, "BadName");
    }
}
