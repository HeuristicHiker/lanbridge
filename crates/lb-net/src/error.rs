use std::fmt;
use std::io;

use lb_proto::DecodeError;

/// Errors are written to be shown to the user as they are.
#[derive(Debug)]
pub enum NetError {
    Io(io::Error),
    Noise(snow::Error),
    Decode(DecodeError),
    Protocol(&'static str),
    /// Wrong code, or the other device is not showing one.
    PairingRejected,
    /// The other device hung up on a session: it does not know this one.
    Refused,
    /// The other device speaks this incompatible protocol version.
    Version(u16),
    Timeout,
    /// Something the user typed cannot be used.
    Input(String),
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetError::Io(e) => write!(f, "network error: {e}"),
            NetError::Noise(e) => write!(f, "encryption error: {e}"),
            NetError::Decode(e) => write!(f, "malformed message: {e}"),
            NetError::Protocol(what) => f.write_str(what),
            NetError::PairingRejected => {
                f.write_str("the code did not match, or pairing is not open on the other device")
            }
            NetError::Refused => f.write_str("the other device refused the connection; it may have unpaired this one"),
            NetError::Version(v) => write!(
                f,
                "the other device runs an incompatible version (protocol {v}); update both to the same build"
            ),
            NetError::Timeout => f.write_str("no answer from the other device"),
            NetError::Input(what) => f.write_str(what),
        }
    }
}

impl std::error::Error for NetError {}

impl From<io::Error> for NetError {
    fn from(e: io::Error) -> Self {
        // A socket read that hits its deadline reports one of these two,
        // depending on the OS.
        match e.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => NetError::Timeout,
            _ => NetError::Io(e),
        }
    }
}

impl From<snow::Error> for NetError {
    fn from(e: snow::Error) -> Self {
        NetError::Noise(e)
    }
}

impl From<DecodeError> for NetError {
    fn from(e: DecodeError) -> Self {
        NetError::Decode(e)
    }
}
