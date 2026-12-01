//! The running network service: listens, discovers, pairs and keeps paired
//! devices connected.
//!
//! All state sits behind one mutex that is never held across an `await`.
//! Every change ends with [`Inner::publish`], which pushes a fresh
//! [`Snapshot`] to the UI if anything visible changed.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lb_proto::{ConnKind, Hello, Message, Os, RoleClaim, MAGIC, PROTOCOL_VERSION};
use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::config::{Config, PeerConfig};
use crate::discovery::{self, Discovery};
use crate::identity::{fingerprint, Identity};
use crate::pairing::{self, Paired};
use crate::session::{self, Established};
use crate::{key_from_hex, to_hex, NetError};

/// How long a pairing code stays valid.
const PAIRING_WINDOW: Duration = Duration::from_secs(120);
/// Wrong codes tolerated before pairing closes. Each wrong code also replaces
/// the code, so every guess is against a fresh one-in-a-million target.
const PAIRING_ATTEMPTS: u32 = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
const PING_EVERY: Duration = Duration::from_millis(500);
/// Silence after which a peer is treated as gone.
const PEER_TIMEOUT: Duration = Duration::from_millis(1500);
/// How often unconnected paired peers are retried.
const TICK: Duration = Duration::from_secs(2);

pub struct Options {
    /// Settings folder; see [`crate::default_dir`].
    pub dir: PathBuf,
    /// Build identifier shown in both UIs.
    pub build: String,
    /// Advertise and browse with mDNS. Tests turn this off.
    pub discovery: bool,
}

