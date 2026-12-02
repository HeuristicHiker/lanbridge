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
    /// A second launch on the same machine asking the running app to quit,
    /// because the user chose to use the new copy instead. Honoured only
    /// from the loopback address; nothing follows.
    Quit = 4,
}

impl ConnKind {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::Pair),
            2 => Some(Self::Session),
            3 => Some(Self::Activate),
            4 => Some(Self::Quit),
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
    /// A field holds a value the protocol does not define.
    BadValue,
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
            DecodeError::BadValue => f.write_str("field holds an undefined value"),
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

/// A side of a screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub fn opposite(self) -> Edge {
        match self {
            Edge::Left => Edge::Right,
            Edge::Right => Edge::Left,
            Edge::Top => Edge::Bottom,
            Edge::Bottom => Edge::Top,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Edge::Left => "left",
            Edge::Right => "right",
            Edge::Top => "top",
            Edge::Bottom => "bottom",
        }
    }

    pub fn parse(s: &str) -> Option<Edge> {
        match s {
            "left" => Some(Edge::Left),
            "right" => Some(Edge::Right),
            "top" => Some(Edge::Top),
            "bottom" => Some(Edge::Bottom),
            _ => None,
        }
    }

    fn to_byte(self) -> u8 {
        match self {
            Edge::Left => 0,
            Edge::Right => 1,
            Edge::Top => 2,
            Edge::Bottom => 3,
        }
    }

    fn from_byte(b: u8) -> Result<Edge, DecodeError> {
        match b {
            0 => Ok(Edge::Left),
            1 => Ok(Edge::Right),
            2 => Ok(Edge::Top),
            3 => Ok(Edge::Bottom),
            _ => Err(DecodeError::BadValue),
        }
    }
}

/// Where the two screens sit relative to each other, as last arranged by a
/// user. Like [`RoleClaim`], the higher counter is the newer decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutClaim {
    pub counter: u64,
    /// The side of the *sender's* screen that the receiver's screen touches.
    pub peer_edge: Edge,
}

/// Mouse buttons, as [`Message::MouseButton`] numbers them.
pub mod button {
    pub const LEFT: u8 = 0;
    pub const RIGHT: u8 = 1;
    pub const MIDDLE: u8 = 2;
    pub const BACK: u8 = 3;
    pub const FORWARD: u8 = 4;
}

/// Largest clipboard text that is sent, in bytes.
pub const MAX_CLIPBOARD: usize = 4 * 1024 * 1024;

/// Largest clipboard image that is sent, in bytes of PNG.
pub const MAX_CLIP_IMAGE: usize = 32 * 1024 * 1024;

/// The eight bytes every PNG file starts with.
pub const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Most clipboard bytes carried by one [`Message::ClipChunk`].
pub const CLIP_CHUNK: usize = 32 * 1024;

