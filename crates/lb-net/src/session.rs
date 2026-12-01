//! The encrypted connection between two paired devices.
//!
//! Both sides already hold each other's public key, so the handshake is
//! `Noise_KK`: it succeeds only if each side owns the private key the other
//! paired with, and it gives every session fresh keys.
//!
//! ```text
//! initiator                             responder
//!   MAGIC, ConnKind::Session       ->
//!   initiator public key (32)      ->   not a paired key: hang up
//!   Noise 1: e, es, ss + Hello     ->
//!                                  <-   Noise 2: e, ee, se + Hello
//!   transport frames              <->   transport frames
//! ```
//!
//! The initiator's public key travels in the clear so the responder knows
//! which paired device to expect. It is an identifier, not a secret.

use std::io::{Read, Write};
use std::sync::Arc;

use lb_proto::{ConnKind, DecodeError, Hello, Message, MAGIC, MAX_PLAINTEXT};
use snow::StatelessTransportState;

use crate::identity::Identity;
use crate::pairing::checked_hello;
use crate::wire::{closed_by_peer, read_frame, write_frame};
use crate::{NetError, PROLOGUE};

pub(crate) const SESSION_PARAMS: &str = "Noise_KK_25519_ChaChaPoly_BLAKE2s";

/// The result of a completed handshake: session keys and who is on the
/// other end.
pub struct Handshake {
    noise: StatelessTransportState,
    pub peer_key: [u8; 32],
    pub hello: Hello,
}

impl Handshake {
    /// Turns the handshake into the two halves of the session. `r` and `w`
    /// are the two directions of the stream the handshake ran on; for a TCP
    /// socket, the socket and a clone of it.
    pub fn split<R: Read, W: Write>(self, r: R, w: W) -> (SessionReader<R>, SessionWriter<W>) {
        let noise = Arc::new(self.noise);
        (
            SessionReader { r, noise: noise.clone(), nonce: 0, frame: Vec::new(), plain: Vec::new() },
            SessionWriter { w, noise, nonce: 0, plain: Vec::new(), frame: Vec::new() },
        )
    }
}

/// Dials a session with the paired device that owns `peer_key`. Sends the
/// connection preamble itself.
pub fn connect<S: Read + Write>(stream: &mut S, id: &Identity, peer_key: &[u8; 32], hello: &Hello) -> Result<Handshake, NetError> {
    // A device that does not know this one hangs up without answering.
    connect_inner(stream, id, peer_key, hello).map_err(|e| match e {
        NetError::Io(io) if closed_by_peer(&io) => NetError::Refused,
        other => other,
    })
}

fn connect_inner<S: Read + Write>(stream: &mut S, id: &Identity, peer_key: &[u8; 32], hello: &Hello) -> Result<Handshake, NetError> {
    let mut noise = snow::Builder::new(SESSION_PARAMS.parse()?)
        .prologue(PROLOGUE)?
        .local_private_key(id.private())?
        .remote_public_key(peer_key)?
        .build_initiator()?;
    let mut out = [0u8; 1024];
    let mut payload = [0u8; 1024];

    let mut first = MAGIC.to_vec();
    first.push(ConnKind::Session as u8);
    first.extend_from_slice(id.public());
    stream.write_all(&first)?;
    let n = noise.write_message(&hello.encode(), &mut out)?;
    write_frame(stream, &out[..n])?;

    let mut frame = Vec::new();
    read_frame(stream, &mut frame)?;
    let n = noise.read_message(&frame, &mut payload)?;
    let peer_hello = checked_hello(&payload[..n])?;

    Ok(Handshake { noise: noise.into_stateless_transport_mode()?, peer_key: *peer_key, hello: peer_hello })
}

