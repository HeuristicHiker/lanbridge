//! A headless lanbridge device for testing the network layer without the UI.
//!
//! It runs the same service as the app (listening, mDNS discovery, pairing,
//! sessions) and prints every state change as one JSON line.
//!
//! ```text
//! probe --dir <settings folder> [--seconds N] [--show-code <file>] [--pair-from <file>]
//! ```
//!
//! `--show-code` opens pairing and writes the current code to a file;
//! `--pair-from` pairs with the first unpaired device discovered, using the
//! code in that file. Run one of each on the same LAN (or the same machine)
//! to exercise discovery and pairing end to end.

use std::path::PathBuf;
use std::time::Duration;

use lb_net::{Net, Options};

#[tokio::main]
async fn main() {
    let mut dir = None;
    let mut seconds = 20u64;
    let mut show_code = None;
    let mut pair_from = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| panic!("{arg} needs a value"));
        match arg.as_str() {
            "--dir" => dir = Some(PathBuf::from(value())),
            "--seconds" => seconds = value().parse().expect("--seconds takes a number"),
            "--show-code" => show_code = Some(PathBuf::from(value())),
            "--pair-from" => pair_from = Some(PathBuf::from(value())),
            other => panic!("unknown argument {other}"),
        }
    }
    let dir = dir.expect("--dir is required");

    let net = Net::start(Options { dir, build: "probe".into(), discovery: true })
        .await
        .expect("network service starts");
    if show_code.is_some() {
        net.start_pairing();
    }

    let mut changes = net.subscribe();
    let deadline = tokio::time::sleep(Duration::from_secs(seconds));
    tokio::pin!(deadline);
    let mut tried_pairing = false;
    loop {
        let snapshot = changes.borrow_and_update().clone();
        println!("{}", serde_json::to_string(&snapshot).unwrap());

        if let (Some(file), Some(pairing)) = (&show_code, &snapshot.pairing) {
            std::fs::write(file, &pairing.code).expect("code file is writable");
        }
        if let (Some(file), false) = (&pair_from, tried_pairing) {
            if let Some(peer) = snapshot.peers.iter().find(|p| !p.paired) {
                if let Ok(code) = std::fs::read_to_string(file) {
                    tried_pairing = true;
                    let result = net.pair_with(&peer.id, code.trim()).await;
                    eprintln!("pair with {}: {result:?}", peer.name);
                }
            }
        }

        tokio::select! {
            changed = changes.changed() => if changed.is_err() { break },
            _ = &mut deadline => break,
        }
    }
    net.shutdown().await;
}
