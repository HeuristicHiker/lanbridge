//! Two full network services on one machine, talking over loopback TCP.
//! Discovery is off, so the devices find each other by address.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use lb_net::{Net, NetError, Options, Snapshot};

struct Device {
    net: Net,
    changes: Receiver<Snapshot>,
    dir: PathBuf,
}

impl Device {
    fn start(name: &str) -> Device {
        let mut suffix = [0u8; 8];
        getrandom::fill(&mut suffix).unwrap();
        let dir = std::env::temp_dir().join(format!("lanbridge-test-{name}-{}", u64::from_le_bytes(suffix)));
        Device::start_in(dir)
    }

    fn start_in(dir: PathBuf) -> Device {
        let net = Net::start(Options { dir: dir.clone(), build: "test".into(), discovery: false, on_activate: None, on_message: None }).unwrap();
        let changes = net.subscribe();
        Device { net, changes, dir }
    }

    fn addr(&self) -> String {
        format!("127.0.0.1:{}", self.net.snapshot().port)
    }

    fn code(&self) -> String {
        self.net.snapshot().pairing.expect("pairing is open").code
    }

    /// Waits until the published state satisfies `ready`.
    fn until(&self, what: &str, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let snapshot = self.net.snapshot();
            if ready(&snapshot) {
                return snapshot;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for: {what}\nlast state: {snapshot:#?}");
            // Any change wakes the loop; the state is re-read from the source.
            let _ = self.changes.recv_timeout(left.min(Duration::from_millis(250)));
        }
    }

    fn stop(self) -> PathBuf {
        self.net.shutdown();
        self.dir
    }
}

fn connected(snap: &Snapshot) -> bool {
    snap.peers.len() == 1 && snap.peers[0].status == "connected"
}

fn paired_pair() -> (Device, Device) {
    let a = Device::start("a");
    let b = Device::start("b");
    b.net.start_pairing();
    a.net.pair_with(&b.addr(), &b.code()).unwrap();
    a.until("a connected", connected);
    b.until("b connected", connected);
    (a, b)
}

fn cleanup(devices: impl IntoIterator<Item = Device>) {
    for d in devices {
        let dir = d.stop();
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn pairing_connects_both_devices_and_closes_the_window() {
    let (a, b) = paired_pair();

    let on_a = a.net.snapshot();
    let on_b = b.until("pairing window closed", |s| s.pairing.is_none());
    assert!(on_a.peers[0].paired && on_b.peers[0].paired);
    assert_eq!(on_a.peers[0].fingerprint, on_b.fingerprint);
    assert_eq!(on_b.peers[0].fingerprint, on_a.fingerprint);
    // Exactly one of the two holds the keyboard and mouse.
    assert_ne!(on_a.peers[0].local_controls, on_b.peers[0].local_controls);

    a.until("latency measured", |s| s.peers[0].latency_ms.is_some());
    cleanup([a, b]);
}

#[test]
fn the_controller_toggle_reaches_the_other_device() {
    let (a, b) = paired_pair();
    let peer_on_a = a.net.snapshot().peers[0].id.clone();
    let peer_on_b = b.net.snapshot().peers[0].id.clone();

    for a_controls in [true, false, true] {
        a.net.set_role(&peer_on_a, a_controls);
        b.until("toggle from a seen on b", |s| s.peers[0].local_controls != a_controls);
    }
    // And from the other side.
    b.net.set_role(&peer_on_b, true);
    a.until("toggle from b seen on a", |s| !s.peers[0].local_controls);

    cleanup([a, b]);
}

#[test]
fn a_wrong_code_pairs_nothing_and_replaces_the_code() {
    let a = Device::start("a");
    let b = Device::start("b");
    b.net.start_pairing();
    let shown = b.code();
    let wrong = if shown == "000000" { "000001" } else { "000000" };

    let result = a.net.pair_with(&b.addr(), wrong);
    assert!(matches!(result, Err(NetError::PairingRejected)), "{result:?}");
    assert!(a.net.snapshot().peers.is_empty());

    let after = b.until("new code shown", |s| s.pairing.as_ref().is_some_and(|p| p.code != shown));
    assert!(after.peers.is_empty());
    assert!(after.pairing_notice.is_some());

    // The old code no longer works; the new one does.
    assert!(a.net.pair_with(&b.addr(), &shown).is_err());
    let fresh = b.until("code replaced again", |s| s.pairing.as_ref().is_some_and(|p| p.code != after.pairing.as_ref().unwrap().code));
    a.net.pair_with(&b.addr(), &fresh.pairing.unwrap().code).unwrap();
    a.until("connected with the new code", connected);

    cleanup([a, b]);
}

#[test]
fn pairing_closes_after_repeated_wrong_codes() {
    let a = Device::start("a");
    let b = Device::start("b");
    b.net.start_pairing();
    for _ in 0..5 {
        let shown = b.code();
        let wrong = if shown == "000000" { "000001" } else { "000000" };
        assert!(a.net.pair_with(&b.addr(), wrong).is_err());
        b.until("attempt counted", |s| s.pairing.as_ref().is_none_or(|p| p.code != shown));
    }
    assert!(b.net.snapshot().pairing.is_none());
    cleanup([a, b]);
}

#[test]
fn a_device_that_is_not_pairing_ignores_pair_requests() {
    let a = Device::start("a");
    let b = Device::start("b");
    let result = a.net.pair_with(&b.addr(), "123456");
    assert!(matches!(result, Err(NetError::PairingRejected)), "{result:?}");
    assert!(b.net.snapshot().peers.is_empty());
    cleanup([a, b]);
}

#[test]
fn paired_devices_reconnect_after_a_restart_without_pairing_again() {
    let (a, b) = paired_pair();
    let b_addr = b.addr();

    let b_dir = b.stop();
    a.until("a notices b left", |s| s.peers[0].status != "connected");

    let b = Device::start_in(b_dir);
    assert_eq!(b.addr(), b_addr, "the listening port is kept across restarts");
    a.until("a reconnected", connected);
    b.until("b reconnected", connected);

    cleanup([a, b]);
}

fn remembered(snap: &Snapshot) -> bool {
    snap.peers.len() == 1 && snap.peers[0].paired && !snap.peers[0].linked && snap.peers[0].status != "connected"
}

#[test]
fn unpairing_on_one_device_unpairs_both_and_both_remember() {
    let (a, b) = paired_pair();
    let b_on_a = a.net.snapshot().peers[0].id.clone();
    let a_on_b = b.net.snapshot().peers[0].id.clone();

    // No confirmation, no waiting: one call, and both sides let go.
    b.net.unpair(&a_on_b);
    assert!(remembered(&b.net.snapshot()), "the device that unpaired is unpaired at once");
    a.until("a unpairs too", remembered);

    // Neither tries to come back by itself.
    std::thread::sleep(Duration::from_millis(2500));
    assert!(remembered(&a.net.snapshot()) && remembered(&b.net.snapshot()));

    // Either side can pair again with one call and no code, here the one
    // that did not unpair. (With discovery off in these tests, `a` is the
    // one that knows the other's address.)
    assert!(a.net.pair_again(&b_on_a));
    let on_a = a.until("a is paired again", connected);
    let on_b = b.until("b is paired again", connected);
    assert!(on_a.peers[0].linked && on_b.peers[0].linked);
    assert!(!b.net.pair_again("not a device"));

    // And unpairing from the other side works the same.
    a.net.unpair(&b_on_a);
    b.until("b unpairs when a does", remembered);
    assert!(remembered(&a.net.snapshot()));

    cleanup([a, b]);
}

#[test]
fn unpairing_everything_tells_the_other_device_before_returning() {
    let (a, b) = paired_pair();
    assert_eq!(a.net.unpair_all(), 1);
    // The app quits straight after this call, so the other device must
    // already have been told by the time it returns.
    assert!(remembered(&a.net.snapshot()));
    assert!(remembered(&b.net.snapshot()), "b was told before the call returned");
    assert_eq!(a.net.unpair_all(), 0, "nothing left to unpair");
    cleanup([a, b]);
}

#[test]
fn a_device_unpaired_while_away_finds_out_when_it_returns() {
    let (a, b) = paired_pair();
    let a_on_b = b.net.snapshot().peers[0].id.clone();

    // `a` is closed, so it cannot be told.
    let a_dir = a.stop();
    b.until("b notices a is gone", |s| s.peers[0].status != "connected");
    b.net.unpair(&a_on_b);

    // `a` comes back still believing it is paired, and dials.
    let a = Device::start_in(a_dir);
    a.until("a learns it was unpaired", remembered);
    assert!(remembered(&b.net.snapshot()), "and b did not let it back in");

    // The settings on disk agree, so it stays that way after a restart.
    let a_dir = a.stop();
    let a = Device::start_in(a_dir);
    assert!(remembered(&a.net.snapshot()));

    cleanup([a, b]);
}

#[test]
fn a_forgotten_device_needs_a_code_again() {
    let (a, b) = paired_pair();
    let a_on_b = b.net.snapshot().peers[0].id.clone();
    let b_on_a = a.net.snapshot().peers[0].id.clone();

    // `b` forgets `a` altogether. `a` is told to unpair, so it stops trying,
    // but it still remembers `b`.
    b.net.forget(&a_on_b);
    assert!(b.net.snapshot().peers.is_empty());
    a.until("a unpairs", remembered);

    // Pairing again from `a` without a code is turned down, and says so.
    assert!(a.net.pair_again(&b_on_a));
    let on_a = a.until("a sees the refusal", |s| s.peers[0].error.is_some());
    assert_ne!(on_a.peers[0].status, "connected");
    assert!(b.net.snapshot().peers.is_empty());

    // With a code it works as it did the first time.
    b.net.start_pairing();
    a.net.pair_with(&b.addr(), &b.code()).unwrap();
    a.until("a connected", connected);
    b.until("b connected", connected);

    cleanup([a, b]);
}

#[test]
fn a_typed_address_connects_an_already_paired_device() {
    let (a, b) = paired_pair();
    let a_addr = a.addr();

    // `b` learned of `a` from an incoming connection, so it has no address
    // on file for it. After `a` restarts on the same port, only a typed
    // address lets `b` dial; make sure that path works too.
    let a_dir = a.stop();
    b.until("b notices a left", |s| s.peers[0].status != "connected");
    let a = Device::start_in(a_dir);
    // `a` has `b`'s address and may get there first; either way both end connected.
    let _ = b.net.connect_to(&a_addr);
    a.until("a connected", connected);
    b.until("b connected", connected);

    assert!(b.net.connect_to("not an address").is_err());
    cleanup([a, b]);
}

#[test]
fn settings_survive_a_restart() {
    let (a, b) = paired_pair();
    let before = a.net.snapshot();
    let a_dir = a.stop();
    let a = Device::start_in(a_dir);
    let after = a.net.snapshot();
    assert_eq!(after.fingerprint, before.fingerprint, "the device key is kept");
    assert_eq!(after.port, before.port);
    assert_eq!(after.peers.len(), 1);
    assert_eq!(after.peers[0].id, before.peers[0].id);
    assert_eq!(after.peers[0].local_controls, before.peers[0].local_controls);
    cleanup([a, b]);
}

#[test]
fn a_second_launch_asks_the_running_copy_to_show_itself() {
    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).unwrap();
    let dir = std::env::temp_dir().join(format!("lanbridge-test-lock-{}", u64::from_le_bytes(suffix)));

    let lock = lb_net::InstanceLock::acquire(&dir).unwrap();
    assert!(lock.is_some(), "the first launch gets the lock");
    assert!(lb_net::InstanceLock::acquire(&dir).unwrap().is_none(), "a second launch does not");

    let (activated, was_activated) = std::sync::mpsc::channel();
    let net = Net::start(Options {
        dir: dir.clone(),
        build: "test".into(),
        discovery: false,
        on_activate: Some(Box::new(move || activated.send(()).unwrap())),
        on_message: None,
    })
    .unwrap();
    assert!(lb_net::activate_running(&dir));
    was_activated.recv_timeout(Duration::from_secs(5)).expect("the running copy was asked to show itself");

    net.shutdown();
    drop(lock);
    assert!(lb_net::InstanceLock::acquire(&dir).unwrap().is_some(), "the lock is free once the first copy is gone");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_screen_arrangement_is_mirrored_on_the_other_device() {
    use lb_proto::Edge;
    let (a, b) = paired_pair();
    let peer_on_a = a.net.snapshot().peers[0].id.clone();
    let peer_on_b = b.net.snapshot().peers[0].id.clone();

    // They start out side by side, each on the opposite side of the other.
    let sides = [a.net.snapshot().peers[0].peer_edge, b.net.snapshot().peers[0].peer_edge];
    assert!(sides == ["right", "left"] || sides == ["left", "right"], "{sides:?}");

    a.net.set_layout(&peer_on_a, Edge::Top);
    b.until("b sees a below it", |s| s.peers[0].peer_edge == "bottom");
    b.net.set_layout(&peer_on_b, Edge::Right);
    a.until("a sees b to its left", |s| s.peers[0].peer_edge == "left");

    cleanup([a, b]);
}

#[test]
fn input_messages_reach_the_other_device_in_order() {
    use lb_proto::Message;
    let dir = |name: &str| {
        let mut suffix = [0u8; 8];
        getrandom::fill(&mut suffix).unwrap();
        std::env::temp_dir().join(format!("lanbridge-test-{name}-{}", u64::from_le_bytes(suffix)))
    };
    let (received, inbox) = std::sync::mpsc::channel();
    let a = Device::start("a");
    let b_dir = dir("b");
    let b_net = Net::start(Options {
        dir: b_dir.clone(),
        build: "test".into(),
        discovery: false,
        on_activate: None,
        on_message: Some(Box::new(move |_from, message| received.send(message).unwrap())),
    })
    .unwrap();
    let b = Device { changes: b_net.subscribe(), net: b_net, dir: b_dir };

    b.net.start_pairing();
    a.net.pair_with(&b.addr(), &b.code()).unwrap();
    let on_a = a.until("a connected", connected);
    b.until("b connected", connected);
    let b_id = on_a.peers[0].id.clone();

    assert!(!a.net.send("not a peer", Message::Leave));
    let sent = vec![
        Message::Enter { pos: 1234, centre: false },
        Message::MouseMove { dx: 5, dy: -3 },
        Message::Key { usage: 4, down: true },
        Message::Key { usage: 4, down: false },
        Message::Leave,
    ];
    for message in &sent {
        assert!(a.net.send(&b_id, message.clone()));
    }
    let got: Vec<Message> = (0..sent.len()).map(|_| inbox.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
    assert_eq!(got, sent);

    a.net.set_activity(&b_id, "controlling");
    assert_eq!(a.net.snapshot().peers[0].activity, "controlling");
    cleanup([a, b]);
}

#[test]
fn bulk_messages_arrive_in_order_and_let_input_overtake_them() {
    use lb_proto::{Message, CLIP_CHUNK};
    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).unwrap();
    let b_dir = std::env::temp_dir().join(format!("lanbridge-test-b-{}", u64::from_le_bytes(suffix)));
    let (received, inbox) = std::sync::mpsc::channel();
    let a = Device::start("a");
    let b_net = Net::start(Options {
        dir: b_dir.clone(),
        build: "test".into(),
        discovery: false,
        on_activate: None,
        on_message: Some(Box::new(move |_from, message| received.send(message).unwrap())),
    })
    .unwrap();
    let b = Device { changes: b_net.subscribe(), net: b_net, dir: b_dir };

    b.net.start_pairing();
    a.net.pair_with(&b.addr(), &b.code()).unwrap();
    let on_a = a.until("a connected", connected);
    b.until("b connected", connected);
    let b_id = on_a.peers[0].id.clone();

    // As much as the largest clipboard image, each piece different.
    const PIECES: usize = 1024;
    let piece = |n: usize| Message::ClipChunk { id: 7, data: vec![n as u8; CLIP_CHUNK] };
    assert!(!a.net.send_bulk("not a peer", [Message::Leave]));
    assert!(a.net.send_bulk(&b_id, std::iter::once(Message::ClipImage { id: 7, len: (PIECES * CLIP_CHUNK) as u32 }).chain((0..PIECES).map(piece))));
    // A key pressed just after the transfer was queued.
    let key = Message::Key { usage: 4, down: true };
    assert!(a.net.send(&b_id, key.clone()));

    let got: Vec<Message> = (0..PIECES + 2).map(|_| inbox.recv_timeout(Duration::from_secs(20)).unwrap()).collect();
    let key_at = got.iter().position(|m| *m == key).expect("the key arrives");
    assert!(key_at < PIECES / 2, "the key waited behind {key_at} of {PIECES} pieces");
    let bulk: Vec<&Message> = got.iter().filter(|m| **m != key).collect();
    assert_eq!(*bulk[0], Message::ClipImage { id: 7, len: (PIECES * CLIP_CHUNK) as u32 });
    for (n, message) in bulk[1..].iter().enumerate() {
        assert!(**message == piece(n), "piece {n} is out of place");
    }

    // The connection came through it.
    assert!(connected(&a.net.snapshot()) && connected(&b.net.snapshot()));
    cleanup([a, b]);
}

#[test]
fn a_second_launch_can_ask_the_running_copy_to_quit() {
    let a = Device::start("a");
    // Nothing happens until the app says what quitting means.
    assert!(lb_net::quit_running(&a.dir));
    let (asked, requests) = std::sync::mpsc::channel();
    a.net.on_quit_request(Box::new(move || asked.send(()).unwrap()));
    assert!(lb_net::quit_running(&a.dir));
    requests.recv_timeout(Duration::from_secs(5)).expect("the running copy is asked to quit");
    assert!(requests.try_recv().is_err(), "the request made before the app was ready was dropped");
    cleanup([a]);
}
