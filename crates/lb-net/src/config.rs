//! Per-machine settings, stored as plain text in the settings folder.
//!
//! The format is one `key=value` per line, with a `[peer]` line starting
//! each paired device:
//!
//! ```text
//! port=53641
//! check_updates=false
//!
//! [peer]
//! key=5f0c...
//! name=Studio-Mac
//! os=macos
//! last_addr=192.168.1.42:50911
//! local_controls=false
//! role_counter=3
//! peer_edge=right
//! layout_counter=1
//! linked=true
//! ```
//!
//! A value runs to the end of its line, so it may contain `=` or `#`. Lines
//! and keys this build does not know are ignored.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use lb_proto::Edge;

const FILE: &str = "settings.conf";

/// The settings folder: `%APPDATA%\lanbridge` on Windows,
/// `~/Library/Application Support/lanbridge` on macOS.
///
/// `LANBRIDGE_CONFIG_DIR` overrides it, which lets two instances with
/// separate identities run on one machine for testing.
pub fn default_dir() -> PathBuf {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(dir) = var("LANBRIDGE_CONFIG_DIR") {
        return dir;
    }
    let base = if cfg!(target_os = "windows") {
        var("APPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library").join("Application Support"))
    } else {
        var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|home| home.join(".config")))
    };
    base.unwrap_or_else(|| PathBuf::from(".")).join("lanbridge")
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Config {
    /// TCP port this machine listens on. Chosen at random on first run and
    /// kept, so a manually entered address keeps working. Zero means unset.
    pub port: u16,
    /// Ask GitHub for a newer build each time the app opens. Off unless the
    /// user turns it on: by default the app never contacts the internet.
    pub check_updates: bool,
    pub peers: Vec<PeerConfig>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PeerConfig {
    /// The peer's public key in hex. This is what "paired" means.
    pub public_key: String,
    pub name: String,
    pub os: String,
    /// Where the peer was last reached, tried when discovery finds nothing.
    pub last_addr: Option<String>,
    /// True when this machine holds the keyboard and mouse.
    pub local_controls: bool,
    pub role_counter: u64,
    /// The side of this machine's screen that the peer's screen touches.
    pub peer_edge: Edge,
    pub layout_counter: u64,
    /// False once either user has unpaired. The device is still remembered,
    /// key and all, but nothing connects until a user pairs again.
    pub linked: bool,
}

impl Default for PeerConfig {
    fn default() -> Self {
        PeerConfig {
            public_key: String::new(),
            name: String::new(),
            os: String::new(),
            last_addr: None,
            local_controls: false,
            role_counter: 0,
            peer_edge: Edge::Right,
            layout_counter: 0,
            linked: true,
        }
    }
}

impl Config {
    pub fn load(dir: &Path) -> io::Result<Self> {
        match fs::read_to_string(dir.join(FILE)) {
            Ok(text) => Ok(Config::parse(&text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e),
        }
    }

    /// Writes to a temporary file and renames it over the old one, so a crash
    /// mid-write cannot leave a truncated file.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{FILE}.tmp"));
        fs::write(&tmp, self.render())?;
        fs::rename(&tmp, dir.join(FILE))
    }

    pub fn peer(&self, id: &str) -> Option<&PeerConfig> {
        self.peers.iter().find(|p| p.public_key == id)
    }

    pub fn peer_mut(&mut self, id: &str) -> Option<&mut PeerConfig> {
        self.peers.iter_mut().find(|p| p.public_key == id)
    }

    fn parse(text: &str) -> Config {
        let mut config = Config::default();
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if line.trim() == "[peer]" {
                config.peers.push(PeerConfig::default());
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            match (config.peers.last_mut(), key.trim()) {
                (None, "port") => config.port = value.parse().unwrap_or(0),
                (None, "check_updates") => config.check_updates = value == "true",
                (Some(peer), "key") => peer.public_key = value.into(),
                (Some(peer), "name") => peer.name = value.into(),
                (Some(peer), "os") => peer.os = value.into(),
                (Some(peer), "last_addr") => peer.last_addr = Some(value.into()).filter(|v: &String| !v.is_empty()),
                (Some(peer), "local_controls") => peer.local_controls = value == "true",
                (Some(peer), "role_counter") => peer.role_counter = value.parse().unwrap_or(0),
                (Some(peer), "peer_edge") => peer.peer_edge = Edge::parse(value).unwrap_or(Edge::Right),
                (Some(peer), "layout_counter") => peer.layout_counter = value.parse().unwrap_or(0),
                // Files written before devices could be remembered have no
                // such line: those devices are paired.
                (Some(peer), "linked") => peer.linked = value != "false",
                _ => {}
            }
        }
        // An entry without a usable key is not a pairing.
        config.peers.retain(|p| crate::key_from_hex(&p.public_key).is_some());
        config
    }

    fn render(&self) -> String {
        // Values end at the line break, so that is the one thing they cannot hold.
        let line = |v: &str| v.replace(['\r', '\n'], " ");
        let mut out = String::from("# lanbridge settings for this machine. Edit only while the app is closed.\n");
        out.push_str(&format!("port={}\n", self.port));
        out.push_str(&format!("check_updates={}\n", self.check_updates));
        for peer in &self.peers {
            out.push_str("\n[peer]\n");
            out.push_str(&format!("key={}\n", line(&peer.public_key)));
            out.push_str(&format!("name={}\n", line(&peer.name)));
            out.push_str(&format!("os={}\n", line(&peer.os)));
            out.push_str(&format!("last_addr={}\n", line(peer.last_addr.as_deref().unwrap_or(""))));
            out.push_str(&format!("local_controls={}\n", peer.local_controls));
            out.push_str(&format!("role_counter={}\n", peer.role_counter));
            out.push_str(&format!("peer_edge={}\n", peer.peer_edge.as_str()));
            out.push_str(&format!("layout_counter={}\n", peer.layout_counter));
            out.push_str(&format!("linked={}\n", peer.linked));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Config {
        Config {
            port: 53641,
            check_updates: true,
            peers: vec![
                PeerConfig {
                    public_key: "ab".repeat(32),
                    name: "Studio = Mac # 2 [peer]".into(),
                    os: "macos".into(),
                    last_addr: Some("192.168.1.42:50911".into()),
                    local_controls: true,
                    role_counter: 7,
                    peer_edge: Edge::Top,
                    layout_counter: 4,
                    linked: false,
                },
                PeerConfig { public_key: "cd".repeat(32), name: "Other".into(), os: "windows".into(), ..PeerConfig::default() },
            ],
        }
    }

    #[test]
    fn settings_round_trip_including_awkward_names() {
        let config = sample();
        assert_eq!(Config::parse(&config.render()), config);
    }

    #[test]
    fn a_name_cannot_inject_settings_lines() {
        let mut config = sample();
        config.peers[0].name = "Evil\n[peer]\nkey=".to_string() + &"ee".repeat(32);
        let parsed = Config::parse(&config.render());
        assert_eq!(parsed.peers.len(), 2);
        assert!(parsed.peers.iter().all(|p| p.public_key != "ee".repeat(32)));
    }

    #[test]
    fn unknown_lines_and_windows_line_endings_are_tolerated() {
        let text = "future=1\r\nport=4000\r\n\r\n[peer]\r\nkey=".to_string() + &"ab".repeat(32) + "\r\nname=A\r\nfuture_field=x\r\n";
        let parsed = Config::parse(&text);
        assert_eq!(parsed.port, 4000);
        assert_eq!(parsed.peers.len(), 1);
        assert_eq!(parsed.peers[0].name, "A");
    }

    #[test]
    fn entries_without_a_valid_key_are_dropped() {
        let parsed = Config::parse("port=1\n[peer]\nname=NoKey\n[peer]\nkey=short\n");
        assert!(parsed.peers.is_empty());
    }
}
