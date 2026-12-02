//! The running network service: listens, discovers, pairs and keeps paired
//! devices connected.
//!
//! Plain threads and blocking sockets: one thread accepts connections, one
//! runs the periodic work, and each connection gets a pair (one reading, one
//! driving the session). All state sits behind one mutex that is never held
//! while a socket is used. Every change ends with [`Inner::publish`], which
//! pushes a fresh [`Snapshot`] to the UI if anything visible changed.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lb_proto::{ConnKind, Edge, Hello, LayoutClaim, Message, Os, RoleClaim, MAGIC, PROTOCOL_VERSION};

use crate::config::{Config, PeerConfig};
use crate::discovery::{self, Discovery};
use crate::identity::{fingerprint, Identity};
use crate::pairing::{self, Paired};
use crate::session::{self, Handshake};
use crate::{clean_name, key_from_hex, to_hex, NetError};

/// How long a pairing code stays valid.
const PAIRING_WINDOW: Duration = Duration::from_secs(120);
/// Wrong codes tolerated before pairing closes. Each wrong code also replaces
/// the code, so every guess is against a fresh one-in-a-million target.
const PAIRING_ATTEMPTS: u32 = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a session that has said goodbye waits for the peer to hang up.
const GOODBYE_WAIT: Duration = Duration::from_millis(500);
const PING_EVERY: Duration = Duration::from_millis(500);
/// Silence after which a peer is treated as gone.
const PEER_TIMEOUT: Duration = Duration::from_millis(1500);
/// The periodic thread wakes this often.
const TICK: Duration = Duration::from_secs(1);
/// Unconnected paired peers are retried every this many ticks.
const DIAL_EVERY: u64 = 2;
/// The discovery announcement goes out every this many ticks, after a few
/// quick ones at startup.
const ANNOUNCE_EVERY: u64 = 5;
/// A discovered device not heard from for this long is dropped from the list.
const FOUND_EXPIRES: Duration = Duration::from_secs(16);

pub struct Options {
    /// Settings folder; see [`crate::default_dir`].
    pub dir: PathBuf,
    /// Build identifier shown in both UIs.
    pub build: String,
    /// Announce this device and listen for others. Tests turn this off.
    pub discovery: bool,
    /// Called when a second launch on this machine asks the running app to
    /// come to the front.
    pub on_activate: Option<Box<dyn Fn() + Send + Sync>>,
    /// Called with the peer's id for every input and clipboard message a
    /// connected peer sends. Runs on that connection's thread, so it must
    /// hand the message on rather than do slow work.
    pub on_message: Option<Box<dyn Fn(&str, Message) + Send + Sync>>,
}

