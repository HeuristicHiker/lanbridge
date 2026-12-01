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

use std::sync::Arc;

use lb_proto::{ConnKind, DecodeError, Hello, Message, MAGIC, MAX_PLAINTEXT};
use snow::StatelessTransportState;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};

use crate::identity::Identity;
use crate::pairing::checked_hello;
use crate::wire::{closed_by_peer, read_frame, write_frame};
use crate::{NetError, PROLOGUE};

pub(crate) const SESSION_PARAMS: &str = "Noise_KK_25519_ChaChaPoly_BLAKE2s";

/// A session whose handshake has completed.
pub struct Established<S> {
    pub reader: SessionReader<ReadHalf<S>>,
    pub writer: SessionWriter<WriteHalf<S>>,
    pub peer_key: [u8; 32],
    pub hello: Hello,
}

/// Dials a session with the paired device that owns `peer_key`. Sends the
/// connection preamble itself.
pub async fn connect<S>(stream: S, id: &Identity, peer_key: &[u8; 32], hello: &Hello) -> Result<Established<S>, NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    // A device that does not know this one hangs up without answering.
    connect_inner(stream, id, peer_key, hello).await.map_err(|e| match e {
        NetError::Io(io) if closed_by_peer(&io) => NetError::Refused,
        other => other,
    })
}

async fn connect_inner<S>(mut stream: S, id: &Identity, peer_key: &[u8; 32], hello: &Hello) -> Result<Established<S>, NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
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
    stream.write_all(&first).await?;
    let n = noise.write_message(&hello.encode(), &mut out)?;
    write_frame(&mut stream, &out[..n]).await?;

    let mut frame = Vec::new();
    read_frame(&mut stream, &mut frame).await?;
    let n = noise.read_message(&frame, &mut payload)?;
    let peer_hello = checked_hello(&payload[..n])?;

    Ok(established(stream, noise.into_stateless_transport_mode()?, *peer_key, peer_hello))
}

/// Answers a session. The caller has already read the preamble.
///
/// `hello_for` is given the key the initiator claims and returns this side's
/// [`Hello`] for that device, or `None` if no such device is paired, in which
/// case the connection is dropped without a reply.
pub async fn accept<S, F>(mut stream: S, id: &Identity, hello_for: F) -> Result<Established<S>, NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnOnce(&[u8; 32]) -> Option<Hello>,
{
    let mut peer_key = [0u8; 32];
    stream.read_exact(&mut peer_key).await?;
    let hello = hello_for(&peer_key).ok_or(NetError::Refused)?;

    let mut noise = snow::Builder::new(SESSION_PARAMS.parse()?)
        .prologue(PROLOGUE)?
        .local_private_key(id.private())?
        .remote_public_key(&peer_key)?
        .build_responder()?;
    let mut out = [0u8; 1024];
    let mut payload = [0u8; 1024];

    let mut frame = Vec::new();
    read_frame(&mut stream, &mut frame).await?;
    // Fails unless the initiator holds the private key for `peer_key`.
    let n = noise.read_message(&frame, &mut payload)?;
    let peer_hello = checked_hello(&payload[..n])?;

    let n = noise.write_message(&hello.encode(), &mut out)?;
    write_frame(&mut stream, &out[..n]).await?;

    Ok(established(stream, noise.into_stateless_transport_mode()?, peer_key, peer_hello))
}

