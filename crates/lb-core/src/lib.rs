//! lanbridge control logic.
//!
//! [`lb_net`] moves messages between paired machines and [`lb_input`] reads
//! and replays input on one machine. This crate decides what happens when:
//!
//! * On the **controller** (the machine whose keyboard and mouse are in
//!   use), it watches the edge the other screen sits on. When the pointer is
//!   pushed across, input is captured and sent until the other machine
//!   reports the pointer coming back, a hotkey is pressed, or the connection
//!   drops.
//! * On the **controlled** machine, it replays what arrives and hands
//!   control back when the pointer is pushed out through the shared edge.
//!   It hooks nothing.
//! * On both, copied text and images are sent to the other machine's
//!   clipboard.
//!
//! # Who has the keyboard and mouse
//!
//! The rules below are what keep either machine usable whatever the other
//! one, the network or this program does.
//!
//! * The machine being controlled is never blocked. Nothing is hooked
//!   there; replayed input is added beside its own keyboard and mouse,
//!   which work throughout. Moving its own mouse takes control back.
//! * The controller's input goes to the other machine only once that
//!   machine has said it is acting on it, and comes back by itself if that
//!   machine refuses, does not answer, or disconnects.
//! * The hooks that do the capturing let go by themselves if this thread
//!   stops telling them it is alive.
//! * Nothing here changes a setting on either machine. A held modifier is
//!   sent as one press, so the other machine's shortcuts for accessibility
//!   features are not set off by key repeat.
//!
//! Everything runs on one thread fed by a single queue, so there is exactly
//! one place where the state can change. Reading and writing the clipboard
//! itself is done by a second thread that reports back through that queue,
//! because turning a large picture into a PNG takes long enough to be felt
//! in the pointer otherwise.
//!
//! [`update`] is separate from all of that: checking for and downloading a
//! newer build, only when asked.

pub mod update;

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lb_input::{clipboard, permissions, Capture, CaptureEvent, Injector, InputEvent};
use lb_net::{Net, NetError, Options, Snapshot};
use lb_proto::{Edge, Message, CLIP_CHUNK, MAX_CLIPBOARD, MAX_CLIP_IMAGE, PNG_SIGNATURE};

/// How often the clipboard is checked for something new.
const CLIPBOARD_EVERY: Duration = Duration::from_millis(400);
/// How often a failed attempt to start capturing is retried, for example
/// after a permission is granted.
const RETRY_EVERY: Duration = Duration::from_secs(2);
/// How often the control thread looks around while input is being shared:
/// for the other machine's confirmation, and for the local mouse moving.
const WATCH_EVERY: Duration = Duration::from_millis(100);
/// How long the controller waits for the other machine to confirm it is
/// replaying input before taking the keyboard and mouse back.
const CONFIRM_WITHIN: Duration = Duration::from_millis(700);
/// How often the macOS permissions are looked at again.
const PERMISSIONS_EVERY: Duration = Duration::from_secs(1);

pub struct Core {
    net: Net,
    events: mpsc::Sender<Event>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

enum Event {
    Capture(CaptureEvent),
    Peer(String, Message),
    State(Snapshot),
    Clipboard(ClipDone),
    Stop,
}

impl Core {
    /// Starts the network service and the control thread.
    pub fn start(dir: PathBuf, build: String, on_activate: Option<Box<dyn Fn() + Send + Sync>>) -> Result<Core, NetError> {
        lb_input::init();
        let (events, queue) = mpsc::channel();

        let for_messages = Mutex::new(events.clone());
        let net = Net::start(Options {
            dir,
            build,
            discovery: true,
            on_activate,
            on_message: Some(Box::new(move |from, message| {
                let _ = for_messages.lock().unwrap().send(Event::Peer(from.to_string(), message));
            })),
        })?;

        // Every change the network service publishes becomes an event too.
        let changes = net.subscribe();
        let for_state = events.clone();
        let _ = for_state.send(Event::State(net.snapshot()));
        spawn("lanbridge-state", move || {
            for snapshot in changes {
                if for_state.send(Event::State(snapshot)).is_err() {
                    break;
                }
            }
        });

        let bridge = Bridge::new(net.clone(), events.clone());
        let thread = spawn("lanbridge-control", move || bridge.run(queue));
        Ok(Core { net, events, thread: Mutex::new(Some(thread)) })
    }