/// Everything the UI shows, republished whenever any of it changes.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub device_name: String,
    /// This device's key fingerprint, for comparing by eye.
    pub fingerprint: String,
    pub os: String,
    pub build: String,
    pub port: u16,
    /// This machine's LAN address, for manual entry on the other one.
    pub address: Option<String>,
    /// Set when this device cannot hear discovery broadcasts.
    pub discovery_error: Option<String>,
    /// Set when keyboard and mouse sharing cannot work on this machine, with
    /// the reason.
    pub input_error: Option<String>,
    /// Whether the user has asked for an update check each time the app opens.
    pub check_updates: bool,
    pub pairing: Option<PairingView>,
    /// Something the user should know about the last pairing attempt.
    pub pairing_notice: Option<String>,
    pub peers: Vec<PeerView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PairingView {
    pub code: String,
    /// Unix time in milliseconds.
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeerView {
    /// The peer's public key in hex.
    pub id: String,
    pub fingerprint: String,
    pub name: String,
    pub os: String,
    /// True if this device's key is on file: it has been paired with a code
    /// at some point and not forgotten since.
    pub paired: bool,
    /// True if it is paired now. False for a device that is only
    /// remembered, after either user unpaired.
    pub linked: bool,
    /// `connected`, `connecting` or `searching` for a device that is paired
    /// now; otherwise `available` if it can be seen on the network, or `away`.
    pub status: &'static str,
    pub address: Option<String>,
    pub latency_ms: Option<u32>,
    /// True when this machine holds the keyboard and mouse.
    pub local_controls: bool,
    /// The side of this machine's screen that the peer's screen touches.
    pub peer_edge: &'static str,
    /// `idle`, `controlling` (this machine's input is going to the peer) or
    /// `controlled` (the peer's input is arriving here).
    pub activity: &'static str,
    /// Why the last connection attempt was turned down, when it was not just
    /// the peer being unreachable.
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct Net {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    identity: Identity,
    my_id: String,
    name: String,
    build: String,
    port: u16,
    on_activate: Option<Box<dyn Fn() + Send + Sync>>,
    on_message: Option<Box<dyn Fn(&str, Message) + Send + Sync>>,
    /// Called when a second launch on this machine asks this copy to quit.
    on_quit: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    state: Mutex<State>,
    published: Mutex<Published>,
    discovery: Mutex<Option<Discovery>>,
    next_conn: AtomicU64,
    /// Dropping the sender stops the periodic thread.
    stop_tick: Mutex<Option<mpsc::Sender<()>>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

/// Lock order: `published` before `state`, never the reverse.
struct Published {
    last: Snapshot,
    subscribers: Vec<mpsc::Sender<Snapshot>>,
}

#[derive(Default)]
struct State {
    config: Config,
    pairing: Option<PairingWindow>,
    pairing_notice: Option<String>,
    found: HashMap<String, Found>,
    conns: HashMap<String, Conn>,
    dialing: HashSet<String>,
    /// Remembered devices the user has just asked to pair with again. The
    /// next connection to each opens with [`Message::Link`].
    linking: HashSet<String>,
    errors: HashMap<String, String>,
    address: Option<String>,
    discovery_error: Option<String>,
    input_error: Option<String>,
    activity: HashMap<String, &'static str>,
    /// Set once shutdown starts, so nothing new connects while quitting.
    closing: bool,
}

struct PairingWindow {
    code: String,
    expires: Instant,
    expires_at_ms: u64,
    failures: u32,
}

struct Found {
    name: String,
    os: Os,
    addr: SocketAddr,
    last_seen: Instant,
}

struct Conn {
    conn_id: u64,
    tx: mpsc::Sender<SessionEvent>,
    /// Messages that wait for everything in `tx` to go first. See
    /// [`Net::send_bulk`].
    bulk: Arc<Mutex<VecDeque<Message>>>,
    we_initiated: bool,
    addr: SocketAddr,
    latency_ms: Option<u32>,
}

/// What a session's thread waits on.
enum SessionEvent {
    Send(Message),
    Received(Result<Message, NetError>),
    /// Something was added to the connection's bulk queue.
    BulkWaiting,
    /// This connection was replaced by another to the same peer.
    Close,
}

impl Net {
    /// Loads (or creates) this device's identity and settings, then starts
    /// listening and discovering.
    pub fn start(opts: Options) -> Result<Net, NetError> {
        let identity = Identity::load_or_create(&opts.dir)?;
        let mut config = Config::load(&opts.dir)?;

        // Reuse the saved port so manually entered addresses keep working.
        // On first run, or if something else has taken it, let the OS pick.
        let listener = match config.port {
            0 => None,
            port => TcpListener::bind(("0.0.0.0", port)).ok(),
        };
        let listener = match listener {
            Some(l) => l,
            None => TcpListener::bind(("0.0.0.0", 0))?,
        };
        let port = listener.local_addr()?.port();
        if config.port != port {
            config.port = port;
            config.save(&opts.dir)?;
        }

        let my_id = to_hex(identity.public());
        let name = device_name();
        let first = Snapshot {
            device_name: name.clone(),
            fingerprint: fingerprint(identity.public()),
            os: Os::current().as_str().into(),
            build: opts.build.clone(),
            port,
            address: None,
            discovery_error: None,
            input_error: None,
            check_updates: config.check_updates,
            pairing: None,
            pairing_notice: None,
            peers: Vec::new(),
        };
        let (stop_tick, tick_stopped) = mpsc::channel();
        let inner = Arc::new(Inner {
            dir: opts.dir,
            identity,
            my_id,
            name,
            build: opts.build,
            port,
            on_activate: opts.on_activate,
            on_message: opts.on_message,
            on_quit: Mutex::new(None),
            state: Mutex::new(State { config, address: local_address(), ..State::default() }),
            published: Mutex::new(Published { last: first, subscribers: Vec::new() }),
            discovery: Mutex::new(None),
            next_conn: AtomicU64::new(1),
            stop_tick: Mutex::new(Some(stop_tick)),
            threads: Mutex::new(Vec::new()),
        });

        if opts.discovery {
            let weak = Arc::downgrade(&inner);
            let (discovery, problem) = Discovery::start(*inner.identity.public(), &inner.name, port, move |event| {
                if let Some(inner) = weak.upgrade() {
                    inner.on_discovery(event);
                }
            });
            if let Some(e) = problem {
                inner.lock().discovery_error = Some(format!(
                    "This device cannot hear other devices announce themselves ({}). They can still find it.",
                    if e.kind() == std::io::ErrorKind::AddrInUse {
                        format!("another program is using UDP port {}", lb_proto::DISCOVERY_PORT)
                    } else {
                        e.to_string()
                    }
                ));
            }
            *inner.discovery.lock().unwrap() = Some(discovery);
        }

        let accept = spawn("lanbridge-accept", {
            let inner = inner.clone();
            move || inner.accept_loop(listener)
        });
        let tick = spawn("lanbridge-tick", {
            let inner = inner.clone();
            move || {
                let mut count = 0u64;
                inner.tick(count);
                while let Err(RecvTimeoutError::Timeout) = tick_stopped.recv_timeout(TICK) {
                    count += 1;
                    inner.tick(count);
                }
            }
        });
        inner.threads.lock().unwrap().extend([accept, tick]);
        inner.publish();
        Ok(Net { inner })
    }

    /// The current state.
    pub fn snapshot(&self) -> Snapshot {
        self.inner.published.lock().unwrap().last.clone()
    }

    /// A channel that receives every new state from now on.
    pub fn subscribe(&self) -> mpsc::Receiver<Snapshot> {
        let (tx, rx) = mpsc::channel();
        self.inner.published.lock().unwrap().subscribers.push(tx);
        rx
    }

    /// Opens pairing and shows a fresh code. Until it is cancelled, used or
    /// expires, a device that knows the code can pair with this one.
    pub fn start_pairing(&self) {
        {
            let mut st = self.inner.lock();
            st.pairing = Some(PairingWindow::new(0));
            st.pairing_notice = None;
        }
        self.inner.publish();
    }

    pub fn cancel_pairing(&self) {
        {
            let mut st = self.inner.lock();
            st.pairing = None;
            st.pairing_notice = None;
        }
        self.inner.publish();
    }

    /// Pairs with the device showing `code`. `target` is either the id of a
    /// discovered device or an `address:port`. Blocks until done.
    pub fn pair_with(&self, target: &str, code: &str) -> Result<(), NetError> {
        let code: String = code.chars().filter(char::is_ascii_digit).collect();
        if code.len() != 6 {
            return Err(NetError::Input("The code is six digits.".into()));
        }
        let inner = &self.inner;
        let hello = inner.hello(RoleClaim { counter: 0, sender_controls: false });
        let mut last = NetError::Timeout;
        for addr in inner.resolve(target)? {
            let mut stream = match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
                Ok(stream) => stream,
                Err(e) => {
                    last = e.into();
                    continue;
                }
            };
            prepare(&stream, HANDSHAKE_TIMEOUT);
            // Having reached the device, its answer is final: trying another
            // address with the same code would only burn a second attempt.
            let paired = pairing::initiate(&mut stream, &code, &inner.identity, &hello)?;
            inner.store_peer(&paired, Some(addr))?;
            inner.publish();
            let (inner, id) = (inner.clone(), to_hex(&paired.peer_key));
            spawn("lanbridge-dial", move || inner.dial(id));
            return Ok(());
        }
        Err(last)
    }

    /// Unpairs a device, at once and on both machines. The connection is
    /// dropped and neither side tries to reconnect. Both still remember each
    /// other, so [`Net::pair_again`] needs no code. If the other device is
    /// not connected now, it finds out the next time it tries.
    pub fn unpair(&self, id: &str) {
        {
            let mut st = self.inner.lock();
            let Some(peer) = st.config.peer_mut(id) else { return };
            peer.linked = false;
            st.linking.remove(id);
            st.errors.remove(id);
            if let Some(conn) = st.conns.remove(id) {
                let _ = conn.tx.send(SessionEvent::Send(Message::Unlink));
            }
            self.inner.save(&st);
        }
        self.inner.publish();
    }

    /// Sets what happens when a second launch on this machine asks this
    /// copy to quit so that it can take over. Without one the request is
    /// ignored. Only requests from this machine itself are passed on.
    pub fn on_quit_request(&self, quit: Box<dyn Fn() + Send + Sync>) {
        *self.inner.on_quit.lock().unwrap() = Some(quit);
    }

    /// Unpairs every paired device, as [`Net::unpair`] does for one, and
    /// waits a moment for the connected ones to have been told. For when
    /// this copy of the app is about to be replaced: the new copy then
    /// starts with nothing connected, and the user pairs again by hand.
    /// Returns how many devices were unpaired.
    pub fn unpair_all(&self) -> usize {
        let (ids, connected): (Vec<String>, bool) = {
            let st = self.inner.lock();
            let ids: Vec<String> = st.config.peers.iter().filter(|p| p.linked).map(|p| p.public_key.clone()).collect();
            let connected = ids.iter().any(|id| st.conns.contains_key(id));
            (ids, connected)
        };
        for id in &ids {
            self.unpair(id);
        }
        if connected {
            // Each session says so to its peer and then waits this long
            // for the peer to hang up. The caller is about to quit, which
            // would otherwise cut that short.
            thread::sleep(GOODBYE_WAIT + Duration::from_millis(100));
        }
        ids.len()
    }

    /// Pairs again with a remembered device, without a code: its key is
    /// still on file from the first pairing. Returns false if the device is
    /// not remembered.
    pub fn pair_again(&self, id: &str) -> bool {
        {
            let mut st = self.inner.lock();
            let Some(peer) = st.config.peer_mut(id) else { return false };
            peer.linked = true;
            st.linking.insert(id.to_string());
            st.errors.remove(id);
            self.inner.save(&st);
        }
        self.inner.publish();
        let (inner, id) = (self.inner.clone(), id.to_string());
        spawn("lanbridge-dial", move || inner.dial(id));
        true
    }

    /// Forgets a device altogether: its key is deleted, and it cannot
    /// connect until it is paired again with a code. If it is connected it
    /// is told to unpair, so it stops trying.
    pub fn forget(&self, id: &str) {
        {
            let mut st = self.inner.lock();
            if let Some(conn) = st.conns.remove(id) {
                let _ = conn.tx.send(SessionEvent::Send(Message::Unlink));
            }
            st.config.peers.retain(|p| p.public_key != id);
            st.linking.remove(id);
            st.errors.remove(id);
            self.inner.save(&st);
        }
        self.inner.publish();
    }

    /// Connects to an already paired device at an address the user typed,
    /// for when discovery does not find it. Blocks until done.
    pub fn connect_to(&self, target: &str) -> Result<(), NetError> {
        let inner = &self.inner;
        let addrs = inner.resolve(target)?;
        let waiting: Vec<(String, Hello)> = {
            let st = inner.lock();
            st.config
                .peers
                .iter()
                .filter(|p| p.linked && !st.conns.contains_key(&p.public_key))
                .map(|p| (p.public_key.clone(), inner.hello_for(p)))
                .collect()
        };
        if waiting.is_empty() {
            return Err(NetError::Input("There is no paired device waiting to connect. Pair first.".into()));
        }
        let mut last = NetError::Timeout;
        for addr in addrs {
            for (id, hello) in &waiting {
                let key = key_from_hex(id).expect("stored ids are valid keys");
                match inner.open_session(addr, &key, hello) {
                    Ok((stream, handshake)) => {
                        let inner = inner.clone();
                        spawn("lanbridge-session", move || inner.run_session(stream, handshake, addr, true));
                        return Ok(());
                    }
                    Err(e) => last = e,
                }
            }
        }
        Err(last)
    }

    /// Records which side holds the keyboard and mouse and tells the peer.
    pub fn set_role(&self, id: &str, local_controls: bool) {
        {
            let mut st = self.inner.lock();
            let Some(peer) = st.config.peer_mut(id) else { return };
            if peer.local_controls == local_controls {
                return;
            }
            peer.local_controls = local_controls;
            peer.role_counter += 1;
            let claim = RoleClaim { counter: peer.role_counter, sender_controls: local_controls };
            if let Some(conn) = st.conns.get(id) {
                let _ = conn.tx.send(SessionEvent::Send(Message::Role(claim)));
            }
            self.inner.save(&st);
        }
        self.inner.publish();
    }

    /// Records how the two screens are arranged and tells the peer.
    /// `peer_edge` is the side of this machine's screen the peer's touches.
    pub fn set_layout(&self, id: &str, peer_edge: Edge) {
        {
            let mut st = self.inner.lock();
            let Some(peer) = st.config.peer_mut(id) else { return };
            if peer.peer_edge == peer_edge {
                return;
            }
            peer.peer_edge = peer_edge;
            peer.layout_counter += 1;
            let claim = LayoutClaim { counter: peer.layout_counter, peer_edge };
            if let Some(conn) = st.conns.get(id) {
                let _ = conn.tx.send(SessionEvent::Send(Message::Layout(claim)));
            }
            self.inner.save(&st);
        }
        self.inner.publish();
    }

    /// Queues a message for a connected peer. Returns false if it is not
    /// connected.
    pub fn send(&self, id: &str, message: Message) -> bool {
        let st = self.inner.lock();
        st.conns.get(id).is_some_and(|conn| conn.tx.send(SessionEvent::Send(message)).is_ok())
    }

    /// Queues messages that are large and in no hurry, such as the pieces of
    /// a clipboard image. They are sent in order, one at a time, and only
    /// when nothing given to [`Net::send`] is waiting, so a long transfer
    /// never holds up the keyboard and mouse. Returns false if the peer is
    /// not connected.
    pub fn send_bulk(&self, id: &str, messages: impl IntoIterator<Item = Message>) -> bool {
        let st = self.inner.lock();
        st.conns.get(id).is_some_and(|conn| {
            conn.bulk.lock().unwrap().extend(messages);
            conn.tx.send(SessionEvent::BulkWaiting).is_ok()
        })
    }

    /// Shows in the UI whether input is flowing to or from this peer:
    /// `idle`, `controlling` or `controlled`.
    pub fn set_activity(&self, id: &str, activity: &'static str) {
        {
            let mut st = self.inner.lock();
            if activity == "idle" {
                st.activity.remove(id);
            } else {
                st.activity.insert(id.to_string(), activity);
            }
        }
        self.inner.publish();
    }

    /// Remembers whether to check for a newer build each time the app opens.
    pub fn set_check_updates(&self, on: bool) {
        {
            let mut st = self.inner.lock();
            st.config.check_updates = on;
            self.inner.save(&st);
        }
        self.inner.publish();
    }

    /// Shows in the UI why input sharing cannot work here, or clears it.
    pub fn set_input_error(&self, error: Option<String>) {
        self.inner.lock().input_error = error;
        self.inner.publish();
    }

    /// Stops accepting and dialling, says goodbye to connected peers and
    /// tells the LAN this device is leaving. Safe to call more than once.
    pub fn shutdown(&self) {
        let inner = &self.inner;
        let had_peers = {
            let mut st = inner.lock();
            if st.closing {
                return;
            }
            // From here nothing new connects, so a peer that notices the
            // goodbye cannot reconnect in the moment before the process exits.
            st.closing = true;
            let had_peers = !st.conns.is_empty();
            for (_, conn) in st.conns.drain() {
                let _ = conn.tx.send(SessionEvent::Send(Message::Bye));
            }
            had_peers
        };
        inner.stop_tick.lock().unwrap().take();
        // The accept thread is blocked waiting for a connection; give it one.
        let _ = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], inner.port)), CONNECT_TIMEOUT);
        for thread in inner.threads.lock().unwrap().drain(..) {
            let _ = thread.join();
        }
        if had_peers {
            // Let the session threads write the goodbye before the process ends.
            thread::sleep(Duration::from_millis(150));
        }
        if let Some(discovery) = inner.discovery.lock().unwrap().take() {
            discovery.stop();
        }
    }
}

