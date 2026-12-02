//! One running copy per settings folder.
//!
//! The first launch takes an exclusive lock on a file in the settings folder
//! and holds it for as long as it runs. The operating system releases the
//! lock when the process ends, however it ends, so nothing is ever left
//! behind to clean up. A second launch that finds the lock taken can ask the
//! first to show its window, or to quit so that the second can take over.

use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use lb_proto::{ConnKind, MAGIC};

use crate::config::Config;

const FILE: &str = "lanbridge.lock";

/// Held by the running app. Dropping it (or exiting) releases the lock.
pub struct InstanceLock(#[allow(dead_code)] File);

impl InstanceLock {
    /// `Ok(None)` means another copy is already running from this folder.
    pub fn acquire(dir: &Path) -> io::Result<Option<InstanceLock>> {
        fs::create_dir_all(dir)?;
        let file = File::options().create(true).truncate(false).write(true).open(dir.join(FILE))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(InstanceLock(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }
}

/// Asks the copy already running from `dir` to bring its window forward.
/// Returns whether the request was delivered.
pub fn activate_running(dir: &Path) -> bool {
    ask_running(dir, ConnKind::Activate)
}

/// Asks the copy already running from `dir` to quit, as if its window had
/// been closed. Returns whether the request was delivered; the caller finds
/// out that it worked by the lock coming free.
pub fn quit_running(dir: &Path) -> bool {
    ask_running(dir, ConnKind::Quit)
}

/// The running copy listens on the port in its settings file. These
/// requests are five bytes over the loopback address, which is the only
/// place it accepts them from.
fn ask_running(dir: &Path, what: ConnKind) -> bool {
    let Ok(config) = Config::load(dir) else { return false };
    if config.port == 0 {
        return false;
    }
    let addr = SocketAddr::from(([127, 0, 0, 1], config.port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) else { return false };
    let mut request = MAGIC.to_vec();
    request.push(what as u8);
    stream.write_all(&request).is_ok()
}
