//! lanbridge wire format.
//!
//! A connection is a TCP stream that starts with a five byte preamble
//! ([`MAGIC`] followed by a [`ConnKind`]) and then carries length-prefixed
//! frames: a big-endian `u16` length and that many bytes. During a handshake
//! each frame is one handshake message. Afterwards each frame is one Noise
//! transport message whose plaintext is a [`Message`]: a type byte and a
//! payload. All integers are big-endian.
//!
//! Receivers skip message types they do not know and ignore trailing bytes in
//! payloads they do know, so fields and messages can be added without a
//! version bump. [`PROTOCOL_VERSION`] changes only for incompatible changes.

use std::fmt;

/// Bumped only when two builds can no longer talk to each other.
pub const PROTOCOL_VERSION: u16 = 1;

/// First four bytes of every connection.
pub const MAGIC: [u8; 4] = *b"LBR1";

/// UDP port of the LAN discovery beacon. Every device listens here for
/// broadcast announcements; see `lb-net`'s discovery module for the packets.
/// The TCP port sessions use is different on every machine and is carried in
/// the announcement.
pub const DISCOVERY_PORT: u16 = 47600;

/// Largest frame body. Noise transport messages cannot exceed this.
pub const MAX_FRAME: usize = 65535;

/// Largest [`Message`] encoding that fits in one frame after the 16 byte
/// authentication tag.
pub const MAX_PLAINTEXT: usize = MAX_FRAME - 16;

const MAX_NAME: usize = 64;
const MAX_BUILD: usize = 32;

/// The byte after [`MAGIC`]: what the dialling side wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ConnKind {
    /// First contact, authenticated by the pairing code.
    Pair = 1,
    /// A session between two already paired devices.
    Session = 2,
    /// A second launch on the same machine asking the running app to show
    /// its window. Honoured only from the loopback address; nothing follows.
    Activate = 3,
}

impl ConnKind {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::Pair),
            2 => Some(Self::Session),
            3 => Some(Self::Activate),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Other,
    Windows,
    MacOs,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Other
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Os::Windows => "windows",
            Os::MacOs => "macos",
            Os::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "windows" => Os::Windows,
            "macos" => Os::MacOs,
            _ => Os::Other,
        }
    }

    pub fn to_byte(self) -> u8 {
        match self {
            Os::Other => 0,
            Os::Windows => 1,
            Os::MacOs => 2,
        }
    }

    pub fn from_byte(b: u8) -> Self {
        match b {
            1 => Os::Windows,
            2 => Os::MacOs,
            _ => Os::Other,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    BadText,
    TooLong,
    Empty,
    /// Not an error for the connection: the receiver skips the message.
    UnknownType(u8),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Truncated => f.write_str("message is shorter than its fields"),
            DecodeError::BadText => f.write_str("text field is not valid UTF-8"),
            DecodeError::TooLong => f.write_str("field is longer than the protocol allows"),
            DecodeError::Empty => f.write_str("empty message"),
            DecodeError::UnknownType(ty) => write!(f, "unknown message type {ty:#04x}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Which side holds the keyboard and mouse, as last decided by a user.
///
/// `counter` goes up by one each time someone flips the toggle, so the newer
/// decision wins when the two sides disagree after being apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleClaim {
    pub counter: u64,
    /// True when the device sending this claim says it is the controller.
    pub sender_controls: bool,
}

/// Sent by each side inside the handshake, encrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub version: u16,
    pub os: Os,
    /// Device name shown in the other machine's UI.
    pub name: String,
    /// Build identifier (short commit hash), shown so both machines can be
    /// checked to run the same build.
    pub build: String,
    pub role: RoleClaim,
}

impl Hello {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(32 + self.name.len() + self.build.len());
        out.extend_from_slice(&self.version.to_be_bytes());
        out.push(self.os.to_byte());
        put_str(&mut out, truncate(&self.name, MAX_NAME));
        put_str(&mut out, truncate(&self.build, MAX_BUILD));
        out.extend_from_slice(&self.role.counter.to_be_bytes());
        out.push(self.role.sender_controls as u8);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        Ok(Hello {
            version: r.u16()?,
            os: Os::from_byte(r.u8()?),
            name: r.str(MAX_NAME)?,
            build: r.str(MAX_BUILD)?,
            role: RoleClaim {
                counter: r.u64()?,
                sender_controls: r.u8()? != 0,
            },
        })
    }
}

