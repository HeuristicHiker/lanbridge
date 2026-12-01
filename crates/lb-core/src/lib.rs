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
//! * On both, copied text is sent to the other machine's clipboard.
//!
//! Everything runs on one thread fed by a single queue, so there is exactly
//! one place where the state can change.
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
use lb_proto::{Edge, Message, CLIP_CHUNK, MAX_CLIPBOARD};

/// How often the clipboard is checked for something new.
const CLIPBOARD_EVERY: Duration = Duration::from_millis(400);
/// How often a failed attempt to start capturing is retried, for example
/// after a permission is granted.
const RETRY_EVERY: Duration = Duration::from_secs(2);

pub struct Core {
    net: Net,
    events: mpsc::Sender<Event>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

enum Event {
    Capture(CaptureEvent),
    Peer(String, Message),
    State(Snapshot),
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
}

#[derive(Default)]
struct Clip {
    /// The clipboard's change counter when it was last looked at.
    seen: u64,
    /// The text most recently sent or received, so a clipboard this side
    /// just filled from the peer is not sent straight back.
    synced: Option<String>,
    checked: Option<Instant>,
    next_id: u32,
    /// Text arriving in pieces: id, expected length, bytes so far.
    incoming: Option<(u32, usize, Vec<u8>)>,
}

impl Bridge {
    fn new(net: Net, events: mpsc::Sender<Event>) -> Self {
        Bridge {
            net,
            events,
            capture: None,
            capture_failed: None,
            injector: Injector::new(),
            link: None,
            mode: Mode::Idle,
            clip: Clip::default(),
            last_error: None,
        }
    }

    fn run(mut self, queue: mpsc::Receiver<Event>) {
        loop {
            let first = match queue.recv_timeout(CLIPBOARD_EVERY) {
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
        self.mode = mode;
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
        let watch = self.link.as_ref().filter(|l| l.local_controls).map(|l| l.peer_edge);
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
        let error = if self.link.is_none() {
            None
        } else if perms.required && !perms.accessibility {
            Some("macOS has not granted LanBridge the Accessibility permission, so it cannot share the keyboard and mouse.".to_string())
        } else if perms.required && !perms.input_monitoring && self.link.as_ref().is_some_and(|l| l.local_controls) {
            Some("macOS has not granted LanBridge the Input Monitoring permission, so it cannot send this Mac's keyboard to the other machine.".to_string())
        } else if self.capture_failed.is_some() {
            Some("LanBridge could not start watching the keyboard and mouse on this machine.".to_string())
        } else {
            None
        };
        if error != self.last_error {
            self.last_error = error.clone();
            self.net.set_input_error(error);
        }
    }

    fn housekeeping(&mut self) {
        if self.capture_failed.is_some_and(|at| at.elapsed() >= RETRY_EVERY) {
            self.arm();
        } else if self.last_error.is_some() {
            // A permission may have been granted since.
            self.report_problems();
        }
        self.share_clipboard();
    }

    fn on_capture(&mut self, event: CaptureEvent) {
        let controller = self.link.as_ref().is_some_and(|l| l.local_controls);
        match event {
            CaptureEvent::Crossed { pos } => {
                if controller && self.mode == Mode::Idle {
                    self.send(Message::Enter { pos, centre: false });
                    self.set_mode(Mode::Controlling);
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
                    }
                }
                _ => {}
            },
            CaptureEvent::PanicHotkey => {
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
        let input = match message {
            Message::Enter { pos, centre } => {
                // Only the machine that is not the controller lets the
                // other one drive it.
                if !link.local_controls {
                    self.injector.enter(link.peer_edge, pos, centre);
                    self.set_mode(Mode::Controlled);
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
                    if let Some(capture) = &self.capture {
                        capture.release(Some(pos));
                    }
                    self.set_mode(Mode::Idle);
                }
                return;
            }
            Message::ClipStart { id, len } => {
                let len = len as usize;
                self.clip.incoming = (len <= MAX_CLIPBOARD).then(|| (id, len, Vec::with_capacity(len)));
                self.finish_clipboard();
                return;
            }
            Message::ClipChunk { id, data } => {
                if let Some((expected, len, bytes)) = &mut self.clip.incoming {
                    if *expected == id && bytes.len() + data.len() <= *len {
                        bytes.extend_from_slice(&data);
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

    fn finish_clipboard(&mut self) {
        let complete = self.clip.incoming.as_ref().is_some_and(|(_, len, bytes)| bytes.len() == *len);
        if !complete {
            return;
        }
        let Some((_, _, bytes)) = self.clip.incoming.take() else { return };
        let Ok(text) = String::from_utf8(bytes) else { return };
        if text.is_empty() || self.clip.synced.as_deref() == Some(text.as_str()) {
            return;
        }
        if clipboard::write_text(&text) {
            self.clip.synced = Some(text);
            self.clip.seen = clipboard::change_count();
        }
    }

    /// Sends newly copied text to the peer.
    fn share_clipboard(&mut self) {
        if self.clip.checked.is_some_and(|at| at.elapsed() < CLIPBOARD_EVERY) {
            return;
        }
        self.clip.checked = Some(Instant::now());
        if self.link.is_none() {
            return;
        }
        let count = clipboard::change_count();
        if count == self.clip.seen {
            return;
        }
        self.clip.seen = count;
        let Some(text) = clipboard::read_text() else { return };
        if text.is_empty() || text.len() > MAX_CLIPBOARD || self.clip.synced.as_deref() == Some(text.as_str()) {
            return;
        }
        self.clip.next_id = self.clip.next_id.wrapping_add(1);
        let id = self.clip.next_id;
        self.send(Message::ClipStart { id, len: text.len() as u32 });
        for chunk in text.as_bytes().chunks(CLIP_CHUNK) {
            self.send(Message::ClipChunk { id, data: chunk.to_vec() });
        }
        self.clip.synced = Some(text);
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