/// One message inside an established session.
///
/// Type bytes `0x10..=0x1f` are input and `0x20..=0x2f` the clipboard.
///
/// Input flows one way at a time. The *controller* is the machine whose
/// keyboard and mouse are in use; while its pointer is on the other
/// machine's screen it sends [`Message::MouseMove`], [`Message::MouseButton`],
/// [`Message::Scroll`] and [`Message::Key`], bracketed by [`Message::Enter`]
/// and [`Message::Leave`]. The controlled machine sends [`Message::Return`]
/// when the pointer is pushed back across the shared edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Heartbeat. The receiver answers with [`Message::Pong`] carrying the same id.
    Ping { id: u32 },
    Pong { id: u32 },
    /// A user flipped the controller toggle on the sending machine.
    Role(RoleClaim),
    /// The sender is quitting or unpairing; no reconnect attempt is expected.
    Bye,
    /// A user rearranged the screens on the sending machine.
    Layout(LayoutClaim),
    /// The first message from a device whose user has just asked to pair
    /// again with a device that remembers it. Without it, a device that has
    /// been unpaired does not let a remembered device back in.
    Link,
    /// The sender has unpaired: the receiver unpairs too, and both stop
    /// connecting. Each still remembers the other, so pairing again needs no
    /// code. Also the answer to a connection from a device that was unpaired
    /// while it was away.
    Unlink,

    /// The controller's pointer has crossed onto the receiver's screen.
    /// `pos` is how far along the shared edge it crossed, as a fraction of
    /// 65535. With `centre` set (the switch hotkey) the pointer starts in the
    /// middle of the screen instead.
    Enter { pos: u16, centre: bool },
    /// The controller has taken its input back. The receiver releases every
    /// key and button it was holding down on the controller's behalf.
    Leave,
    /// Sent by the controlled machine: the pointer was pushed back across
    /// the shared edge at `pos`, so the controller should take it back.
    Return { pos: u16 },
    /// Relative pointer motion in points (1/96 inch at 100% scaling), so the
    /// same hand movement covers the same distance on screens of different
    /// density.
    MouseMove { dx: i16, dy: i16 },
    /// `button` is one of the [`button`] constants.
    MouseButton { button: u8, down: bool },
    /// Wheel motion in 1/120ths of a notch; positive `dy` scrolls up,
    /// positive `dx` scrolls right.
    Scroll { dx: i16, dy: i16 },
    /// A physical key, identified by its USB HID usage code (keyboard page),
    /// so the receiving machine's own layout decides what it types. A second
    /// `down` without an `up` is a key repeat.
    Key { usage: u16, down: bool },
    /// Sent by the controlled machine in answer to [`Message::Enter`]: it is
    /// now replaying the controller's input. A controller that does not hear
    /// this promptly takes its keyboard and mouse back, so they are never
    /// left pointing at a machine that is not acting on them. A machine that
    /// cannot replay input answers with [`Message::Return`] instead.
    Entered,

    /// Clipboard text of `len` bytes follows in [`Message::ClipChunk`]s
    /// carrying the same `id`.
    ClipStart { id: u32, len: u32 },
    ClipChunk { id: u32, data: Vec<u8> },
    /// As [`Message::ClipStart`], but what follows is a clipboard image: a
    /// PNG file of `len` bytes.
    ClipImage { id: u32, len: u32 },
}