    pub fn net(&self) -> &Net {
        &self.net
    }

    /// Hands back any captured input, unhooks everything and shuts the
    /// network service down. Safe to call more than once.
    pub fn shutdown(&self) {
        let _ = self.events.send(Event::Stop);
        if let Some(thread) = self.thread.lock().unwrap().take() {
            let _ = thread.join();
        }
        self.net.shutdown();
    }
}

/// With `LANBRIDGE_TRACE` set in the environment, prints what the control
/// thread decides, with a time, to standard error. For finding faults. It
/// names kinds of event only: never which key, where the pointer is, or
/// anything from the clipboard. Nothing is written to disk.
fn trace(what: impl FnOnce() -> String) {
    // The printing is done by its own thread, so that looking does not
    // change the timing of what is being looked at.
    static ON: std::sync::OnceLock<Option<(Instant, Mutex<mpsc::Sender<String>>)>> = std::sync::OnceLock::new();
    let on = ON.get_or_init(|| {
        std::env::var_os("LANBRIDGE_TRACE")?;
        let (lines, queue) = mpsc::channel::<String>();
        spawn("lanbridge-trace", move || queue.into_iter().for_each(|line| eprintln!("{line}")));
        Some((Instant::now(), Mutex::new(lines)))
    });
    if let Some((start, lines)) = on {
        let _ = lines.lock().unwrap().send(format!("{:>9.3} {}", start.elapsed().as_secs_f64(), what()));
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    // A machine that cannot start a thread cannot run the app at all.
    thread::Builder::new().name(name.into()).spawn(f).expect("thread starts")
}

/// The connected peer and how this machine relates to it.
#[derive(Debug, Clone, PartialEq)]
struct Link {
    id: String,
    /// True if this machine's keyboard and mouse are the ones in use.
    local_controls: bool,
    /// The side of this screen the peer's screen is on.
    peer_edge: Edge,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    /// Input stays on the machine it is typed on.
    Idle,
    /// This machine's input is being sent to the peer.
    Controlling,
    /// The peer's input is being replayed here.
    Controlled,
}

struct Bridge {
    net: Net,
    events: mpsc::Sender<Event>,
    capture: Option<Capture>,
    /// When starting capture last failed, so it is retried now and then.
    capture_failed: Option<Instant>,
    injector: Injector,
    link: Option<Link>,
    mode: Mode,
    clip: Clip,
    last_error: Option<String>,
    /// When the controller started sending input that the other machine has
    /// not yet confirmed it is replaying.
    unconfirmed: Option<Instant>,
    /// Why control last came straight back, shown until it next works.
    notice: Option<String>,
    perms: permissions::Permissions,
    perms_checked: Option<Instant>,
    /// macOS switched off this machine's watch on the keyboard and mouse
    /// for good. It is not started again until something changes.
    capture_broken: bool,
}

/// Something that can be on the clipboard and is shared.
enum Content {
    Text(String),
    /// A PNG file.
    Image(Vec<u8>),
}

impl Content {
    fn bytes(&self) -> &[u8] {
        match self {
            Content::Text(text) => text.as_bytes(),
            Content::Image(png) => png,
        }
    }

    /// Enough to tell whether two things are the same without keeping a
    /// copy of a large picture around.
    fn fingerprint(&self) -> Fingerprint {
        // FNV-1a. This only spots repeats; nothing relies on it for safety.
        let hash = self.bytes().iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| (hash ^ *byte as u64).wrapping_mul(0x0100_0000_01b3));
        Fingerprint { image: matches!(self, Content::Image(_)), len: self.bytes().len(), hash }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Fingerprint {
    image: bool,
    len: usize,
    hash: u64,
}

/// Work for the clipboard thread.
enum ClipJob {
    Read,
    Write(Content),
}

/// The clipboard thread's report on one job.
enum ClipDone {
    /// What was on the clipboard, and its change counter just before it
    /// was read.
    Read { content: Option<Content>, count: u64 },
    /// What was put on the clipboard, if that worked, and its change
    /// counter afterwards.
    Wrote { written: Option<Fingerprint>, count: u64 },
}

struct Clip {
    /// The clipboard's change counter when it was last looked at.
    seen: u64,
    /// What was most recently sent or received, so a clipboard this side
    /// just filled from the peer is not sent straight back.
    synced: Option<Fingerprint>,
    checked: Option<Instant>,
    next_id: u32,
    incoming: Option<Incoming>,
    jobs: mpsc::Sender<ClipJob>,
    /// Jobs the clipboard thread has not reported on yet. The clipboard is
    /// not looked at while there are any, so this side never mistakes its
    /// own half-finished write for something the user copied.
    pending: u32,
}

/// Clipboard contents arriving in pieces.
struct Incoming {
    id: u32,
    len: usize,
    image: bool,
    bytes: Vec<u8>,
}

/// Does each clipboard job in turn until the control thread goes away.
fn clipboard_thread(jobs: mpsc::Receiver<ClipJob>, events: mpsc::Sender<Event>) {
    for job in jobs {
        let done = match job {
            ClipJob::Read => {
                let count = clipboard::change_count();
                ClipDone::Read { content: read_clipboard(), count }
            }
            ClipJob::Write(content) => {
                let ok = match &content {
                    Content::Text(text) => clipboard::write_text(text),
                    Content::Image(png) => clipboard::write_image(png),
                };
                ClipDone::Wrote { written: ok.then(|| content.fingerprint()), count: clipboard::change_count() }
            }
        };
        if events.send(Event::Clipboard(done)).is_err() {
            break;
        }
    }
}

/// What the clipboard holds that can be shared: text if there is any,
/// otherwise a picture.
fn read_clipboard() -> Option<Content> {
    let text = clipboard::read_text().filter(|text| !text.is_empty());
    // A browser's "copy image" puts the picture's address beside it as
    // text. The picture is what was meant.
    if text.as_deref().is_none_or(is_one_link) {
        if let Some(png) = clipboard::read_image(MAX_CLIP_IMAGE) {
            return Some(Content::Image(png));
        }
    }
    text.filter(|text| text.len() <= MAX_CLIPBOARD).map(Content::Text)
}

/// True for text that is a single web or file address and nothing else.
fn is_one_link(text: &str) -> bool {
    let text = text.trim();
    !text.contains(char::is_whitespace) && ["http://", "https://", "file://", "data:"].iter().any(|start| text.starts_with(start))
}

impl Bridge {
    fn new(net: Net, events: mpsc::Sender<Event>) -> Self {
        // The clipboard thread ends when `jobs` is dropped with the bridge.
        let (jobs, queue) = mpsc::channel();
        let for_clipboard = events.clone();
        spawn("lanbridge-clipboard", move || clipboard_thread(queue, for_clipboard));
        Bridge {
            net,
            events,
            capture: None,
            capture_failed: None,
            injector: Injector::new(),
            link: None,
            mode: Mode::Idle,
            clip: Clip { seen: 0, synced: None, checked: None, next_id: 0, incoming: None, jobs, pending: 0 },
            last_error: None,
            unconfirmed: None,
            notice: None,
            perms: permissions::check(),
            perms_checked: None,
            capture_broken: false,
        }
    }

    fn run(mut self, queue: mpsc::Receiver<Event>) {
        loop {
            // The hooks give input back by themselves if this stops.
            if let Some(capture) = &self.capture {
                capture.heartbeat();
            }
            let wait = if self.mode == Mode::Idle { CLIPBOARD_EVERY } else { WATCH_EVERY };
            let first = match queue.recv_timeout(wait) {
                Ok(event) => Some(event),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            // Take everything that is waiting, so a burst of pointer motion
            // becomes one message instead of a backlog.
            let mut batch: Vec<Event> = first.into_iter().chain(queue.try_iter()).collect();
            merge_motion(&mut batch);
            let mut stop = false;
            for event in batch {
                match event {
                    Event::Capture(event) => self.on_capture(event),
                    Event::Peer(from, message) => self.on_peer(&from, message),
                    Event::State(snapshot) => self.on_state(&snapshot),
                    Event::Clipboard(done) => self.on_clipboard(done),
                    Event::Stop => stop = true,
                }
            }
            if stop {
                break;
            }
            self.housekeeping();
        }
        self.end_mode(true);
        // Dropping the capture removes every hook and hotkey.
        self.capture = None;
    }

    fn send(&self, message: Message) {
        if let Some(link) = &self.link {
            self.net.send(&link.id, message);
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        trace(|| format!("mode {:?} -> {mode:?}", self.mode));
        self.mode = mode;
        if mode != Mode::Controlling {
            self.unconfirmed = None;
        }
        if let Some(link) = &self.link {
            self.net.set_activity(
                &link.id,
                match mode {
                    Mode::Idle => "idle",
                    Mode::Controlling => "controlling",
                    Mode::Controlled => "controlled",
                },
            );
        }
    }

    /// Brings input back to where it belongs. `tell_peer` is false when the
    /// peer already knows (it asked) or is gone.
    fn end_mode(&mut self, tell_peer: bool) {
        match self.mode {
            Mode::Idle => return,
            Mode::Controlling => {
                if let Some(capture) = &self.capture {
                    capture.release(None);
                }
                if tell_peer {
                    self.send(Message::Leave);
                }
            }
            Mode::Controlled => self.injector.release_all(),
        }
        self.set_mode(Mode::Idle);
    }

    fn on_state(&mut self, snapshot: &Snapshot) {
        let link = snapshot.peers.iter().find(|p| p.paired && p.status == "connected").map(|p| Link {
            id: p.id.clone(),
            local_controls: p.local_controls,
            peer_edge: Edge::parse(p.peer_edge).unwrap_or(Edge::Right),
        });
        if link == self.link {
            return;
        }
        // Whatever was going on belonged to the old arrangement. If the peer
        // is still the same one it is told; if it is gone, sending is a no-op.
        self.end_mode(true);
        let connected_now = link.is_some() && self.link.as_ref().map(|l| &l.id) != link.as_ref().map(|l| &l.id);
        self.link = link;
        self.notice = None;
        self.capture_broken = false;
        if connected_now {
            // Only what is copied from now on is shared, not whatever
            // happened to be on the clipboard when the machines met.
            self.clip.seen = clipboard::change_count();
            self.clip.incoming = None;
        }
        self.arm();
    }

    /// Makes the hooks match the current link: watching the shared edge if
    /// this machine is the controller, nothing at all otherwise.
    fn arm(&mut self) {
        // On a Mac, watching the keyboard and mouse without both
        // permissions half works at best, so it is not attempted.
        let allowed = (!self.perms.required || (self.perms.accessibility && self.perms.input_monitoring)) && !self.capture_broken;
        if !allowed && self.capture.is_some() {
            self.end_mode(true);
            // Dropping it removes the hooks altogether.
            self.capture = None;
        }
        let watch = self.link.as_ref().filter(|l| l.local_controls && allowed).map(|l| l.peer_edge);
        if watch.is_some() && self.capture.is_none() {
            let events = Mutex::new(self.events.clone());
            match Capture::start(move |event| {
                let _ = events.lock().unwrap().send(Event::Capture(event));
            }) {
                Ok(capture) => {
                    self.capture = Some(capture);
                    self.capture_failed = None;
                }
                Err(_) => self.capture_failed = Some(Instant::now()),
            }
        }
        if let Some(capture) = &self.capture {
            capture.watch(watch);
        }
        self.report_problems();
    }

    /// Tells the UI why input sharing cannot work here, if it cannot.
    fn report_problems(&mut self) {
        let perms = permissions::check();
        self.perms = perms;
        let error = if self.link.is_none() {
            None
        } else if self.capture_broken {
            Some("macOS kept switching off LanBridge's watch on the keyboard and mouse, so LanBridge has stopped watching them. Quit LanBridge and open it again to retry.".to_string())
        } else if perms.required && !perms.accessibility {
            Some("macOS has not granted LanBridge the Accessibility permission, so it cannot share the keyboard and mouse.".to_string())
        } else if perms.required && !perms.input_monitoring && self.link.as_ref().is_some_and(|l| l.local_controls) {
            Some("macOS has not granted LanBridge the Input Monitoring permission, so it cannot send this Mac's keyboard to the other machine.".to_string())
        } else if self.capture_failed.is_some() {
            Some("LanBridge could not start watching the keyboard and mouse on this machine.".to_string())
        } else {
            self.notice.clone()
        };
        if error != self.last_error {
            self.last_error = error.clone();
            self.net.set_input_error(error);
        }
    }

    fn housekeeping(&mut self) {
        // The other machine never said it was replaying what is being sent.
        if self.mode == Mode::Controlling && self.unconfirmed.is_some_and(|since| since.elapsed() >= CONFIRM_WITHIN) {
            self.notice = Some(
                "The other machine did not confirm it had taken the keyboard and mouse, so they stayed here. Check that both machines run the same build."
                    .to_string(),
            );
            self.end_mode(true);
            self.report_problems();
        }
        // Someone is using the mouse of the machine being controlled. The
        // machine being sat at comes first.
        if self.mode == Mode::Controlled && self.injector.moved_locally() {
            let pos = self.injector.level_with_home();
            self.send(Message::Return { pos });
            self.end_mode(false);
        }
        if self.capture.as_ref().is_some_and(Capture::is_broken) {
            self.capture_broken = true;
            self.arm();
        }
        if self.perms_checked.is_none_or(|at| at.elapsed() >= PERMISSIONS_EVERY) {
            self.perms_checked = Some(Instant::now());
            let perms = permissions::check();
            if perms != self.perms {
                // A permission was granted or taken away.
                self.perms = perms;
                self.capture_broken = false;
                self.arm();
            }
        }
        if self.capture_failed.is_some_and(|at| at.elapsed() >= RETRY_EVERY) {
            self.arm();
        } else if self.last_error.is_some() {
            // A permission may have been granted since.
            self.report_problems();
        }
        self.share_clipboard();
    }

    /// Whether this machine can replay another machine's input at all.
    fn can_replay(&self) -> bool {
        let perms = permissions::check();
        !perms.required || perms.accessibility
    }

    fn on_capture(&mut self, event: CaptureEvent) {
        let controller = self.link.as_ref().is_some_and(|l| l.local_controls);
        if !matches!(event, CaptureEvent::Input(_)) {
            trace(|| format!("hooks: {event:?} (mode {:?}, controller {controller})", self.mode));
        }
        match event {
            CaptureEvent::Crossed { pos } => {
                if controller && self.mode == Mode::Idle {
                    self.send(Message::Enter { pos, centre: false });
                    self.set_mode(Mode::Controlling);
                    self.unconfirmed = Some(Instant::now());
                } else if let Some(capture) = &self.capture {
                    // Capturing began for an arrangement that no longer holds.
                    capture.release(None);
                }
            }
            CaptureEvent::Input(input) => {
                if self.mode == Mode::Controlling {
                    self.send(match input {
                        InputEvent::MouseMove { dx, dy } => Message::MouseMove { dx, dy },
                        InputEvent::MouseButton { button, down } => Message::MouseButton { button, down },
                        InputEvent::Scroll { dx, dy } => Message::Scroll { dx, dy },
                        InputEvent::Key { usage, down } => Message::Key { usage, down },
                    });
                }
            }
            CaptureEvent::SwitchHotkey => match self.mode {
                Mode::Controlling => self.end_mode(true),
                Mode::Idle if controller => {
                    if let Some(capture) = &self.capture {
                        capture.grab();
                        self.send(Message::Enter { pos: 0, centre: true });
                        self.set_mode(Mode::Controlling);
                        self.unconfirmed = Some(Instant::now());
                    }
                }
                _ => {}
            },
            CaptureEvent::PanicHotkey | CaptureEvent::GaveUp => {
                // The hooks have already let go; this only catches up.
                if self.mode == Mode::Controlling {
                    self.send(Message::Leave);
                    self.set_mode(Mode::Idle);
                }
            }
        }
    }

    fn on_peer(&mut self, from: &str, message: Message) {
        let Some(link) = self.link.clone().filter(|l| l.id == from) else { return };
        match &message {
            Message::Enter { centre, .. } => trace(|| format!("peer: Enter (centre {centre}, mode {:?})", self.mode)),
            Message::Leave | Message::Return { .. } | Message::Entered => {
                trace(|| format!("peer: {} (mode {:?})", format!("{message:?}").split(' ').next().unwrap_or_default(), self.mode))
            }
            _ => {}
        }
        let input = match message {
            Message::Enter { pos, centre } => {
                // Only the machine that is not the controller lets the
                // other one drive it.
                if link.local_controls {
                    return;
                }
                if self.can_replay() {
                    self.injector.enter(link.peer_edge, pos, centre);
                    self.set_mode(Mode::Controlled);
                    self.send(Message::Entered);
                } else {
                    // Nothing sent here would have any effect, so the
                    // controller is told to keep its keyboard and mouse.
                    self.send(Message::Return { pos });
                    self.report_problems();
                }
                return;
            }
            Message::Entered => {
                if self.mode == Mode::Controlling {
                    self.unconfirmed = None;
                    if self.notice.take().is_some() {
                        self.report_problems();
                    }
                }
                return;
            }
            Message::Leave => {
                if self.mode == Mode::Controlled {
                    self.end_mode(false);
                }
                return;
            }
            Message::Return { pos } => {
                if self.mode == Mode::Controlling {
                    // Coming back before the other machine ever confirmed
                    // means it turned control down.
                    let refused = self.unconfirmed.is_some();
                    if let Some(capture) = &self.capture {
                        capture.release(Some(pos));
                    }
                    self.set_mode(Mode::Idle);
                    if refused {
                        self.notice = Some(
                            "The other machine could not take the keyboard and mouse, so they stayed here. If it is a Mac, check that LanBridge has the Accessibility permission there."
                                .to_string(),
                        );
                        self.report_problems();
                    }
                }
                return;
            }
            Message::ClipStart { id, len } | Message::ClipImage { id, len } => {
                let image = matches!(message, Message::ClipImage { .. });
                let (len, limit) = (len as usize, if image { MAX_CLIP_IMAGE } else { MAX_CLIPBOARD });
                self.clip.incoming = (len <= limit).then(|| Incoming { id, len, image, bytes: Vec::with_capacity(len) });
                self.finish_clipboard();
                return;
            }
            Message::ClipChunk { id, data } => {
                if let Some(incoming) = &mut self.clip.incoming {
                    if incoming.id == id && incoming.bytes.len() + data.len() <= incoming.len {
                        incoming.bytes.extend_from_slice(&data);
                    } else {
                        self.clip.incoming = None;
                    }
                }
                self.finish_clipboard();
                return;
            }
            Message::MouseMove { dx, dy } => InputEvent::MouseMove { dx, dy },
            Message::MouseButton { button, down } => InputEvent::MouseButton { button, down },
            Message::Scroll { dx, dy } => InputEvent::Scroll { dx, dy },
            Message::Key { usage, down } => InputEvent::Key { usage, down },
            _ => return,
        };
        if self.mode != Mode::Controlled {
            return;
        }
        if let Some(pos) = self.injector.handle(input) {
            // The pointer was pushed back out through the shared edge.
            self.send(Message::Return { pos });
            self.end_mode(false);
        }
    }

    /// Once everything the peer announced has arrived, hands it to the
    /// clipboard thread to be put on this machine's clipboard.
    fn finish_clipboard(&mut self) {
        if !self.clip.incoming.as_ref().is_some_and(|incoming| incoming.bytes.len() == incoming.len) {
            return;
        }
        let Some(incoming) = self.clip.incoming.take() else { return };
        let content = if incoming.image {
            // Anything else is not given to the system's image code at all.
            if !incoming.bytes.starts_with(&PNG_SIGNATURE) {
                return;
            }
            Content::Image(incoming.bytes)
        } else {
            match String::from_utf8(incoming.bytes) {
                Ok(text) if !text.is_empty() => Content::Text(text),
                _ => return,
            }
        };
        if self.clip.synced == Some(content.fingerprint()) {
            return;
        }
        self.give_clipboard_thread(ClipJob::Write(content));
    }

    fn give_clipboard_thread(&mut self, job: ClipJob) {
        if self.clip.jobs.send(job).is_ok() {
            self.clip.pending += 1;
        }
    }

    /// Asks for the clipboard to be read if something new has been copied.
    fn share_clipboard(&mut self) {
        if self.clip.checked.is_some_and(|at| at.elapsed() < CLIPBOARD_EVERY) {
            return;
        }
        self.clip.checked = Some(Instant::now());
        if self.link.is_none() || self.clip.pending > 0 {
            return;
        }
        let count = clipboard::change_count();
        if count == self.clip.seen {
            return;
        }
        self.clip.seen = count;
        self.give_clipboard_thread(ClipJob::Read);
    }

    fn on_clipboard(&mut self, done: ClipDone) {
        self.clip.pending = self.clip.pending.saturating_sub(1);
        match done {
            ClipDone::Wrote { written, count } => {
                if let Some(fingerprint) = written {
                    self.clip.synced = Some(fingerprint);
                    self.clip.seen = count;
                }
            }
            ClipDone::Read { content, count } => {
                self.clip.seen = count;
                let (Some(content), Some(link)) = (content, &self.link) else { return };
                let fingerprint = content.fingerprint();
                if self.clip.synced == Some(fingerprint) {
                    return;
                }
                self.clip.next_id = self.clip.next_id.wrapping_add(1);
                let id = self.clip.next_id;
                let len = content.bytes().len() as u32;
                let start = match content {
                    Content::Text(_) => Message::ClipStart { id, len },
                    Content::Image(_) => Message::ClipImage { id, len },
                };
                let pieces = content.bytes().chunks(CLIP_CHUNK).map(|piece| Message::ClipChunk { id, data: piece.to_vec() });
                // Sent behind any keyboard and mouse traffic, in order.
                self.net.send_bulk(&link.id, std::iter::once(start).chain(pieces));
                self.clip.synced = Some(fingerprint);
            }
        }
    }
}

/// Adds up runs of pointer motion that arrived together. The total distance
/// is unchanged; only the number of messages drops.
fn merge_motion(batch: &mut Vec<Event>) {
    let mut merged: Vec<Event> = Vec::with_capacity(batch.len());
    for event in batch.drain(..) {
        if let Event::Capture(CaptureEvent::Input(InputEvent::MouseMove { dx, dy })) = event {
            if let Some(Event::Capture(CaptureEvent::Input(InputEvent::MouseMove { dx: px, dy: py }))) = merged.last_mut() {
                if let (Some(x), Some(y)) = (px.checked_add(dx), py.checked_add(dy)) {
                    (*px, *py) = (x, y);
                    continue;
                }
            }
        }
        merged.push(event);
    }
    *batch = merged;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn motion(dx: i16, dy: i16) -> Event {
        Event::Capture(CaptureEvent::Input(InputEvent::MouseMove { dx, dy }))
    }

    fn key(usage: u16) -> Event {
        Event::Capture(CaptureEvent::Input(InputEvent::Key { usage, down: true }))
    }

    fn describe(batch: &[Event]) -> Vec<String> {
        batch
            .iter()
            .map(|e| match e {
                Event::Capture(CaptureEvent::Input(InputEvent::MouseMove { dx, dy })) => format!("move {dx},{dy}"),
                Event::Capture(CaptureEvent::Input(InputEvent::Key { usage, .. })) => format!("key {usage}"),
                _ => "other".into(),
            })
            .collect()
    }

    #[test]
    fn only_a_lone_address_counts_as_a_link() {
        assert!(is_one_link("https://example.com/cat.png"));
        assert!(is_one_link("  file:///Users/me/Desktop/shot.png\n"));
        assert!(!is_one_link("see https://example.com/cat.png"));
        assert!(!is_one_link("https://example.com/a https://example.com/b"));
        assert!(!is_one_link("example.com"));
        assert!(!is_one_link(""));
    }

    #[test]
    fn a_fingerprint_tells_text_from_a_picture_with_the_same_bytes() {
        let text = Content::Text("same".into());
        let image = Content::Image(b"same".to_vec());
        assert!(text.fingerprint() == Content::Text("same".into()).fingerprint());
        assert!(text.fingerprint() != image.fingerprint());
        assert!(text.fingerprint() != Content::Text("samf".into()).fingerprint());
    }

    #[test]
    fn runs_of_motion_are_added_up() {
        let mut batch = vec![motion(1, 2), motion(3, -1), motion(-10, 4)];
        merge_motion(&mut batch);
        assert_eq!(describe(&batch), ["move -6,5"]);
    }

    #[test]
    fn motion_is_never_moved_past_a_key_or_click() {
        let mut batch = vec![motion(1, 1), motion(1, 1), key(4), motion(5, 5), motion(5, 5)];
        merge_motion(&mut batch);
        assert_eq!(describe(&batch), ["move 2,2", "key 4", "move 10,10"]);
    }

    #[test]
    fn motion_too_large_for_one_message_is_left_as_two() {
        let mut batch = vec![motion(i16::MAX, 0), motion(10, 0)];
        merge_motion(&mut batch);
        assert_eq!(describe(&batch), [format!("move {},0", i16::MAX), "move 10,0".to_string()]);
    }
}
