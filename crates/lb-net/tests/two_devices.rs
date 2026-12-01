//! Two full network services on one machine, talking over loopback TCP.
//! Discovery is off, so the devices find each other by address.

use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use lb_net::{Net, NetError, Options, Snapshot};

struct Device {
    net: Net,
    dir: PathBuf,
}

impl Device {
    async fn start(name: &str) -> Device {
        let mut suffix = [0u8; 8];
        getrandom::fill(&mut suffix).unwrap();
        let dir = std::env::temp_dir().join(format!("lanbridge-test-{name}-{}", u64::from_le_bytes(suffix)));
        Device::start_in(dir).await
    }

    async fn start_in(dir: PathBuf) -> Device {
        let net = Net::start(Options { dir: dir.clone(), build: "test".into(), discovery: false })
            .await
            .unwrap();
        Device { net, dir }
    }

    fn addr(&self) -> String {
        format!("127.0.0.1:{}", self.net.snapshot().port)
    }

    fn code(&self) -> String {
        self.net.snapshot().pairing.expect("pairing is open").code
    }

    /// Waits until the published state satisfies `ready`.
    async fn until(&self, what: &str, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let mut rx = self.net.subscribe();
        let wait = async {
            loop {
                {
                    let snap = rx.borrow_and_update();
                    if ready(&snap) {
                        return snap.clone();
                    }
                }
                rx.changed().await.unwrap();
            }
        };
        within(what, wait).await
    }

    async fn stop(self) -> PathBuf {
        self.net.shutdown().await;
        self.dir
    }
}

async fn within<T>(what: &str, fut: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), fut)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for: {what}"))
}

fn connected(snap: &Snapshot) -> bool {
    snap.peers.len() == 1 && snap.peers[0].status == "connected"
}

async fn paired_pair() -> (Device, Device) {
    let a = Device::start("a").await;
    let b = Device::start("b").await;
    b.net.start_pairing();
    a.net.pair_with(&b.addr(), &b.code()).await.unwrap();
    a.until("a connected", connected).await;
    b.until("b connected", connected).await;
    (a, b)
}

async fn cleanup(devices: impl IntoIterator<Item = Device>) {
    for d in devices {
        let dir = d.stop().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_connects_both_devices_and_closes_the_window() {
    let (a, b) = paired_pair().await;

    let on_a = a.net.snapshot();
    let on_b = b.until("pairing window closed", |s| s.pairing.is_none()).await;
    assert!(on_a.peers[0].paired && on_b.peers[0].paired);
    assert_eq!(on_a.peers[0].fingerprint, on_b.fingerprint);
    assert_eq!(on_b.peers[0].fingerprint, on_a.fingerprint);
    // Exactly one of the two holds the keyboard and mouse.
    assert_ne!(on_a.peers[0].local_controls, on_b.peers[0].local_controls);

    a.until("latency measured", |s| s.peers[0].latency_ms.is_some()).await;
    cleanup([a, b]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_controller_toggle_reaches_the_other_device() {
    let (a, b) = paired_pair().await;
    let peer_on_a = a.net.snapshot().peers[0].id.clone();
    let peer_on_b = b.net.snapshot().peers[0].id.clone();

    for a_controls in [true, false, true] {
        a.net.set_role(&peer_on_a, a_controls);
        b.until("toggle from a seen on b", |s| s.peers[0].local_controls != a_controls).await;
    }
    // And from the other side.
    b.net.set_role(&peer_on_b, true);
    a.until("toggle from b seen on a", |s| !s.peers[0].local_controls).await;

    cleanup([a, b]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_code_pairs_nothing_and_replaces_the_code() {
    let a = Device::start("a").await;
    let b = Device::start("b").await;
    b.net.start_pairing();
    let shown = b.code();
    let wrong = if shown == "000000" { "000001" } else { "000000" };

    let result = a.net.pair_with(&b.addr(), wrong).await;
    assert!(matches!(result, Err(NetError::PairingRejected)), "{result:?}");
    assert!(a.net.snapshot().peers.is_empty());

    let after = b.until("new code shown", |s| s.pairing.as_ref().is_some_and(|p| p.code != shown)).await;
    assert!(after.peers.is_empty());
    assert!(after.pairing_notice.is_some());

    // The old code no longer works; the new one does.
    assert!(a.net.pair_with(&b.addr(), &shown).await.is_err());
    a.net.pair_with(&b.addr(), &b.code()).await.unwrap();
    a.until("connected with the new code", connected).await;

    cleanup([a, b]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_closes_after_repeated_wrong_codes() {
    let a = Device::start("a").await;
    let b = Device::start("b").await;
    b.net.start_pairing();
    for _ in 0..5 {
        let shown = b.code();
        let wrong = if shown == "000000" { "000001" } else { "000000" };
        assert!(a.net.pair_with(&b.addr(), wrong).await.is_err());
        b.until("attempt counted", |s| s.pairing.as_ref().is_none_or(|p| p.code != shown)).await;
    }
    assert!(b.net.snapshot().pairing.is_none());
    cleanup([a, b]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_not_pairing_ignores_pair_requests() {
    let a = Device::start("a").await;
    let b = Device::start("b").await;
    let result = a.net.pair_with(&b.addr(), "123456").await;
    assert!(matches!(result, Err(NetError::PairingRejected)), "{result:?}");
    assert!(b.net.snapshot().peers.is_empty());
    cleanup([a, b]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn paired_devices_reconnect_after_a_restart_without_pairing_again() {
    let (a, b) = paired_pair().await;
    let b_addr = b.addr();

    let b_dir = b.stop().await;
    a.until("a notices b left", |s| s.peers[0].status != "connected").await;

    let b = Device::start_in(b_dir).await;
    assert_eq!(b.addr(), b_addr, "the listening port is kept across restarts");
    a.until("a reconnected", connected).await;
    b.until("b reconnected", connected).await;

    cleanup([a, b]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unpaired_device_is_refused_and_told_why() {
    let (a, b) = paired_pair().await;
    let a_on_b = b.net.snapshot().peers[0].id.clone();

    b.net.unpair(&a_on_b);
    assert!(b.net.snapshot().peers.is_empty());

    // `a` still has `b` on file and keeps trying; `b` hangs up on it.
    let on_a = a.until("a sees the refusal", |s| s.peers[0].error.is_some()).await;
    assert_ne!(on_a.peers[0].status, "connected");
    assert!(b.net.snapshot().peers.is_empty());

    cleanup([a, b]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_typed_address_connects_an_already_paired_device() {
    let (a, b) = paired_pair().await;
    let a_addr = a.addr();

    // `b` learned of `a` from an incoming connection, so it has no address
    // on file for it. After `a` restarts on the same port, only a typed
    // address lets `b` dial; make sure that path works too.
    let a_dir = a.stop().await;
    b.until("b notices a left", |s| s.peers[0].status != "connected").await;
    let a = Device::start_in(a_dir).await;
    // `a` has `b`'s address and may get there first; either way both end connected.
    let _ = b.net.connect_to(&a_addr).await;
    a.until("a connected", connected).await;
    b.until("b connected", connected).await;

    assert!(b.net.connect_to("not an address").await.is_err());
    cleanup([a, b]).await;
}