const T_PING: u8 = 0x01;
const T_PONG: u8 = 0x02;
const T_ROLE: u8 = 0x03;
const T_BYE: u8 = 0x04;
const T_LAYOUT: u8 = 0x05;
const T_LINK: u8 = 0x06;
const T_UNLINK: u8 = 0x07;
const T_ENTER: u8 = 0x10;
const T_LEAVE: u8 = 0x11;
const T_RETURN: u8 = 0x12;
const T_MOUSE_MOVE: u8 = 0x13;
const T_MOUSE_BUTTON: u8 = 0x14;
const T_SCROLL: u8 = 0x15;
const T_KEY: u8 = 0x16;
const T_ENTERED: u8 = 0x17;
const T_CLIP_START: u8 = 0x20;
const T_CLIP_CHUNK: u8 = 0x21;
const T_CLIP_IMAGE: u8 = 0x22;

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
            Message::Layout(claim) => {
                out.push(T_LAYOUT);
                out.extend_from_slice(&claim.counter.to_be_bytes());
                out.push(claim.peer_edge.to_byte());
            }
            Message::Link => out.push(T_LINK),
            Message::Unlink => out.push(T_UNLINK),
            Message::Enter { pos, centre } => {
                out.push(T_ENTER);
                out.extend_from_slice(&pos.to_be_bytes());
                out.push(*centre as u8);
            }
            Message::Leave => out.push(T_LEAVE),
            Message::Return { pos } => {
                out.push(T_RETURN);
                out.extend_from_slice(&pos.to_be_bytes());
            }
            Message::MouseMove { dx, dy } => {
                out.push(T_MOUSE_MOVE);
                out.extend_from_slice(&dx.to_be_bytes());
                out.extend_from_slice(&dy.to_be_bytes());
            }
            Message::MouseButton { button, down } => {
                out.push(T_MOUSE_BUTTON);
                out.push(*button);
                out.push(*down as u8);
            }
            Message::Scroll { dx, dy } => {
                out.push(T_SCROLL);
                out.extend_from_slice(&dx.to_be_bytes());
                out.extend_from_slice(&dy.to_be_bytes());
            }
            Message::Key { usage, down } => {
                out.push(T_KEY);
                out.extend_from_slice(&usage.to_be_bytes());
                out.push(*down as u8);
            }
            Message::Entered => out.push(T_ENTERED),
            Message::ClipStart { id, len } => {
                out.push(T_CLIP_START);
                out.extend_from_slice(&id.to_be_bytes());
                out.extend_from_slice(&len.to_be_bytes());
            }
            Message::ClipChunk { id, data } => {
                out.push(T_CLIP_CHUNK);
                out.extend_from_slice(&id.to_be_bytes());
                out.extend_from_slice(data);
            }
            Message::ClipImage { id, len } => {
                out.push(T_CLIP_IMAGE);
                out.extend_from_slice(&id.to_be_bytes());
                out.extend_from_slice(&len.to_be_bytes());
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let (&ty, body) = bytes.split_first().ok_or(DecodeError::Empty)?;
        let mut r = Reader::new(body);
        match ty {
            T_PING => Ok(Message::Ping { id: r.u32()? }),
            T_PONG => Ok(Message::Pong { id: r.u32()? }),
            T_ROLE => Ok(Message::Role(RoleClaim { counter: r.u64()?, sender_controls: r.u8()? != 0 })),
            T_BYE => Ok(Message::Bye),
            T_LAYOUT => Ok(Message::Layout(LayoutClaim { counter: r.u64()?, peer_edge: Edge::from_byte(r.u8()?)? })),
            T_LINK => Ok(Message::Link),
            T_UNLINK => Ok(Message::Unlink),
            T_ENTER => Ok(Message::Enter { pos: r.u16()?, centre: r.u8()? != 0 }),
            T_LEAVE => Ok(Message::Leave),
            T_RETURN => Ok(Message::Return { pos: r.u16()? }),
            T_MOUSE_MOVE => Ok(Message::MouseMove { dx: r.u16()? as i16, dy: r.u16()? as i16 }),
            T_MOUSE_BUTTON => Ok(Message::MouseButton { button: r.u8()?, down: r.u8()? != 0 }),
            T_SCROLL => Ok(Message::Scroll { dx: r.u16()? as i16, dy: r.u16()? as i16 }),
            T_KEY => Ok(Message::Key { usage: r.u16()?, down: r.u8()? != 0 }),
            T_ENTERED => Ok(Message::Entered),
            T_CLIP_START => Ok(Message::ClipStart { id: r.u32()?, len: r.u32()? }),
            T_CLIP_CHUNK => Ok(Message::ClipChunk { id: r.u32()?, data: r.rest.to_vec() }),
            T_CLIP_IMAGE => Ok(Message::ClipImage { id: r.u32()?, len: r.u32()? }),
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
            Message::Layout(LayoutClaim { counter: 9, peer_edge: Edge::Bottom }),
            Message::Enter { pos: 40000, centre: false },
            Message::Enter { pos: 0, centre: true },
            Message::Leave,
            Message::Return { pos: 65535 },
            Message::MouseMove { dx: -300, dy: 12 },
            Message::MouseMove { dx: i16::MAX, dy: i16::MIN },
            Message::MouseButton { button: button::FORWARD, down: true },
            Message::Scroll { dx: -120, dy: 240 },
            Message::Key { usage: 0xE3, down: false },
            Message::Entered,
            Message::Link,
            Message::Unlink,
            Message::ClipStart { id: 7, len: 70000 },
            Message::ClipChunk { id: 7, data: "h\u{e9}llo".as_bytes().to_vec() },
            Message::ClipChunk { id: 8, data: Vec::new() },
            Message::ClipImage { id: 9, len: 33_000_000 },
        ];
        for m in all {
            let mut buf = Vec::new();
            m.encode(&mut buf);
            assert_eq!(Message::decode(&buf).unwrap(), m);
        }
    }

    #[test]
    fn an_undefined_edge_is_rejected() {
        let mut buf = Vec::new();
        Message::Layout(LayoutClaim { counter: 1, peer_edge: Edge::Left }).encode(&mut buf);
        *buf.last_mut().unwrap() = 9;
        assert_eq!(Message::decode(&buf), Err(DecodeError::BadValue));
    }

    #[test]
    fn edges_have_opposites_and_names() {
        for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
            assert_eq!(edge.opposite().opposite(), edge);
            assert_ne!(edge.opposite(), edge);
            assert_eq!(Edge::parse(edge.as_str()), Some(edge));
        }
        assert_eq!(Edge::parse("sideways"), None);
    }

    #[test]
    fn a_full_clipboard_chunk_fits_in_one_frame() {
        let mut buf = Vec::new();
        Message::ClipChunk { id: 1, data: vec![0; CLIP_CHUNK] }.encode(&mut buf);
        assert!(buf.len() <= MAX_PLAINTEXT);
    }

    #[test]
    fn unknown_types_are_reported_so_they_can_be_skipped() {
        assert_eq!(Message::decode(&[0x7f, 1, 2]), Err(DecodeError::UnknownType(0x7f)));
        assert_eq!(Message::decode(&[]), Err(DecodeError::Empty));
    }
}