impl Snapshot {
    /// The snapshot as JSON with camelCase keys, the form the UI consumes.
    pub fn to_json(&self) -> String {
        let mut o = String::with_capacity(512);
        o.push('{');
        json_str(&mut o, "deviceName", &self.device_name);
        json_str(&mut o, "fingerprint", &self.fingerprint);
        json_str(&mut o, "os", &self.os);
        json_str(&mut o, "build", &self.build);
        json_raw(&mut o, "port", &self.port.to_string());
        json_opt(&mut o, "address", self.address.as_deref());
        json_opt(&mut o, "discoveryError", self.discovery_error.as_deref());
        json_opt(&mut o, "inputError", self.input_error.as_deref());
        json_raw(&mut o, "checkUpdates", if self.check_updates { "true" } else { "false" });
        match &self.pairing {
            Some(p) => {
                let mut inner = String::from("{");
                json_str(&mut inner, "code", &p.code);
                json_raw(&mut inner, "expiresAtMs", &p.expires_at_ms.to_string());
                close(&mut inner, '}');
                json_raw(&mut o, "pairing", &inner);
            }
            None => json_raw(&mut o, "pairing", "null"),
        }
        json_opt(&mut o, "pairingNotice", self.pairing_notice.as_deref());
        let mut peers = String::from("[");
        for p in &self.peers {
            peers.push('{');
            json_str(&mut peers, "id", &p.id);
            json_str(&mut peers, "fingerprint", &p.fingerprint);
            json_str(&mut peers, "name", &p.name);
            json_str(&mut peers, "os", &p.os);
            json_raw(&mut peers, "paired", if p.paired { "true" } else { "false" });
            json_raw(&mut peers, "linked", if p.linked { "true" } else { "false" });
            json_str(&mut peers, "status", p.status);
            json_opt(&mut peers, "address", p.address.as_deref());
            json_raw(&mut peers, "latencyMs", &p.latency_ms.map_or("null".into(), |ms| ms.to_string()));
            json_raw(&mut peers, "localControls", if p.local_controls { "true" } else { "false" });
            json_str(&mut peers, "peerEdge", p.peer_edge);
            json_str(&mut peers, "activity", p.activity);
            json_opt(&mut peers, "error", p.error.as_deref());
            close(&mut peers, '}');
            peers.push(',');
        }
        close(&mut peers, ']');
        json_raw(&mut o, "peers", &peers);
        close(&mut o, '}');
        o
    }
}

