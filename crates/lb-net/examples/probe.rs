//! A headless lanbridge device for testing the network layer without the UI.
//!
//! It runs the same service as the app (listening, discovery, pairing,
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
use std::time::{Duration, Instant};

use lb_net::{Net, Options};

fn main() {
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

    let net = Net::start(Options { dir, build: "probe".into(), discovery: true, on_activate: None, on_message: None }).expect("network service starts");
    let changes = net.subscribe();
    if show_code.is_some() {
        net.start_pairing();
    }

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut tried_pairing = false;
    let mut snapshot = net.snapshot();
    loop {
        println!("{}", snapshot.to_json());

        if let (Some(file), Some(pairing)) = (&show_code, &snapshot.pairing) {
            std::fs::write(file, &pairing.code).expect("code file is writable");
        }
        if let (Some(file), false) = (&pair_from, tried_pairing) {
            if let Some(peer) = snapshot.peers.iter().find(|p| !p.paired) {
                if let Ok(code) = std::fs::read_to_string(file) {
                    tried_pairing = true;
                    let result = net.pair_with(&peer.id, code.trim());
                    eprintln!("pair with {}: {result:?}", peer.name);
                }
            }
        }

        match changes.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(next) => snapshot = next,
            Err(_) => break,
        }
    }
    net.shutdown();
}