/// Answers a session. The caller has already read the preamble.
///
/// `hello_for` is given the key the initiator claims and returns this side's
/// [`Hello`] for that device, or `None` if no such device is paired, in which
/// case the connection is dropped without a reply.
pub fn accept<S, F>(stream: &mut S, id: &Identity, hello_for: F) -> Result<Handshake, NetError>
where
    S: Read + Write,
    F: FnOnce(&[u8; 32]) -> Option<Hello>,
{
    let mut peer_key = [0u8; 32];
    stream.read_exact(&mut peer_key)?;
    let hello = hello_for(&peer_key).ok_or(NetError::Refused)?;

    let mut noise = snow::Builder::new(SESSION_PARAMS.parse()?)
        .prologue(PROLOGUE)?
        .local_private_key(id.private())?
        .remote_public_key(&peer_key)?
        .build_responder()?;
    let mut out = [0u8; 1024];
    let mut payload = [0u8; 1024];

    let mut frame = Vec::new();
    read_frame(stream, &mut frame)?;
    // Fails unless the initiator holds the private key for `peer_key`.
    let n = noise.read_message(&frame, &mut payload)?;
    let peer_hello = checked_hello(&payload[..n])?;

    let n = noise.write_message(&hello.encode(), &mut out)?;
    write_frame(stream, &out[..n])?;

    Ok(Handshake { noise: noise.into_stateless_transport_mode()?, peer_key, hello: peer_hello })
}

/// Receiving half. Each direction counts its own messages; the count is the
/// encryption nonce, so a dropped, repeated or reordered frame fails to
/// decrypt and ends the session.
pub struct SessionReader<R> {
    r: R,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
    frame: Vec<u8>,
    plain: Vec<u8>,
}