/// Writes `"key":value,` where `value` is already JSON.
fn json_raw(out: &mut String, key: &str, value: &str) {
    out.push('"');
    out.push_str(key);
    out.push_str("\":");
    out.push_str(value);
    out.push(',');
}

fn json_str(out: &mut String, key: &str, value: &str) {
    json_raw(out, key, &json_quote(value));
}

fn json_opt(out: &mut String, key: &str, value: Option<&str>) {
    match value {
        Some(v) => json_str(out, key, v),
        None => json_raw(out, key, "null"),
    }
}

/// Replaces the trailing comma, if any, with the closing bracket.
fn close(out: &mut String, bracket: char) {
    if out.ends_with(',') {
        out.pop();
    }
    out.push(bracket);
}

/// A JSON string literal. Device names come from other machines, so every
/// character that could end the string or the script around it is escaped.
fn json_quote(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '<' || c == '>' || c == '&' || c == '\u{2028}' || c == '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl PairingWindow {
    fn new(failures: u32) -> Self {
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        PairingWindow {
            code: pairing::new_code(),
            expires: Instant::now() + PAIRING_WINDOW,
            expires_at_ms: now_ms + PAIRING_WINDOW.as_millis() as u64,
            failures,
        }
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn save(&self, st: &State) {
        // Losing a settings write costs at most a re-pairing; it must not
        // take the session down with it.
        let _ = st.config.save(&self.dir);
    }

    fn hello(&self, role: RoleClaim) -> Hello {
        Hello {
            version: PROTOCOL_VERSION,
            os: Os::current(),
            name: self.name.clone(),
            build: self.build.clone(),
            role,
        }
    }

    fn hello_for(&self, peer: &PeerConfig) -> Hello {
        self.hello(RoleClaim { counter: peer.role_counter, sender_controls: peer.local_controls })
    }

    /// Never call this while holding the state lock.
    fn publish(&self) {
        let mut published = self.published.lock().unwrap();
        let next = self.build_snapshot(&self.lock());
        if published.last == next {
            return;
        }
        published.last = next.clone();
        published.subscribers.retain(|tx| tx.send(next.clone()).is_ok());
    }

    fn build_snapshot(&self, st: &State) -> Snapshot {
        let mut peers: Vec<PeerView> = st
            .config
            .peers
            .iter()
            .map(|p| {
                let conn = st.conns.get(&p.public_key);
                let status = if conn.is_some() {
                    "connected"
                } else if !p.linked {
                    if st.found.contains_key(&p.public_key) {
                        "available"
                    } else {
                        "away"
                    }
                } else if st.dialing.contains(&p.public_key) {
                    "connecting"
                } else {
                    "searching"
                };
                let address = conn
                    .map(|c| c.addr.ip().to_string())
                    .or_else(|| st.found.get(&p.public_key).map(|f| f.addr.to_string()))
                    .or_else(|| p.last_addr.clone());
                PeerView {
                    id: p.public_key.clone(),
                    fingerprint: fingerprint_of(&p.public_key),
                    name: p.name.clone(),
                    os: p.os.clone(),
                    paired: true,
                    linked: p.linked,
                    status,
                    address,
                    latency_ms: conn.and_then(|c| c.latency_ms),
                    local_controls: p.local_controls,
                    peer_edge: p.peer_edge.as_str(),
                    activity: conn.and_then(|_| st.activity.get(&p.public_key).copied()).unwrap_or("idle"),
                    error: st.errors.get(&p.public_key).cloned(),
                }
            })
            .collect();

        let mut available: Vec<PeerView> = st
            .found
            .iter()
            .filter(|(id, _)| st.config.peer(id).is_none())
            .map(|(id, f)| PeerView {
                id: id.clone(),
                fingerprint: fingerprint_of(id),
                name: f.name.clone(),
                os: f.os.as_str().into(),
                paired: false,
                linked: false,
                status: "available",
                address: Some(f.addr.to_string()),
                latency_ms: None,
                local_controls: false,
                peer_edge: "right",
                activity: "idle",
                error: None,
            })
            .collect();
        available.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        peers.extend(available);

        Snapshot {
            device_name: self.name.clone(),
            fingerprint: fingerprint(self.identity.public()),
            os: Os::current().as_str().into(),
            build: self.build.clone(),
            port: self.port,
            address: st.address.clone(),
            discovery_error: st.discovery_error.clone(),
            input_error: st.input_error.clone(),
            check_updates: st.config.check_updates,
            pairing: st.pairing.as_ref().map(|p| PairingView { code: p.code.clone(), expires_at_ms: p.expires_at_ms }),
            pairing_notice: st.pairing_notice.clone(),
            peers,
        }
    }

    /// Turns what the user picked or typed into addresses to try.
    fn resolve(&self, target: &str) -> Result<Vec<SocketAddr>, NetError> {
        let target = target.trim();
        if let Some(found) = self.lock().found.get(target) {
            return Ok(vec![found.addr]);
        }
        let bad =
            || NetError::Input("Enter the address and port shown on the other device, like 192.168.1.20:51234.".into());
        let addrs: Vec<SocketAddr> = target.to_socket_addrs().map_err(|_| bad())?.filter(SocketAddr::is_ipv4).collect();
        if addrs.is_empty() {
            return Err(bad());
        }
        Ok(addrs)
    }

    fn store_peer(&self, paired: &Paired, last_addr: Option<SocketAddr>) -> Result<(), NetError> {
        let id = to_hex(&paired.peer_key);
        if id == self.my_id {
            return Err(NetError::Input("That address is this device.".into()));
        }
        let mut st = self.lock();
        st.config.peers.retain(|p| p.public_key != id);
        st.config.peers.push(PeerConfig {
            public_key: id.clone(),
            name: clean_name(&paired.hello.name),
            os: paired.hello.os.as_str().into(),
            last_addr: last_addr.map(|a| a.to_string()),
            // Both sides apply the same rules, so they start out agreeing:
            // one controls, and their screens sit side by side.
            local_controls: self.my_id < id,
            role_counter: 0,
            peer_edge: if self.my_id < id { Edge::Right } else { Edge::Left },
            layout_counter: 0,
            linked: true,
        });
        st.errors.remove(&id);
        st.config.save(&self.dir)?;
        Ok(())
    }

    fn on_discovery(self: &Arc<Self>, event: discovery::Event) {
        match event {
            discovery::Event::Found { id, name, os, addr } => {
                let id = to_hex(&id);
                let dial = {
                    let mut st = self.lock();
                    st.found.insert(id.clone(), Found { name, os, addr, last_seen: Instant::now() });
                    st.config.peer(&id).is_some_and(|p| p.linked) && !st.conns.contains_key(&id) && !st.dialing.contains(&id)
                };
                if dial {
                    let inner = self.clone();
                    spawn("lanbridge-dial", move || inner.dial(id));
                }
            }
            discovery::Event::Lost { id } => {
                self.lock().found.remove(&to_hex(&id));
            }
        }
        self.publish();
    }

    fn tick(self: &Arc<Self>, count: u64) {
        let to_dial: Vec<String> = {
            let mut st = self.lock();
            if st.closing {
                return;
            }
            let now = Instant::now();
            if st.pairing.as_ref().is_some_and(|p| now >= p.expires) {
                st.pairing = None;
            }
            st.found.retain(|_, f| now.duration_since(f.last_seen) < FOUND_EXPIRES);
            st.address = local_address();
            if count % DIAL_EVERY == 0 {
                st.config
                    .peers
                    .iter()
                    // A device that is only remembered is left alone.
                    .filter(|p| p.linked)
                    .map(|p| &p.public_key)
                    .filter(|id| !st.conns.contains_key(*id) && !st.dialing.contains(*id))
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            }
        };
        for id in to_dial {
            let inner = self.clone();
            spawn("lanbridge-dial", move || inner.dial(id));
        }
        if count < 3 || count % ANNOUNCE_EVERY == 0 {
            if let Some(discovery) = self.discovery.lock().unwrap().as_ref() {
                discovery.announce();
            }
        }
        self.publish();
    }

    /// Tries every known address of a paired peer and, on success, runs the
    /// session until it ends.
    fn dial(self: Arc<Self>, peer_id: String) {
        let (key, addrs, hello) = {
            let mut st = self.lock();
            let Some(peer) = st.config.peer(&peer_id).filter(|p| p.linked) else { return };
            if st.closing || st.conns.contains_key(&peer_id) {
                return;
            }
            let mut addrs: Vec<SocketAddr> = st.found.get(&peer_id).map(|f| f.addr).into_iter().collect();
            if let Some(last) = peer.last_addr.as_deref().and_then(|a| a.parse().ok()) {
                if !addrs.contains(&last) {
                    addrs.push(last);
                }
            }
            let hello = self.hello_for(peer);
            let Some(key) = key_from_hex(&peer_id) else { return };
            if addrs.is_empty() || !st.dialing.insert(peer_id.clone()) {
                return;
            }
            (key, addrs, hello)
        };
        self.publish();

        let mut refusal = None;
        for addr in addrs {
            match self.open_session(addr, &key, &hello) {
                Ok((stream, handshake)) => {
                    // Clears `dialing` when it registers the connection.
                    self.run_session(stream, handshake, addr, true);
                    return;
                }
                // Unreachable just means the app is closed over there.
                Err(NetError::Io(_) | NetError::Timeout) => {}
                Err(e) => refusal = Some(e.to_string()),
            }
        }
        {
            let mut st = self.lock();
            st.dialing.remove(&peer_id);
            match refusal {
                Some(e) => st.errors.insert(peer_id, e),
                None => st.errors.remove(&peer_id),
            };
        }
        self.publish();
    }

    fn open_session(&self, addr: SocketAddr, key: &[u8; 32], hello: &Hello) -> Result<(TcpStream, Handshake), NetError> {
        let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
        prepare(&stream, HANDSHAKE_TIMEOUT);
        let handshake = session::connect(&mut stream, &self.identity, key, hello)?;
        Ok((stream, handshake))
    }

    fn accept_loop(self: Arc<Self>, listener: TcpListener) {
        for stream in listener.incoming() {
            if self.lock().closing {
                return;
            }
            match stream {
                Ok(stream) => {
                    let inner = self.clone();
                    spawn("lanbridge-incoming", move || inner.incoming(stream));
                }
                Err(_) => thread::sleep(Duration::from_millis(200)),
            }
        }
    }

    fn incoming(self: Arc<Self>, mut stream: TcpStream) {
        let Ok(addr) = stream.peer_addr() else { return };
        // Whatever the router or firewall lets through, only the local
        // network is ever answered.
        if !crate::is_local_network(addr.ip()) {
            return;
        }
        prepare(&stream, HANDSHAKE_TIMEOUT);
        let mut preamble = [0u8; 5];
        if stream.read_exact(&mut preamble).is_err() || preamble[..4] != MAGIC {
            return;
        }
        match ConnKind::from_byte(preamble[4]) {
            Some(ConnKind::Pair) => self.incoming_pair(stream),
            Some(ConnKind::Session) => {
                let accepted = session::accept(&mut stream, &self.identity, |key| {
                    let st = self.lock();
                    st.config.peer(&to_hex(key)).map(|p| self.hello_for(p))
                });
                if let Ok(handshake) = accepted {
                    self.run_session(stream, handshake, addr, false);
                }
            }
            // Any local program can ask the window to show itself; from
            // another machine the request is ignored.
            Some(ConnKind::Activate) => {
                if let (true, Some(activate)) = (addr.ip().is_loopback(), &self.on_activate) {
                    activate();
                }
            }
            // The same goes for asking it to quit.
            Some(ConnKind::Quit) => {
                if addr.ip().is_loopback() {
                    if let Some(quit) = self.on_quit.lock().unwrap().as_ref() {
                        quit();
                    }
                }
            }
            None => {}
        }
    }

    fn incoming_pair(self: &Arc<Self>, mut stream: TcpStream) {
        // Without an open pairing window the connection is dropped unanswered.
        let Some(code) = self.lock().pairing.as_ref().map(|p| p.code.clone()) else { return };
        let hello = self.hello(RoleClaim { counter: 0, sender_controls: false });
        let result =
            pairing::respond(&mut stream, &code, &self.identity, &hello, |paired| self.store_peer(paired, None));

        let mut st = self.lock();
        match result {
            Ok(_) => {
                st.pairing = None;
                st.pairing_notice = None;
            }
            // Only a guess at the code currently on screen counts against it.
            Err(NetError::PairingRejected) if st.pairing.as_ref().is_some_and(|p| p.code == code) => {
                let failures = st.pairing.as_ref().map_or(0, |p| p.failures) + 1;
                if failures >= PAIRING_ATTEMPTS {
                    st.pairing = None;
                    st.pairing_notice = Some("Pairing closed after several wrong codes.".into());
                } else {
                    st.pairing = Some(PairingWindow::new(failures));
                    st.pairing_notice =
                        Some("A wrong code was entered on the other device. The code has changed.".into());
                }
            }
            Err(_) => {}
        }
        drop(st);
        self.publish();
    }

    /// Runs an established session on the calling thread until either side
    /// ends it.
    fn run_session(self: &Arc<Self>, stream: TcpStream, handshake: Handshake, addr: SocketAddr, we_initiated: bool) {
        let peer_id = to_hex(&handshake.peer_key);
        let conn_id = self.next_conn.fetch_add(1, Ordering::Relaxed);
        let (tx, events) = mpsc::channel();
        let bulk: Arc<Mutex<VecDeque<Message>>> = Arc::default();
        // A second and third handle to the same socket: one to read from on
        // another thread, one to close it with when the session ends.
        let (read_half, closer) = match (stream.try_clone(), stream.try_clone()) {
            (Ok(r), Ok(c)) => (r, c),
            _ => {
                self.lock().dialing.remove(&peer_id);
                return;
            }
        };
        // From here a silent peer is a dead one.
        let _ = stream.set_read_timeout(Some(PEER_TIMEOUT));
        let hello = handshake.hello.clone();
        let (mut reader, mut writer) = handshake.split(read_half, stream);

        // The handshake proved who this is: a device whose key is on file.
        // Whether it may come in is a second question. A device that has
        // been unpaired is still remembered, and is let back in only if its
        // user has just asked to pair again, which it says first of all.
        let (linked, asking) = {
            let mut st = self.lock();
            if we_initiated {
                st.dialing.remove(&peer_id);
            }
            let asking = st.linking.remove(&peer_id);
            match st.config.peer(&peer_id) {
                Some(peer) if !st.closing => (peer.linked, asking),
                // Forgotten while the handshake was in flight, or quitting.
                _ => return,
            }
        };
        if !linked {
            let invited = !we_initiated && matches!(reader.recv(), Ok(Message::Link));
            if !invited {
                // It was unpaired here while it was away. Telling it so
                // makes it stop trying.
                let _ = writer.send(&Message::Unlink);
                return;
            }
        }
        // Written here, ahead of everything else this side sends, because
        // the other side takes only its first message as the request.
        if asking && writer.send(&Message::Link).is_err() {
            return;
        }
        {
            let mut st = self.lock();
            if st.closing {
                return;
            }
            // Forgotten in the meantime.
            let Some(peer) = st.config.peer_mut(&peer_id) else { return };
            if linked && !peer.linked {
                // Unpaired in the moment since it was looked at. The other
                // device is told when it next tries.
                return;
            }
            peer.linked = true;
            peer.name = clean_name(&hello.name);
            peer.os = hello.os.as_str().into();
            if we_initiated {
                peer.last_addr = Some(addr.to_string());
            }
            merge_role(peer, &self.my_id, hello.role);
            let layout = LayoutClaim { counter: peer.layout_counter, peer_edge: peer.peer_edge };
            self.save(&st);
            // The first thing queued is how this side thinks the screens
            // are arranged, so the two settle on one arrangement.
            let _ = tx.send(SessionEvent::Send(Message::Layout(layout)));

            if let Some(existing) = st.conns.get(&peer_id) {
                // Both sides dialled at once. Each keeps the connection
                // opened by the device with the smaller key, so they agree.
                if existing.we_initiated != we_initiated {
                    let ours_wins = self.my_id < peer_id;
                    if we_initiated != ours_wins {
                        return;
                    }
                }
                let _ = existing.tx.send(SessionEvent::Close);
            }
            st.conns.insert(
                peer_id.clone(),
                Conn { conn_id, tx: tx.clone(), bulk: bulk.clone(), we_initiated, addr, latency_ms: None },
            );
            st.errors.remove(&peer_id);
        }
        self.publish();

        spawn("lanbridge-read", move || loop {
            let received = reader.recv();
            let failed = received.is_err();
            if tx.send(SessionEvent::Received(received)).is_err() || failed {
                break;
            }
        });

        let mut next_ping = Instant::now();
        let mut said_goodbye = false;
        let mut ping_id = 0u32;
        let mut ping_sent = Instant::now();
        loop {
            // Checked on every turn rather than only when the queue is
            // quiet: during a long transfer the queue is never quiet, and a
            // side that stops pinging looks dead to the other.
            if Instant::now() >= next_ping {
                ping_id = ping_id.wrapping_add(1);
                ping_sent = Instant::now();
                next_ping = ping_sent + PING_EVERY;
                if writer.send(&Message::Ping { id: ping_id }).is_err() {
                    break;
                }
            }
            // With bulk waiting, only look at the queue; do not sleep on it.
            let next_bulk = bulk.lock().unwrap().pop_front();
            let wait = if next_bulk.is_some() {
                Duration::ZERO
            } else {
                next_ping.saturating_duration_since(Instant::now())
            };
            let event = match events.try_recv() {
                Ok(event) => Ok(event),
                Err(mpsc::TryRecvError::Disconnected) => Err(RecvTimeoutError::Disconnected),
                Err(mpsc::TryRecvError::Empty) if wait.is_zero() => Err(RecvTimeoutError::Timeout),
                Err(mpsc::TryRecvError::Empty) => events.recv_timeout(wait),
            };
            if let Some(message) = next_bulk {
                if matches!(event, Err(RecvTimeoutError::Timeout)) {
                    // Nothing else wants the connection: send one piece.
                    if writer.send(&message).is_err() {
                        break;
                    }
                    continue;
                }
                bulk.lock().unwrap().push_front(message);
            }
            match event {
                Ok(SessionEvent::Send(message)) => {
                    if writer.send(&message).is_err() {
                        break;
                    }
                    if matches!(message, Message::Bye | Message::Unlink) {
                        said_goodbye = true;
                        break;
                    }
                }
                Ok(SessionEvent::Received(Ok(message))) => match message {
                    Message::Ping { id } => {
                        if writer.send(&Message::Pong { id }).is_err() {
                            break;
                        }
                    }
                    Message::Pong { id } if id == ping_id => {
                        let ms = ping_sent.elapsed().as_millis() as u32;
                        let changed = {
                            let mut st = self.lock();
                            match st.conns.get_mut(&peer_id).filter(|c| c.conn_id == conn_id) {
                                Some(conn) if conn.latency_ms != Some(ms) => {
                                    conn.latency_ms = Some(ms);
                                    true
                                }
                                _ => false,
                            }
                        };
                        if changed {
                            self.publish();
                        }
                    }
                    Message::Pong { .. } => {}
                    Message::Role(claim) => {
                        {
                            let mut st = self.lock();
                            if let Some(peer) = st.config.peer_mut(&peer_id) {
                                merge_role(peer, &self.my_id, claim);
                            }
                            self.save(&st);
                        }
                        self.publish();
                    }
                    Message::Layout(claim) => {
                        {
                            let mut st = self.lock();
                            if let Some(peer) = st.config.peer_mut(&peer_id) {
                                merge_layout(peer, &self.my_id, claim);
                            }
                            self.save(&st);
                        }
                        self.publish();
                    }
                    Message::Bye => break,
                    // The other user unpaired: so does this side. The
                    // device stays remembered.
                    Message::Unlink => {
                        let mut st = self.lock();
                        if let Some(peer) = st.config.peer_mut(&peer_id) {
                            peer.linked = false;
                        }
                        st.linking.remove(&peer_id);
                        self.save(&st);
                        break;
                    }
                    // Only means something as the first message from a
                    // device that was unpaired, which is handled before
                    // the session starts.
                    Message::Link => {}
                    // Input and clipboard traffic belongs to whoever is
                    // driving the keyboard, mouse and clipboard.
                    other => {
                        if let Some(deliver) = &self.on_message {
                            deliver(&peer_id, other);
                        }
                    }
                },
                // A read error (including the silence timeout), a
                // replacement connection, or every sender gone.
                Ok(SessionEvent::Received(Err(_))) | Ok(SessionEvent::Close) | Err(RecvTimeoutError::Disconnected) => {
                    break
                }
                // The loop's next turn sends whatever is due.
                Ok(SessionEvent::BulkWaiting) | Err(RecvTimeoutError::Timeout) => {}
            }
        }

        if said_goodbye {
            // The last message has to arrive: closing outright, with
            // anything from the peer still unread, can make the operating
            // system throw away what was just sent. So only the sending
            // half is closed, and the peer is given a moment to hang up.
            let _ = closer.shutdown(Shutdown::Write);
            let until = Instant::now() + GOODBYE_WAIT;
            loop {
                match events.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(SessionEvent::Received(Err(_))) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        }
        // Unblocks the reading thread.
        let _ = closer.shutdown(Shutdown::Both);
        {
            let mut st = self.lock();
            if st.conns.get(&peer_id).is_some_and(|c| c.conn_id == conn_id) {
                st.conns.remove(&peer_id);
                st.activity.remove(&peer_id);
            }
        }
        self.publish();
    }
}

/// Folds the peer's view of who controls into ours. The decision with the
/// higher counter is newer and wins. If both sides flipped the toggle the
/// same number of times and still disagree, the device with the smaller key
/// controls; both sides apply the same rule, so they converge.
fn merge_role(peer: &mut PeerConfig, my_id: &str, claim: RoleClaim) {
    if claim.counter > peer.role_counter {
        peer.role_counter = claim.counter;
        peer.local_controls = !claim.sender_controls;
    } else if claim.counter == peer.role_counter && peer.local_controls == claim.sender_controls {
        peer.local_controls = my_id < peer.public_key.as_str();
    }
}

/// The same for the screen arrangement. The claim names the side of the
/// *sender's* screen that this machine touches, so this machine's view is
/// the opposite side.
fn merge_layout(peer: &mut PeerConfig, my_id: &str, claim: LayoutClaim) {
    let theirs = claim.peer_edge.opposite();
    if claim.counter > peer.layout_counter {
        peer.layout_counter = claim.counter;
        peer.peer_edge = theirs;
    } else if claim.counter == peer.layout_counter && peer.peer_edge != theirs && my_id > peer.public_key.as_str() {
        // Equally old and different: the device with the smaller key keeps
        // its arrangement and the other adopts it.
        peer.peer_edge = theirs;
    }
}

/// Socket settings every connection gets before its handshake.
fn prepare(stream: &TcpStream, read_timeout: Duration) {
    // Input events are tiny and must not wait to be batched.
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(read_timeout));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    // A machine that cannot start a thread cannot run the app at all.
    thread::Builder::new().name(name.into()).spawn(f).expect("thread starts")
}

fn fingerprint_of(id: &str) -> String {
    key_from_hex(id).map(|k| fingerprint(&k)).unwrap_or_default()
}

fn local_address() -> Option<String> {
    discovery::primary_ipv4().map(|ip| ip.to_string())
}

/// The machine's name as its user knows it.
fn device_name() -> String {
    let raw = if cfg!(windows) { std::env::var("COMPUTERNAME").ok() } else { unix_hostname() };
    let raw = raw.unwrap_or_default();
    clean_name(raw.strip_suffix(".local").unwrap_or(&raw))
}

#[cfg(unix)]
fn unix_hostname() -> Option<String> {
    use std::ffi::{c_char, c_int, CStr};
    extern "C" {
        fn gethostname(name: *mut c_char, len: usize) -> c_int;
    }
    let mut buf = [0 as c_char; 256];
    // SAFETY: the buffer is valid for the length given, minus one so it
    // always ends in a zero byte even if the name was cut short.
    let ok = unsafe { gethostname(buf.as_mut_ptr(), buf.len() - 1) } == 0;
    // SAFETY: `buf` is zero-terminated: it started zeroed and the last byte
    // was never written.
    ok.then(|| unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned())
}

#[cfg(not(unix))]
fn unix_hostname() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(key: &str, local_controls: bool, counter: u64) -> PeerConfig {
        PeerConfig { public_key: key.into(), local_controls, role_counter: counter, ..PeerConfig::default() }
    }

    #[test]
    fn a_newer_decision_from_the_peer_wins() {
        let mut p = peer("bb", true, 2);
        merge_role(&mut p, "aa", RoleClaim { counter: 3, sender_controls: true });
        assert!(!p.local_controls);
        assert_eq!(p.role_counter, 3);
    }

    #[test]
    fn an_older_decision_from_the_peer_is_ignored() {
        let mut p = peer("bb", true, 5);
        merge_role(&mut p, "aa", RoleClaim { counter: 4, sender_controls: true });
        assert!(p.local_controls);
        assert_eq!(p.role_counter, 5);
    }

    #[test]
    fn equally_old_conflicting_decisions_converge() {
        for (mine, theirs) in [(true, true), (false, false)] {
            // Device "aa" sees peer "bb" and vice versa, each holding `mine`
            // or `theirs` as its own view and hearing the other's claim.
            let mut on_a = peer("bb", mine, 1);
            let mut on_b = peer("aa", theirs, 1);
            merge_role(&mut on_a, "aa", RoleClaim { counter: 1, sender_controls: theirs });
            merge_role(&mut on_b, "bb", RoleClaim { counter: 1, sender_controls: mine });
            assert!(on_a.local_controls, "smaller key controls");
            assert!(!on_b.local_controls);
        }
    }

    #[test]
    fn agreeing_decisions_are_left_alone() {
        let mut p = peer("aa", true, 1);
        merge_role(&mut p, "bb", RoleClaim { counter: 1, sender_controls: false });
        assert!(p.local_controls);
    }

    #[test]
    fn a_newer_arrangement_from_the_peer_is_mirrored() {
        let mut p = peer("bb", true, 0);
        merge_layout(&mut p, "aa", LayoutClaim { counter: 2, peer_edge: Edge::Top });
        assert_eq!(p.peer_edge, Edge::Bottom);
        assert_eq!(p.layout_counter, 2);
        merge_layout(&mut p, "aa", LayoutClaim { counter: 1, peer_edge: Edge::Left });
        assert_eq!(p.peer_edge, Edge::Bottom, "an older arrangement is ignored");
    }

    #[test]
    fn equally_old_conflicting_arrangements_converge() {
        // "aa" thinks "bb" is above it; "bb" thinks "aa" is to its left.
        let mut on_a = PeerConfig { peer_edge: Edge::Top, ..peer("bb", true, 0) };
        let mut on_b = PeerConfig { peer_edge: Edge::Left, ..peer("aa", false, 0) };
        let (from_a, from_b) = (
            LayoutClaim { counter: 0, peer_edge: on_a.peer_edge },
            LayoutClaim { counter: 0, peer_edge: on_b.peer_edge },
        );
        merge_layout(&mut on_a, "aa", from_b);
        merge_layout(&mut on_b, "bb", from_a);
        assert_eq!(on_a.peer_edge, Edge::Top, "the smaller key keeps its arrangement");
        assert_eq!(on_b.peer_edge, Edge::Bottom, "and the other mirrors it");
    }

    #[test]
    fn json_strings_cannot_break_out() {
        assert_eq!(json_quote("plain"), "\"plain\"");
        assert_eq!(json_quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(json_quote("</script>\n\u{1}"), "\"\\u003c/script\\u003e\\n\\u0001\"");
    }

    #[test]
    fn a_snapshot_serialises_to_the_shape_the_ui_reads() {
        let snapshot = Snapshot {
            device_name: "PC \"one\"".into(),
            fingerprint: "AAAA-BBBB-CCCC-DDDD".into(),
            os: "windows".into(),
            build: "dev".into(),
            port: 51234,
            address: Some("192.168.1.20".into()),
            discovery_error: None,
            input_error: None,
            check_updates: false,
            pairing: Some(PairingView { code: "482913".into(), expires_at_ms: 1700000000000 }),
            pairing_notice: None,
            peers: vec![PeerView {
                id: "ab".repeat(32),
                fingerprint: "1111-2222-3333-4444".into(),
                name: "Mac".into(),
                os: "macos".into(),
                paired: true,
                linked: true,
                status: "connected",
                address: Some("192.168.1.42".into()),
                latency_ms: Some(1),
                local_controls: true,
                peer_edge: "right",
                activity: "idle",
                error: None,
            }],
        };
        let expected = format!(
            concat!(
                r#"{{"deviceName":"PC \"one\"","fingerprint":"AAAA-BBBB-CCCC-DDDD","os":"windows","build":"dev","#,
                r#""port":51234,"address":"192.168.1.20","discoveryError":null,"inputError":null,"checkUpdates":false,"#,
                r#""pairing":{{"code":"482913","expiresAtMs":1700000000000}},"pairingNotice":null,"#,
                r#""peers":[{{"id":"{}","fingerprint":"1111-2222-3333-4444","name":"Mac","os":"macos","paired":true,"linked":true,"#,
                r#""status":"connected","address":"192.168.1.42","latencyMs":1,"localControls":true,"#,
                r#""peerEdge":"right","activity":"idle","error":null}}]}}"#
            ),
            "ab".repeat(32)
        );
        assert_eq!(snapshot.to_json(), expected);

        let empty = Snapshot { peers: Vec::new(), pairing: None, ..snapshot };
        assert!(empty.to_json().ends_with(r#""pairing":null,"pairingNotice":null,"peers":[]}"#));
    }
}
