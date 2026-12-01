//! First contact between two devices, authenticated by the pairing code.
//!
//! The code is six digits, far too short to use as a key directly: anyone who
//! recorded the exchange could try all million codes offline. So the code
//! first drives SPAKE2, a password-authenticated key exchange that gives an
//! attacker exactly one guess per attempt and nothing to test offline. Both
//! sides then use the SPAKE2 output as the pre-shared key of a
//! `Noise_XXpsk0` handshake, which carries each side's long-term public key
//! and [`Hello`] encrypted.
//!
//! ```text
//! initiator (types the code)            responder (shows the code)
//!   MAGIC, ConnKind::Pair          ->
//!   SPAKE2 message A               ->
//!                                  <-   SPAKE2 message B
//!   Noise 1: psk, e                ->   wrong code fails here; the responder
//!                                       hangs up having revealed nothing
//!                                  <-   Noise 2: e, ee, s, es + Hello
//!   Noise 3: s, se + Hello         ->
//!                                  <-   "paired", once the responder has
//!                                       stored the initiator's key
//! ```

use lb_proto::{ConnKind, Hello, MAGIC, PROTOCOL_VERSION};
use spake2::{Ed25519Group, Identity as SpakeId, Password, Spake2};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use crate::identity::Identity;
use crate::wire::{closed_by_peer, read_frame, write_frame};
use crate::{NetError, PROLOGUE};

const PAIR_PARAMS: &str = "Noise_XXpsk0_25519_ChaChaPoly_BLAKE2s";
const SPAKE_INITIATOR: &[u8] = b"lanbridge/pair/initiator";
const SPAKE_RESPONDER: &[u8] = b"lanbridge/pair/responder";
const ACK: &[u8] = b"paired";

/// What each side learns about the other from a successful pairing.
#[derive(Debug)]
pub struct Paired {
    pub peer_key: [u8; 32],
    pub hello: Hello,
}

/// A fresh six digit code from the system's random source.
pub fn new_code() -> String {
    loop {
        let mut bytes = [0u8; 4];
        getrandom::fill(&mut bytes).expect("system randomness");
        let n = u32::from_le_bytes(bytes);
        // Reject the top sliver of the range so every code is equally likely.
        if n < 4_294_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

/// Runs the pairing exchange as the side that typed the code. Sends the
/// connection preamble itself.
pub async fn initiate<S>(stream: &mut S, code: &str, id: &Identity, hello: &Hello) -> Result<Paired, NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    // The responder never explains a refusal: with pairing closed or a wrong
    // code it just hangs up, so that is what a dropped connection means here.
    initiate_inner(stream, code, id, hello).await.map_err(|e| match e {
        NetError::Io(io) if closed_by_peer(&io) => NetError::PairingRejected,
        other => other,
    })
}

async fn initiate_inner<S>(stream: &mut S, code: &str, id: &Identity, hello: &Hello) -> Result<Paired, NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut preamble = MAGIC.to_vec();
    preamble.push(ConnKind::Pair as u8);
    stream.write_all(&preamble).await?;

    let (spake, msg_a) = Spake2::<Ed25519Group>::start_a(
        &Password::new(code.as_bytes()),
        &SpakeId::new(SPAKE_INITIATOR),
        &SpakeId::new(SPAKE_RESPONDER),
    );
    write_frame(stream, &msg_a).await?;

    let mut frame = Vec::new();
    read_frame(stream, &mut frame).await?;
    let psk = psk_from(spake.finish(&frame))?;

    let mut noise = snow::Builder::new(PAIR_PARAMS.parse()?)
        .prologue(PROLOGUE)?
        .local_private_key(id.private())?
        .psk(0, &psk)?
        .build_initiator()?;
    let mut out = [0u8; 1024];
    let mut payload = [0u8; 1024];

    let n = noise.write_message(&[], &mut out)?;
    write_frame(stream, &out[..n]).await?;

    read_frame(stream, &mut frame).await?;
    let n = noise.read_message(&frame, &mut payload).map_err(|_| NetError::PairingRejected)?;
    let peer_hello = checked_hello(&payload[..n])?;

    let n = noise.write_message(&hello.encode(), &mut out)?;
    write_frame(stream, &out[..n]).await?;

    let peer_key = remote_static(&noise)?;
    let transport = noise.into_stateless_transport_mode()?;
    read_frame(stream, &mut frame).await?;
    let n = transport.read_message(0, &frame, &mut payload)?;
    if &payload[..n] != ACK {
        return Err(NetError::Protocol("unexpected pairing confirmation"));
    }

    Ok(Paired { peer_key, hello: peer_hello })
}