fn established<S: AsyncRead + AsyncWrite>(stream: S, noise: StatelessTransportState, peer_key: [u8; 32], hello: Hello) -> Established<S> {
    let noise = Arc::new(noise);
    let (r, w) = tokio::io::split(stream);
    Established {
        reader: SessionReader { r, noise: noise.clone(), nonce: 0, frame: Vec::new(), plain: Vec::new() },
        writer: SessionWriter { w, noise, nonce: 0, plain: Vec::new(), frame: Vec::new() },
        peer_key,
        hello,
    }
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

impl<R: AsyncRead + Unpin> SessionReader<R> {
    /// The next message, skipping types this build does not know.
    ///
    /// Not cancel safe: dropping the future mid-frame desynchronises the
    /// stream. Run it in its own task.
    pub async fn recv(&mut self) -> Result<Message, NetError> {
        loop {
            read_frame(&mut self.r, &mut self.frame).await?;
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

impl<W: AsyncWrite + Unpin> SessionWriter<W> {
    pub async fn send(&mut self, message: &Message) -> Result<(), NetError> {
        self.plain.clear();
        message.encode(&mut self.plain);
        if self.plain.len() > MAX_PLAINTEXT {
            return Err(NetError::Protocol("message too large for one frame"));
        }
        self.frame.resize(self.plain.len() + 16, 0);
        let n = self.noise.write_message(self.nonce, &self.plain, &mut self.frame)?;
        self.nonce += 1;
        write_frame(&mut self.w, &self.frame[..n]).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lb_proto::{Os, RoleClaim, PROTOCOL_VERSION};

    fn hello(name: &str, version: u16) -> Hello {
        Hello {
            version,
            os: Os::MacOs,
            name: name.into(),
            build: "test".into(),
            role: RoleClaim { counter: 3, sender_controls: true },
        }
    }

    async fn skip_preamble(s: &mut tokio::io::DuplexStream) {
        let mut preamble = [0u8; 5];
        s.read_exact(&mut preamble).await.unwrap();
        assert_eq!(&preamble[..4], &MAGIC);
        assert_eq!(preamble[4], ConnKind::Session as u8);
    }

    #[tokio::test]
    async fn paired_devices_exchange_messages_both_ways() {
        let (a, mut b) = tokio::io::duplex(4096);
        let id_a = Identity::generate();
        let id_b = Identity::generate();
        let (key_a, key_b) = (*id_a.public(), *id_b.public());

        let responder = tokio::spawn(async move {
            skip_preamble(&mut b).await;
            accept(b, &id_b, |key| (*key == key_a).then(|| hello("b", PROTOCOL_VERSION))).await.unwrap()
        });
        let mut a = connect(a, &id_a, &key_b, &hello("a", PROTOCOL_VERSION)).await.unwrap();
        let mut b = responder.await.unwrap();

        assert_eq!(a.hello.name, "b");
        assert_eq!(b.hello.name, "a");
        assert_eq!(b.peer_key, key_a);

        for id in 0..3 {
            a.writer.send(&Message::Ping { id }).await.unwrap();
            assert_eq!(b.reader.recv().await.unwrap(), Message::Ping { id });
            b.writer.send(&Message::Pong { id }).await.unwrap();
            assert_eq!(a.reader.recv().await.unwrap(), Message::Pong { id });
        }
    }

    #[tokio::test]
    async fn an_unpaired_device_is_refused_without_a_reply() {
        let (a, mut b) = tokio::io::duplex(4096);
        let id_a = Identity::generate();
        let id_b = Identity::generate();
        let key_b = *id_b.public();

        let responder = tokio::spawn(async move {
            skip_preamble(&mut b).await;
            accept(b, &id_b, |_| None).await.map(|_| ())
        });
        let dialled = connect(a, &id_a, &key_b, &hello("a", PROTOCOL_VERSION)).await.map(|_| ());
        assert!(matches!(dialled, Err(NetError::Refused)), "{dialled:?}");
        assert!(matches!(responder.await.unwrap(), Err(NetError::Refused)));
    }

    #[tokio::test]
    async fn a_device_claiming_a_paired_key_it_does_not_own_is_rejected() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let id_paired = Identity::generate();
        let id_impostor = Identity::generate();
        let id_b = Identity::generate();
        let (paired_key, key_b) = (*id_paired.public(), *id_b.public());

        let responder = tokio::spawn(async move {
            skip_preamble(&mut b).await;
            accept(b, &id_b, |key| (*key == paired_key).then(|| hello("b", PROTOCOL_VERSION))).await.map(|_| ())
        });

        // The impostor runs an honest handshake with its own key but claims
        // the paired device's public key in the preamble.
        let mut noise = snow::Builder::new(SESSION_PARAMS.parse().unwrap())
            .prologue(PROLOGUE).unwrap()
            .local_private_key(id_impostor.private()).unwrap()
            .remote_public_key(&key_b).unwrap()
            .build_initiator().unwrap();
        let mut first = MAGIC.to_vec();
        first.push(ConnKind::Session as u8);
        first.extend_from_slice(&paired_key);
        a.write_all(&first).await.unwrap();
        let mut out = [0u8; 1024];
        let n = noise.write_message(&hello("x", PROTOCOL_VERSION).encode(), &mut out).unwrap();
        write_frame(&mut a, &out[..n]).await.unwrap();

        assert!(matches!(responder.await.unwrap(), Err(NetError::Noise(_))));
    }

    #[tokio::test]
    async fn dialling_the_wrong_device_fails() {
        let (a, mut b) = tokio::io::duplex(4096);
        let id_a = Identity::generate();
        let id_b = Identity::generate();
        let id_expected = Identity::generate();
        let key_a = *id_a.public();

        let responder = tokio::spawn(async move {
            skip_preamble(&mut b).await;
            accept(b, &id_b, |key| (*key == key_a).then(|| hello("b", PROTOCOL_VERSION))).await.map(|_| ())
        });
        // `a` expects the device that owns `id_expected` but reaches `b`.
        let dialled = connect(a, &id_a, id_expected.public(), &hello("a", PROTOCOL_VERSION)).await.map(|_| ());
        assert!(dialled.is_err());
        assert!(responder.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn an_incompatible_version_is_named_in_the_error() {
        let (a, mut b) = tokio::io::duplex(4096);
        let id_a = Identity::generate();
        let id_b = Identity::generate();
        let (key_a, key_b) = (*id_a.public(), *id_b.public());

        let responder = tokio::spawn(async move {
            skip_preamble(&mut b).await;
            accept(b, &id_b, |key| (*key == key_a).then(|| hello("b", PROTOCOL_VERSION))).await.map(|_| ())
        });
        let _ = connect(a, &id_a, &key_b, &hello("a", 99)).await.map(|_| ());
        assert!(matches!(responder.await.unwrap(), Err(NetError::Version(99))));
    }

    #[tokio::test]
    async fn a_replayed_frame_ends_the_session() {
        let (a, mut b) = tokio::io::duplex(4096);
        let id_a = Identity::generate();
        let id_b = Identity::generate();
        let (key_a, key_b) = (*id_a.public(), *id_b.public());
        let responder = tokio::spawn(async move {
            skip_preamble(&mut b).await;
            accept(b, &id_b, |key| (*key == key_a).then(|| hello("b", PROTOCOL_VERSION))).await.unwrap()
        });
        let mut a = connect(a, &id_a, &key_b, &hello("a", PROTOCOL_VERSION)).await.unwrap();
        let mut b = responder.await.unwrap();

        // Send the same ciphertext twice by rewinding the sender's counter.
        a.writer.send(&Message::Ping { id: 1 }).await.unwrap();
        a.writer.nonce = 0;
        a.writer.send(&Message::Ping { id: 1 }).await.unwrap();
        assert_eq!(b.reader.recv().await.unwrap(), Message::Ping { id: 1 });
        assert!(matches!(b.reader.recv().await, Err(NetError::Noise(_))));
    }
}
