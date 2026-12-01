use thiserror::Error;

/// Errors are written to be shown to the user as they are.
#[derive(Debug, Error)]
pub enum NetError {
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    #[error("encryption error: {0}")]
    Noise(#[from] snow::Error),
    #[error("malformed message: {0}")]
    Decode(#[from] lb_proto::DecodeError),
    #[error("{0}")]
    Protocol(&'static str),
    #[error("the code did not match, or pairing is not open on the other device")]
    PairingRejected,
    #[error("the other device refused the connection; it may have unpaired this one")]
    Refused,
    #[error("the other device runs an incompatible version (protocol {0}); update both to the same build")]
    Version(u16),
    #[error("no answer from the other device")]
    Timeout,
    #[error("{0}")]
    Input(String),
}