impl<R: Read> SessionReader<R> {
    /// Blocks for the next message, skipping types this build does not know.
    /// After any error the stream is out of step and the session is over.
    pub fn recv(&mut self) -> Result<Message, NetError> {
        loop {
            read_frame(&mut self.r, &mut self.frame)?;
            self.plain.resize(self.frame.len(), 0);
            let n = self.noise.read_message(self.nonce, &self.frame, &mut self.plain)?;
            self.nonce += 1;
            match Message::decode(&self.plain[..n]) {
                Ok(message) => return Ok(message),
                Err(DecodeError::UnknownType(_)) => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
}

/// Sending half.
pub struct SessionWriter<W> {
    w: W,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
    plain: Vec<u8>,
    frame: Vec<u8>,
}

impl<W: Write> SessionWriter<W> {
    pub fn send(&mut self, message: &Message) -> Result<(), NetError> {
        self.plain.clear();
        message.encode(&mut self.plain);
        if self.plain.len() > MAX_PLAINTEXT {
            return Err(NetError::Protocol("message too large for one frame"));
        }
        self.frame.resize(self.plain.len() + 16, 0);
        let n = self.noise.write_message(self.nonce, &self.plain, &mut self.frame)?;
        self.nonce += 1;
        write_frame(&mut self.w, &self.frame[..n])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{hello, hello_v, skip_preamble, tcp_pair};
    use lb_proto::PROTOCOL_VERSION;
    use std::net::TcpStream;
    use std::thread;

    type Halves = (SessionReader<TcpStream>, SessionWriter<TcpStream>, Hello, [u8; 32]);

    fn halves(stream: TcpStream, hs: Handshake) -> Halves {
        let (hello, key) = (hs.hello.clone(), hs.peer_key);
        let (r, w) = hs.split(stream.try_clone().unwrap(), stream);
        (r, w, hello, key)
    }

    /// A connected, paired pair of sessions: (initiator, responder).
    fn established() -> (Halves, Halves) {
        let (mut a, mut b) = tcp_pair();
        let id_a = Identity::generate();
        let id_b = Identity::generate();
        let (key_a, key_b) = (*id_a.public(), *id_b.public());
        let responder = thread::spawn(move || {
            skip_preamble(&mut b, ConnKind::Session);
            let hs = accept(&mut b, &id_b, |key| (*key == key_a).then(|| hello("b"))).unwrap();
            halves(b, hs)
        });
        let hs = connect(&mut a, &id_a, &key_b, &hello("a")).unwrap();
        (halves(a, hs), responder.join().unwrap())
    }

    #[test]
    fn paired_devices_exchange_messages_both_ways() {
        let ((mut a_r, mut a_w, a_sees, _), (mut b_r, mut b_w, b_sees, _)) = established();
        assert_eq!(a_sees.name, "b");
        assert_eq!(b_sees.name, "a");
        for id in 0..3 {
            a_w.send(&Message::Ping { id }).unwrap();
            assert_eq!(b_r.recv().unwrap(), Message::Ping { id });
            b_w.send(&Message::Pong { id }).unwrap();
            assert_eq!(a_r.recv().unwrap(), Message::Pong { id });
        }
    }

    #[test]
    fn an_unpaired_device_is_refused_without_a_reply() {
        let (mut a, mut b) = tcp_pair();
        let id_a = Identity::generate();
        let id_b = Identity::generate();
        let key_b = *id_b.public();
        let responder = thread::spawn(move || {
            skip_preamble(&mut b, ConnKind::Session);
            accept(&mut b, &id_b, |_| None).map(|_| ())
        });
        let dialled = connect(&mut a, &id_a, &key_b, &hello("a")).map(|_| ());
        assert!(matches!(dialled, Err(NetError::Refused)), "{dialled:?}");
        assert!(matches!(responder.join().unwrap(), Err(NetError::Refused)));
    }

    #[test]
    fn a_device_claiming_a_paired_key_it_does_not_own_is_rejected() {
        let (mut a, mut b) = tcp_pair();
        let id_paired = Identity::generate();
        let id_impostor = Identity::generate();
        let id_b = Identity::generate();
        let (paired_key, key_b) = (*id_paired.public(), *id_b.public());
        let responder = thread::spawn(move || {
            skip_preamble(&mut b, ConnKind::Session);
            accept(&mut b, &id_b, |key| (*key == paired_key).then(|| hello("b"))).map(|_| ())
        });

        // The impostor runs an honest handshake with its own key but claims
        // the paired device's public key in the preamble.
        let mut noise = snow::Builder::new(SESSION_PARAMS.parse().unwrap())
            .prologue(PROLOGUE)
            .unwrap()
            .local_private_key(id_impostor.private())
            .unwrap()
            .remote_public_key(&key_b)
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut first = MAGIC.to_vec();
        first.push(ConnKind::Session as u8);
        first.extend_from_slice(&paired_key);
        a.write_all(&first).unwrap();
        let mut out = [0u8; 1024];
        let n = noise.write_message(&hello("x").encode(), &mut out).unwrap();
        write_frame(&mut a, &out[..n]).unwrap();

        assert!(matches!(responder.join().unwrap(), Err(NetError::Noise(_))));
    }

    #[test]
    fn dialling_the_wrong_device_fails() {
        let (mut a, mut b) = tcp_pair();
        let id_a = Identity::generate();
        let id_b = Identity::generate();
        let id_expected = Identity::generate();
        let key_a = *id_a.public();
        let responder = thread::spawn(move || {
            skip_preamble(&mut b, ConnKind::Session);
            accept(&mut b, &id_b, |key| (*key == key_a).then(|| hello("b"))).map(|_| ())
        });
        // `a` expects the device that owns `id_expected` but reaches `b`.
        let dialled = connect(&mut a, &id_a, id_expected.public(), &hello("a")).map(|_| ());
        assert!(dialled.is_err());
        assert!(responder.join().unwrap().is_err());
    }

    #[test]
    fn an_incompatible_version_is_named_in_the_error() {
        let (mut a, mut b) = tcp_pair();
        let id_a = Identity::generate();
        let id_b = Identity::generate();
        let (key_a, key_b) = (*id_a.public(), *id_b.public());
        let responder = thread::spawn(move || {
            skip_preamble(&mut b, ConnKind::Session);
            accept(&mut b, &id_b, |key| (*key == key_a).then(|| hello("b"))).map(|_| ())
        });
        let _ = connect(&mut a, &id_a, &key_b, &hello_v("a", PROTOCOL_VERSION + 98)).map(|_| ());
        let seen = responder.join().unwrap();
        assert!(matches!(seen, Err(NetError::Version(v)) if v == PROTOCOL_VERSION + 98), "{seen:?}");
    }

    #[test]
    fn a_replayed_frame_ends_the_session() {
        let ((_a_r, mut a_w, ..), (mut b_r, ..)) = established();
        // Send the same ciphertext twice by rewinding the sender's counter.
        a_w.send(&Message::Ping { id: 1 }).unwrap();
        a_w.nonce = 0;
        a_w.send(&Message::Ping { id: 1 }).unwrap();
        assert_eq!(b_r.recv().unwrap(), Message::Ping { id: 1 });
        assert!(matches!(b_r.recv(), Err(NetError::Noise(_))));
    }
}
