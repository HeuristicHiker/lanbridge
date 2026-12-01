//! The device's long-term X25519 key pair.
//!
//! Created on first run and stored in the settings folder. The public half is
//! the device's identity: pairing means each side storing the other's public
//! key, and every later session proves possession of the private half.

use std::fs;
use std::io;
use std::path::Path;

const FILE: &str = "identity.key";

pub struct Identity {
    private: [u8; 32],
    public: [u8; 32],
}

impl Identity {
    pub fn generate() -> Self {
        let params = crate::session::SESSION_PARAMS.parse().expect("valid noise params");
        let pair = snow::Builder::new(params).generate_keypair().expect("system randomness");
        Identity {
            private: pair.private.as_slice().try_into().expect("32 byte private key"),
            public: pair.public.as_slice().try_into().expect("32 byte public key"),
        }
    }

    /// Reads the key from `dir`, creating it on first run.
    pub fn load_or_create(dir: &Path) -> io::Result<Self> {
        let path = dir.join(FILE);
        match fs::read(&path) {
            Ok(bytes) if bytes.len() == 64 => Ok(Identity {
                private: bytes[..32].try_into().unwrap(),
                public: bytes[32..].try_into().unwrap(),
            }),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} is damaged; delete it to create a new device key (paired devices must be paired again)",
                    path.display()
                ),
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let id = Self::generate();
                fs::create_dir_all(dir)?;
                let mut bytes = Vec::with_capacity(64);
                bytes.extend_from_slice(&id.private);
                bytes.extend_from_slice(&id.public);
                write_private(&path, &bytes)?;
                Ok(id)
            }
            Err(e) => Err(e),
        }
    }

    pub fn public(&self) -> &[u8; 32] {
        &self.public
    }

    pub(crate) fn private(&self) -> &[u8; 32] {
        &self.private
    }
}

/// Short form of a public key for people to compare by eye.
pub fn fingerprint(public: &[u8; 32]) -> String {
    let hex = crate::to_hex(&public[..8]).to_uppercase();
    format!("{}-{}-{}-{}", &hex[0..4], &hex[4..8], &hex[8..12], &hex[12..16])
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    f.write_all(bytes)
}

/// On Windows the settings folder is under the user's profile, which already
/// limits access to that user, administrators and the system.
#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::write(path, bytes)
}