/// Runs the pairing exchange as the side showing the code. The caller has
/// already read the preamble.
///
/// `store` runs once the initiator is authenticated and must persist its key;
/// only then is the confirmation sent, so the initiator never believes in a
/// pairing this side failed to save.
pub async fn respond<S, F>(stream: &mut S, code: &str, id: &Identity, hello: &Hello, store: F) -> Result<Paired, NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnOnce(&Paired) -> Result<(), NetError>,
{
    let mut frame = Vec::new();
    read_frame(stream, &mut frame).await?;
    let (spake, msg_b) = Spake2::<Ed25519Group>::start_b(
        &Password::new(code.as_bytes()),
        &SpakeId::new(SPAKE_INITIATOR),
        &SpakeId::new(SPAKE_RESPONDER),
    );
    let psk = psk_from(spake.finish(&frame))?;
    write_frame(stream, &msg_b).await?;

    let mut noise = snow::Builder::new(PAIR_PARAMS.parse()?)
        .prologue(PROLOGUE)?
        .local_private_key(id.private())?
        .psk(0, &psk)?
        .build_responder()?;
    let mut out = [0u8; 1024];
    let mut payload = [0u8; 1024];

    read_frame(stream, &mut frame).await?;
    // The first Noise message is already keyed by the code: a wrong guess
    // fails authentication here, before this side has sent anything secret.
    noise.read_message(&frame, &mut payload).map_err(|_| NetError::PairingRejected)?;

    let n = noise.write_message(&hello.encode(), &mut out)?;
    write_frame(stream, &out[..n]).await?;

    read_frame(stream, &mut frame).await?;
    let n = noise.read_message(&frame, &mut payload)?;
    let paired = Paired { peer_key: remote_static(&noise)?, hello: checked_hello(&payload[..n])? };

    store(&paired)?;

    let transport = noise.into_stateless_transport_mode()?;
    let n = transport.write_message(0, ACK, &mut out)?;
    write_frame(stream, &out[..n]).await?;
    Ok(paired)
}

fn psk_from(spake_output: Result<Vec<u8>, spake2::Error>) -> Result<[u8; 32], NetError> {
    spake_output
        .ok()
        .and_then(|k| <[u8; 32]>::try_from(k.as_slice()).ok())
        .ok_or(NetError::Protocol("malformed pairing message"))
}

fn remote_static(noise: &snow::HandshakeState) -> Result<[u8; 32], NetError> {
    noise
        .get_remote_static()
        .and_then(|k| <[u8; 32]>::try_from(k).ok())
        .ok_or(NetError::Protocol("peer sent no device key"))
}

pub(crate) fn checked_hello(bytes: &[u8]) -> Result<Hello, NetError> {
    let hello = Hello::decode(bytes)?;
    if hello.version != PROTOCOL_VERSION {
        return Err(NetError::Version(hello.version));
    }
    Ok(hello)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lb_proto::{Os, RoleClaim};

    fn hello(name: &str) -> Hello {
        Hello {
            version: PROTOCOL_VERSION,
            os: Os::Windows,
            name: name.into(),
            build: "test".into(),
            role: RoleClaim { counter: 0, sender_controls: false },
        }
    }

    async fn run(code_typed: &'static str, code_shown: &'static str) -> (Result<Paired, NetError>, Result<Paired, NetError>, [u8; 32], [u8; 32]) {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let id_a = Identity::generate();
        let id_b = Identity::generate();
        let (key_a, key_b) = (*id_a.public(), *id_b.public());
        let responder = tokio::spawn(async move {
            // The accept loop normally consumes the preamble.
            let mut preamble = [0u8; 5];
            tokio::io::AsyncReadExt::read_exact(&mut b, &mut preamble).await.unwrap();
            respond(&mut b, code_shown, &id_b, &hello("shows"), |_| Ok(())).await
        });
        let initiated = initiate(&mut a, code_typed, &id_a, &hello("types")).await;
        drop(a);
        (initiated, responder.await.unwrap(), key_a, key_b)
    }

    #[tokio::test]
    async fn matching_code_exchanges_device_keys() {
        let (initiated, responded, key_a, key_b) = run("123456", "123456").await;
        let (initiated, responded) = (initiated.unwrap(), responded.unwrap());
        assert_eq!(initiated.peer_key, key_b);
        assert_eq!(responded.peer_key, key_a);
        assert_eq!(initiated.hello.name, "shows");
        assert_eq!(responded.hello.name, "types");
    }

    #[tokio::test]
    async fn wrong_code_is_rejected_on_both_sides() {
        let (initiated, responded, _, _) = run("123456", "654321").await;
        assert!(matches!(initiated, Err(NetError::PairingRejected)), "{initiated:?}");
        assert!(matches!(responded, Err(NetError::PairingRejected)), "{responded:?}");
    }

    #[tokio::test]
    async fn a_failed_store_leaves_the_initiator_unpaired() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let id_a = Identity::generate();
        let id_b = Identity::generate();
        let responder = tokio::spawn(async move {
            let mut preamble = [0u8; 5];
            tokio::io::AsyncReadExt::read_exact(&mut b, &mut preamble).await.unwrap();
            respond(&mut b, "111111", &id_b, &hello("shows"), |_| Err(NetError::Protocol("disk full"))).await
        });
        let initiated = initiate(&mut a, "111111", &id_a, &hello("types")).await;
        assert!(initiated.is_err());
        assert!(responder.await.unwrap().is_err());
    }

    #[test]
    fn codes_are_six_digits() {
        for _ in 0..200 {
            let code = new_code();
            assert_eq!(code.len(), 6);
            assert!(code.bytes().all(|b| b.is_ascii_digit()));
        }
    }
}
