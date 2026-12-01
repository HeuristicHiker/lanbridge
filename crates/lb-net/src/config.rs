//! Per-machine settings, stored as JSON in the settings folder.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE: &str = "config.json";

/// The settings folder: `%APPDATA%\lanbridge` on Windows,
/// `~/Library/Application Support/lanbridge` on macOS.
///
/// `LANBRIDGE_CONFIG_DIR` overrides it, which lets two instances with
/// separate identities run on one machine for testing.
pub fn default_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("LANBRIDGE_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("lanbridge")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Config {
    /// TCP port this machine listens on. Chosen at random on first run and
    /// kept, so a manually entered address keeps working. Zero means unset.
    pub port: u16,
    pub peers: Vec<PeerConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PeerConfig {
    /// The peer's public key in hex. This is what "paired" means.
    pub public_key: String,
    pub name: String,
    pub os: String,
    /// Where the peer was last reached, tried when discovery finds nothing.
    #[serde(default)]
    pub last_addr: Option<String>,
    /// True when this machine holds the keyboard and mouse.
    #[serde(default)]
    pub local_controls: bool,
    #[serde(default)]
    pub role_counter: u64,
}

impl Config {
    pub fn load(dir: &Path) -> io::Result<Self> {
        match fs::read(dir.join(FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{FILE}: {e}"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e),
        }
    }

    /// Writes to a temporary file and renames it over the old one, so a crash
    /// mid-write cannot leave a truncated file.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{FILE}.tmp"));
        fs::write(&tmp, serde_json::to_vec_pretty(self).expect("config serialises"))?;
        fs::rename(&tmp, dir.join(FILE))
    }

    pub fn peer(&self, id: &str) -> Option<&PeerConfig> {
        self.peers.iter().find(|p| p.public_key == id)
    }

    pub fn peer_mut(&mut self, id: &str) -> Option<&mut PeerConfig> {
        self.peers.iter_mut().find(|p| p.public_key == id)
    }
}