/// Everything the UI shows, republished whenever any of it changes.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub device_name: String,
    /// This device's key fingerprint, for comparing by eye.
    pub fingerprint: String,
    pub os: String,
    pub build: String,
    pub port: u16,
    /// This machine's LAN addresses, for manual entry on the other one.
    pub addresses: Vec<String>,
    /// Set when discovery could not start; manual entry still works.
    pub discovery_error: Option<String>,
    pub pairing: Option<PairingView>,
    /// Something the user should know about the last pairing attempt.
    pub pairing_notice: Option<String>,
    pub peers: Vec<PeerView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingView {
    pub code: String,
    /// Unix time in milliseconds.
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerView {
    /// The peer's public key in hex.
    pub id: String,
    pub fingerprint: String,
    pub name: String,
    pub os: String,
    pub paired: bool,
    /// `connected`, `connecting`, `searching` (paired) or `available` (not paired).
    pub status: &'static str,
    pub address: Option<String>,
    pub latency_ms: Option<u32>,
    /// True when this machine holds the keyboard and mouse.
    pub local_controls: bool,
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
    state: Mutex<State>,
    snapshot: watch::Sender<Snapshot>,
    discovery: Mutex<Option<Discovery>>,
    next_conn: AtomicU64,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

#[derive(Default)]
struct State {
    config: Config,
    pairing: Option<PairingWindow>,
    pairing_notice: Option<String>,
    found: HashMap<String, discovery::Found>,
    conns: HashMap<String, Conn>,
    dialing: HashSet<String>,
    errors: HashMap<String, String>,
    addresses: Vec<String>,
    /// This machine's IPv4 networks as (address, netmask).
    nets: Vec<(Ipv4Addr, Ipv4Addr)>,
    discovery_error: Option<String>,
    /// Set once shutdown starts, so nothing new connects while quitting.
    closing: bool,
}

struct PairingWindow {
    code: String,
    expires: Instant,
    expires_at_ms: u64,
    failures: u32,
}

struct Conn {
    conn_id: u64,
    /// Dropping this ends the session task.
    tx: mpsc::UnboundedSender<Message>,
    we_initiated: bool,
    addr: SocketAddr,
    latency_ms: Option<u32>,
}

impl Net {
    /// Loads (or creates) this device's identity and settings, starts
    /// listening and discovering. Must be called inside a Tokio runtime.
    pub async fn start(opts: Options) -> Result<Net, NetError> {
        let identity = Identity::load_or_create(&opts.dir)?;
        let mut config = Config::load(&opts.dir)?;
        config.peers.retain(|p| key_from_hex(&p.public_key).is_some());

        // Reuse the saved port so manually entered addresses keep working.
        // On first run, or if something else has taken it, let the OS pick.
        let listener = match config.port {
            0 => None,
            port => TcpListener::bind(("0.0.0.0", port)).await.ok(),
        };
        let listener = match listener {
            Some(l) => l,
            None => TcpListener::bind(("0.0.0.0", 0)).await?,
        };
        let port = listener.local_addr()?.port();
        if config.port != port {
            config.port = port;
            config.save(&opts.dir)?;
        }

        let my_id = to_hex(identity.public());
        let name = device_name();
        let (addresses, nets) = local_network();
        let state = State { config, addresses, nets, ..State::default() };
        let (snapshot, _) = watch::channel(Snapshot {
            device_name: name.clone(),
            fingerprint: fingerprint(identity.public()),
            os: Os::current().as_str().into(),
            build: opts.build.clone(),
            port,
            addresses: Vec::new(),
            discovery_error: None,
            pairing: None,
            pairing_notice: None,
            peers: Vec::new(),
        });
        let inner = Arc::new(Inner {
            dir: opts.dir,
            identity,
            my_id,
            name,
            build: opts.build,
            port,
            state: Mutex::new(state),
            snapshot,
            discovery: Mutex::new(None),
            next_conn: AtomicU64::new(1),
            tasks: Mutex::new(Vec::new()),
        });

        if opts.discovery {
            let weak = Arc::downgrade(&inner);
            let started = Discovery::start(&inner.my_id, &inner.name, port, move |event| {
                if let Some(inner) = weak.upgrade() {
                    inner.on_discovery(event);
                }
            });
            match started {
                Ok(d) => *inner.discovery.lock().unwrap() = Some(d),
                Err(e) => inner.lock().discovery_error = Some(e.to_string()),
            }
        }

        let accept = tokio::spawn(accept_loop(inner.clone(), listener));
        let tick = tokio::spawn(tick_loop(inner.clone()));
        inner.tasks.lock().unwrap().extend([accept, tick]);
        inner.publish();
        Ok(Net { inner })
    }

    pub fn subscribe(&self) -> watch::Receiver<Snapshot> {
        self.inner.snapshot.subscribe()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.inner.snapshot.borrow().clone()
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
    /// discovered device or an `address:port`.
    pub async fn pair_with(&self, target: &str, code: &str) -> Result<(), NetError> {
        let code: String = code.chars().filter(char::is_ascii_digit).collect();
        if code.len() != 6 {
            return Err(NetError::Input("The code is six digits.".into()));
        }
        let inner = &self.inner;
        let hello = inner.hello(RoleClaim { counter: 0, sender_controls: false });
        let mut last = NetError::Timeout;
        for addr in inner.resolve(target).await? {
            let mut stream = match timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
                Ok(Ok(stream)) => stream,
                Ok(Err(e)) => {
                    last = e.into();
                    continue;
                }
                Err(_) => continue,
            };
            let _ = stream.set_nodelay(true);
            // Having reached the device, its answer is final: trying another
            // address with the same code would only burn a second attempt.
            let paired = timeout(HANDSHAKE_TIMEOUT, pairing::initiate(&mut stream, &code, &inner.identity, &hello))
                .await
                .map_err(|_| NetError::Timeout)??;
            inner.store_peer(&paired, Some(addr))?;
            inner.publish();
            tokio::spawn(inner.clone().dial(to_hex(&paired.peer_key)));
            return Ok(());
        }
        Err(last)
    }

    /// Forgets a paired device. It can no longer connect until paired again.
    pub fn unpair(&self, id: &str) {
        {
            let mut st = self.inner.lock();
            if let Some(conn) = st.conns.remove(id) {
                let _ = conn.tx.send(Message::Bye);
            }
            st.config.peers.retain(|p| p.public_key != id);
            st.errors.remove(id);
            self.inner.save(&st);
        }
        self.inner.publish();
    }

    /// Connects to an already paired device at an address the user typed,
    /// for when discovery does not find it.
    pub async fn connect_to(&self, target: &str) -> Result<(), NetError> {
        let inner = &self.inner;
        let addrs = inner.resolve(target).await?;
        let waiting: Vec<(String, Hello)> = {
            let st = inner.lock();
            st.config
                .peers
                .iter()
                .filter(|p| !st.conns.contains_key(&p.public_key))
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
                match inner.open_session(addr, &key, hello).await {
                    Ok(est) => {
                        let inner = inner.clone();
                        tokio::spawn(async move { inner.run_session(est, addr, true).await });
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
                let _ = conn.tx.send(Message::Role(claim));
            }
            self.inner.save(&st);
        }
        self.inner.publish();
    }

    /// Says goodbye to connected peers, withdraws the LAN advertisement and
    /// stops every background task.
    pub async fn shutdown(&self) {
        // Stop accepting and dialling first, so a peer that notices the
        // goodbye cannot reconnect in the moment before the process exits.
        for task in self.inner.tasks.lock().unwrap().drain(..) {
            task.abort();
        }
        let had_peers = {
            let mut st = self.inner.lock();
            st.closing = true;
            let had_peers = !st.conns.is_empty();
            for (_, conn) in st.conns.drain() {
                let _ = conn.tx.send(Message::Bye);
            }
            had_peers
        };
        if had_peers {
            // Let the session tasks write the goodbye before they are dropped.
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        if let Some(discovery) = self.inner.discovery.lock().unwrap().take() {
            let _ = tokio::task::spawn_blocking(move || discovery.stop()).await;
        }
    }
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
        if let Err(e) = st.config.save(&self.dir) {
            log::error!("could not save settings: {e}");
        }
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

    fn publish(&self) {
        let next = self.build_snapshot(&self.lock());
        self.snapshot.send_if_modified(|current| {
            if *current == next {
                false
            } else {
                *current = next;
                true
            }
        });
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
                } else if st.dialing.contains(&p.public_key) {
                    "connecting"
                } else {
                    "searching"
                };
                let address = conn
                    .map(|c| c.addr.ip().to_string())
                    .or_else(|| st.found.get(&p.public_key).map(|f| f.addrs[0].to_string()))
                    .or_else(|| p.last_addr.clone());
                PeerView {
                    id: p.public_key.clone(),
                    fingerprint: fingerprint_of(&p.public_key),
                    name: p.name.clone(),
                    os: p.os.clone(),
                    paired: true,
                    status,
                    address,
                    latency_ms: conn.and_then(|c| c.latency_ms),
                    local_controls: p.local_controls,
                    error: st.errors.get(&p.public_key).cloned(),
                }
            })
            .collect();

        let mut available: Vec<PeerView> = st
            .found
            .values()
            .filter(|f| st.config.peer(&f.id).is_none())
            .map(|f| PeerView {
                id: f.id.clone(),
                fingerprint: fingerprint_of(&f.id),
                name: f.name.clone(),
                os: f.os.as_str().into(),
                paired: false,
                status: "available",
                address: Some(f.addrs[0].to_string()),
                latency_ms: None,
                local_controls: false,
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
            addresses: st.addresses.clone(),
            discovery_error: st.discovery_error.clone(),
            pairing: st.pairing.as_ref().map(|p| PairingView { code: p.code.clone(), expires_at_ms: p.expires_at_ms }),
            pairing_notice: st.pairing_notice.clone(),
            peers,
        }
    }

    /// Turns what the user picked or typed into addresses to try.
    async fn resolve(&self, target: &str) -> Result<Vec<SocketAddr>, NetError> {
        let target = target.trim();
        if let Some(found) = self.lock().found.get(target) {
            return Ok(found.addrs.clone());
        }
        let bad = || NetError::Input("Enter the address and port shown on the other device, like 192.168.1.20:51234.".into());
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host(target).await.map_err(|_| bad())?.filter(SocketAddr::is_ipv4).collect();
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
            name: paired.hello.name.clone(),
            os: paired.hello.os.as_str().into(),
            last_addr: last_addr.map(|a| a.to_string()),
            // Both sides apply the same rule, so they start out agreeing.
            local_controls: self.my_id < id,
            role_counter: 0,
        });
        st.errors.remove(&id);
        st.config.save(&self.dir)?;
        Ok(())
    }

    fn on_discovery(self: &Arc<Self>, event: discovery::Event) {
        match event {
            discovery::Event::Found(mut found) => {
                let paired = {
                    let mut st = self.lock();
                    order_candidates(&mut found.addrs, &st.nets);
                    let paired = st.config.peer(&found.id).is_some();
                    st.found.insert(found.id.clone(), found.clone());
                    paired
                };
                if paired {
                    tokio::spawn(self.clone().dial(found.id));
                }
            }
            discovery::Event::Lost(fullname) => {
                self.lock().found.retain(|_, f| f.fullname != fullname);
            }
        }
        self.publish();
    }

    fn tick(self: &Arc<Self>) {
        let to_dial: Vec<String> = {
            let mut st = self.lock();
            if st.pairing.as_ref().is_some_and(|p| Instant::now() >= p.expires) {
                st.pairing = None;
            }
            (st.addresses, st.nets) = local_network();
            st.config
                .peers
                .iter()
                .map(|p| &p.public_key)
                .filter(|id| !st.conns.contains_key(*id) && !st.dialing.contains(*id))
                .cloned()
                .collect()
        };
        for id in to_dial {
            tokio::spawn(self.clone().dial(id));
        }
        self.publish();
    }

    /// Tries every known address of a paired peer and, on success, runs the
    /// session until it ends.
    async fn dial(self: Arc<Self>, peer_id: String) {
        let (key, addrs, hello) = {
            let mut st = self.lock();
            let Some(peer) = st.config.peer(&peer_id) else { return };
            if st.closing || st.conns.contains_key(&peer_id) {
                return;
            }
            let mut addrs: Vec<SocketAddr> = st.found.get(&peer_id).map(|f| f.addrs.clone()).unwrap_or_default();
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
            match self.open_session(addr, &key, &hello).await {
                Ok(est) => {
                    // Clears `dialing` when it registers the connection.
                    self.run_session(est, addr, true).await;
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

    async fn open_session(&self, addr: SocketAddr, key: &[u8; 32], hello: &Hello) -> Result<Established<TcpStream>, NetError> {
        let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await.map_err(|_| NetError::Timeout)??;
        let _ = stream.set_nodelay(true);
        timeout(HANDSHAKE_TIMEOUT, session::connect(stream, &self.identity, key, hello))
            .await
            .map_err(|_| NetError::Timeout)?
    }

    async fn incoming(self: Arc<Self>, mut stream: TcpStream, addr: SocketAddr) {
        let _ = stream.set_nodelay(true);
        let mut preamble = [0u8; 5];
        if !matches!(timeout(HANDSHAKE_TIMEOUT, stream.read_exact(&mut preamble)).await, Ok(Ok(_))) {
            return;
        }
        if preamble[..4] != MAGIC {
            return;
        }
        match ConnKind::from_byte(preamble[4]) {
            Some(ConnKind::Pair) => self.incoming_pair(stream).await,
            Some(ConnKind::Session) => {
                let accepted = timeout(
                    HANDSHAKE_TIMEOUT,
                    session::accept(stream, &self.identity, |key| {
                        let st = self.lock();
                        st.config.peer(&to_hex(key)).map(|p| self.hello_for(p))
                    }),
                )
                .await;
                if let Ok(Ok(est)) = accepted {
                    self.run_session(est, addr, false).await;
                }
            }
            None => {}
        }
    }

    async fn incoming_pair(self: &Arc<Self>, mut stream: TcpStream) {
        // Without an open pairing window the connection is dropped unanswered.
        let Some(code) = self.lock().pairing.as_ref().map(|p| p.code.clone()) else { return };
        let hello = self.hello(RoleClaim { counter: 0, sender_controls: false });
        let result = timeout(
            HANDSHAKE_TIMEOUT,
            pairing::respond(&mut stream, &code, &self.identity, &hello, |paired| self.store_peer(paired, None)),
        )
        .await;

        let mut st = self.lock();
        match result {
            Ok(Ok(_)) => {
                st.pairing = None;
                st.pairing_notice = None;
            }
            // Only a guess at the code currently on screen counts against it.
            Ok(Err(NetError::PairingRejected)) if st.pairing.as_ref().is_some_and(|p| p.code == code) => {
                let failures = st.pairing.as_ref().map_or(0, |p| p.failures) + 1;
                if failures >= PAIRING_ATTEMPTS {
                    st.pairing = None;
                    st.pairing_notice = Some("Pairing closed after several wrong codes.".into());
                } else {
                    st.pairing = Some(PairingWindow::new(failures));
                    st.pairing_notice = Some("A wrong code was entered on the other device. The code has changed.".into());
                }
            }
            _ => {}
        }
        drop(st);
        self.publish();
    }

    /// Runs an established session until either side ends it.
    async fn run_session(self: &Arc<Self>, est: Established<TcpStream>, addr: SocketAddr, we_initiated: bool) {
        let peer_id = to_hex(&est.peer_key);
        let conn_id = self.next_conn.fetch_add(1, Ordering::Relaxed);
        let (tx, mut outgoing) = mpsc::unbounded_channel();
        {
            let mut st = self.lock();
            if we_initiated {
                st.dialing.remove(&peer_id);
            }
            if st.closing {
                return;
            }
            // Unpaired while the handshake was in flight.
            let Some(peer) = st.config.peer_mut(&peer_id) else { return };
            peer.name = est.hello.name.clone();
            peer.os = est.hello.os.as_str().into();
            if we_initiated {
                peer.last_addr = Some(addr.to_string());
            }
            merge_role(peer, &self.my_id, est.hello.role);
            self.save(&st);

            if let Some(existing) = st.conns.get(&peer_id) {
                // Both sides dialled at once. Each keeps the connection
                // opened by the device with the smaller key, so they agree.
                if existing.we_initiated != we_initiated {
                    let ours_wins = self.my_id < peer_id;
                    if we_initiated != ours_wins {
                        return;
                    }
                }
            }
            st.conns.insert(peer_id.clone(), Conn { conn_id, tx, we_initiated, addr, latency_ms: None });
            st.errors.remove(&peer_id);
        }
        self.publish();

        let Established { mut reader, mut writer, .. } = est;
        // Reading is not cancel safe, so it gets its own task.
        let (in_tx, mut incoming) = mpsc::unbounded_channel();
        let reader_task = tokio::spawn(async move {
            loop {
                let received = reader.recv().await;
                let failed = received.is_err();
                if in_tx.send(received).is_err() || failed {
                    break;
                }
            }
        });

        let mut ping = tokio::time::interval(PING_EVERY);
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_heard = Instant::now();
        let mut ping_id = 0u32;
        let mut ping_sent = Instant::now();

        loop {
            tokio::select! {
                out = outgoing.recv() => {
                    // `None`: this connection was replaced or the app is quitting.
                    let Some(message) = out else { break };
                    if writer.send(&message).await.is_err() || message == Message::Bye {
                        break;
                    }
                }
                received = incoming.recv() => {
                    let Some(Ok(message)) = received else { break };
                    last_heard = Instant::now();
                    match message {
                        Message::Ping { id } => {
                            if writer.send(&Message::Pong { id }).await.is_err() {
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
                        Message::Bye => break,
                    }
                }
                _ = ping.tick() => {
                    if last_heard.elapsed() > PEER_TIMEOUT {
                        break;
                    }
                    ping_id = ping_id.wrapping_add(1);
                    ping_sent = Instant::now();
                    if writer.send(&Message::Ping { id: ping_id }).await.is_err() {
                        break;
                    }
                }
            }
        }

        reader_task.abort();
        {
            let mut st = self.lock();
            if st.conns.get(&peer_id).is_some_and(|c| c.conn_id == conn_id) {
                st.conns.remove(&peer_id);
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

async fn accept_loop(inner: Arc<Inner>, listener: TcpListener) {
    loop {
        match listener.accept().await {
            Ok((stream, addr)) => {
                tokio::spawn(inner.clone().incoming(stream, addr));
            }
            Err(e) => {
                log::warn!("accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

async fn tick_loop(inner: Arc<Inner>) {
    let mut interval = tokio::time::interval(TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        inner.tick();
    }
}

fn fingerprint_of(id: &str) -> String {
    key_from_hex(id).map(|k| fingerprint(&k)).unwrap_or_default()
}

fn device_name() -> String {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    let name = host.strip_suffix(".local").unwrap_or(&host).trim();
    if name.is_empty() {
        "Unnamed device".into()
    } else {
        name.into()
    }
}

/// This machine's LAN addresses for display, and its IPv4 networks.
///
/// The address the default route uses is listed first: machines with virtual
/// adapters (WSL, Hyper-V, VPNs) have several, and that is the one another
/// device on the LAN can actually reach.
fn local_network() -> (Vec<String>, Vec<(Ipv4Addr, Ipv4Addr)>) {
    let nets: Vec<(Ipv4Addr, Ipv4Addr)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() && !v4.ip.is_link_local() => Some((v4.ip, v4.netmask)),
            _ => None,
        })
        .collect();

    // Connecting a UDP socket sends nothing; it only asks the OS which local
    // address it would route from.
    let primary = UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("192.0.2.1:9").and_then(|_| s.local_addr()))
        .ok()
        .map(|a| a.ip());

    let mut ips: Vec<Ipv4Addr> = nets.iter().map(|(ip, _)| *ip).collect();
    ips.sort();
    ips.dedup();
    ips.sort_by_key(|ip| Some(IpAddr::V4(*ip)) != primary);
    (ips.iter().map(Ipv4Addr::to_string).collect(), nets)
}

/// Puts the addresses most likely to be reachable first: those on a network
/// this machine is also on. Loopback is dropped unless it is all there is
/// (two instances on one machine).
fn order_candidates(addrs: &mut Vec<SocketAddr>, nets: &[(Ipv4Addr, Ipv4Addr)]) {
    if addrs.iter().any(|a| !a.ip().is_loopback()) {
        addrs.retain(|a| !a.ip().is_loopback());
    }
    let on_our_network = |addr: &SocketAddr| match addr.ip() {
        IpAddr::V4(ip) => nets.iter().any(|(ours, mask)| u32::from(ip) & u32::from(*mask) == u32::from(*ours) & u32::from(*mask)),
        IpAddr::V6(_) => false,
    };
    addrs.sort_by_key(|a| !on_our_network(a));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(key: &str, local_controls: bool, counter: u64) -> PeerConfig {
        PeerConfig {
            public_key: key.into(),
            name: String::new(),
            os: String::new(),
            last_addr: None,
            local_controls,
            role_counter: counter,
        }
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
    fn addresses_on_a_shared_network_are_tried_first() {
        let nets = [(Ipv4Addr::new(192, 168, 0, 15), Ipv4Addr::new(255, 255, 255, 0))];
        let mut addrs: Vec<SocketAddr> =
            ["127.0.0.1:9", "172.23.128.1:9", "192.168.0.40:9"].iter().map(|a| a.parse().unwrap()).collect();
        order_candidates(&mut addrs, &nets);
        let ordered: Vec<String> = addrs.iter().map(|a| a.ip().to_string()).collect();
        assert_eq!(ordered, ["192.168.0.40", "172.23.128.1"]);

        let mut only_loopback: Vec<SocketAddr> = vec!["127.0.0.1:9".parse().unwrap()];
        order_candidates(&mut only_loopback, &nets);
        assert_eq!(only_loopback.len(), 1);
    }

    #[test]
    fn agreeing_decisions_are_left_alone() {
        let mut p = peer("aa", true, 1);
        merge_role(&mut p, "bb", RoleClaim { counter: 1, sender_controls: false });
        assert!(p.local_controls);
    }
}