/// One message inside an established session.
///
/// Type bytes `0x10..=0x1f` are reserved for input events and `0x20..=0x2f`
/// for the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Heartbeat. The receiver answers with [`Message::Pong`] carrying the same id.
    Ping { id: u32 },
    Pong { id: u32 },
    /// A user flipped the controller toggle on the sending machine.
    Role(RoleClaim),
    /// The sender is quitting or unpairing; no reconnect attempt is expected.
    Bye,
}

const T_PING: u8 = 0x01;
const T_PONG: u8 = 0x02;
const T_ROLE: u8 = 0x03;
const T_BYE: u8 = 0x04;

impl Message {
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Message::Ping { id } => {
                out.push(T_PING);
                out.extend_from_slice(&id.to_be_bytes());
            }
            Message::Pong { id } => {
                out.push(T_PONG);
                out.extend_from_slice(&id.to_be_bytes());
            }
            Message::Role(claim) => {
                out.push(T_ROLE);
                out.extend_from_slice(&claim.counter.to_be_bytes());
                out.push(claim.sender_controls as u8);
            }
            Message::Bye => out.push(T_BYE),
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let (&ty, body) = bytes.split_first().ok_or(DecodeError::Empty)?;
        let mut r = Reader::new(body);
        match ty {
            T_PING => Ok(Message::Ping { id: r.u32()? }),
            T_PONG => Ok(Message::Pong { id: r.u32()? }),
            T_ROLE => Ok(Message::Role(RoleClaim {
                counter: r.u64()?,
                sender_controls: r.u8()? != 0,
            })),
            T_BYE => Ok(Message::Bye),
            other => Err(DecodeError::UnknownType(other)),
        }
    }
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

/// Cuts `s` to at most `max` bytes without splitting a character.
fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Reader { rest: bytes }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.rest.len() < n {
            return Err(DecodeError::Truncated);
        }
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn str(&mut self, max: usize) -> Result<String, DecodeError> {
        let len = self.u16()? as usize;
        if len > max {
            return Err(DecodeError::TooLong);
        }
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| DecodeError::BadText)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello() -> Hello {
        Hello {
            version: PROTOCOL_VERSION,
            os: Os::MacOs,
            name: "Studio".into(),
            build: "abc1234".into(),
            role: RoleClaim { counter: 7, sender_controls: true },
        }
    }

    #[test]
    fn hello_round_trips() {
        let h = hello();
        assert_eq!(Hello::decode(&h.encode()).unwrap(), h);
    }

    #[test]
    fn hello_ignores_fields_added_later() {
        let mut bytes = hello().encode();
        bytes.extend_from_slice(&[1, 2, 3]);
        assert_eq!(Hello::decode(&bytes).unwrap(), hello());
    }

    #[test]
    fn hello_rejects_truncation_at_every_length() {
        let bytes = hello().encode();
        for len in 0..bytes.len() {
            assert_eq!(Hello::decode(&bytes[..len]), Err(DecodeError::Truncated), "len {len}");
        }
    }

    #[test]
    fn long_names_are_cut_on_a_character_boundary() {
        let mut h = hello();
        h.name = "é".repeat(40); // 80 bytes
        let decoded = Hello::decode(&h.encode()).unwrap();
        assert_eq!(decoded.name, "é".repeat(32));
    }

    #[test]
    fn oversized_text_from_a_peer_is_rejected() {
        let mut bytes = vec![0, 1, 1];
        bytes.extend_from_slice(&500u16.to_be_bytes());
        bytes.extend_from_slice(&[b'a'; 500]);
        assert_eq!(Hello::decode(&bytes), Err(DecodeError::TooLong));
    }

    #[test]
    fn messages_round_trip() {
        let all = [
            Message::Ping { id: 0xdead_beef },
            Message::Pong { id: 1 },
            Message::Role(RoleClaim { counter: u64::MAX, sender_controls: false }),
            Message::Bye,
        ];
        for m in all {
            let mut buf = Vec::new();
            m.encode(&mut buf);
            assert_eq!(Message::decode(&buf).unwrap(), m);
        }
    }

    #[test]
    fn unknown_types_are_reported_so_they_can_be_skipped() {
        assert_eq!(Message::decode(&[0x7f, 1, 2]), Err(DecodeError::UnknownType(0x7f)));
        assert_eq!(Message::decode(&[]), Err(DecodeError::Empty));
    }
}
