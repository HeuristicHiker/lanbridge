//! lanbridge without its window, for testing input sharing from a terminal.
//!
//! It is the whole app minus the UI: discovery, pairing, sessions, input
//! capture and injection, clipboard. Every state change is printed as one
//! JSON line.
//!
//! ```text
//! headless --dir <settings folder> [--seconds N]
//!          [--show-code <file>] [--pair-from <file> [--pair-with <address:port>]]
//!          [--control yes|no] [--peer-edge left|right|top|bottom]
//! ```
//!
//! `--show-code` opens pairing and writes the code to a file; `--pair-from`
//! pairs using the code in that file, with the device at `--pair-with` or
//! else the first unpaired device found.
//! `--control` and `--peer-edge` are applied once a peer is connected: which
//! machine's keyboard and mouse are in use, and which side of this screen
//! the peer sits on.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use lb_core::Core;
use lb_proto::Edge;

fn main() {
    let mut dir = None;
    let mut seconds = 60u64;
    let mut show_code = None;
    let mut pair_from = None;
    let mut pair_with = None;
    let mut control = None;
    let mut peer_edge = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| panic!("{arg} needs a value"));
        match arg.as_str() {
            "--dir" => dir = Some(PathBuf::from(value())),
            "--seconds" => seconds = value().parse().expect("--seconds takes a number"),
            "--show-code" => show_code = Some(PathBuf::from(value())),
            "--pair-from" => pair_from = Some(PathBuf::from(value())),
            "--pair-with" => pair_with = Some(value()),
            "--control" => control = Some(value() == "yes"),
            "--peer-edge" => peer_edge = Some(Edge::parse(&value()).expect("left, right, top or bottom")),
            other => panic!("unknown argument {other}"),
        }
    }
    let dir = dir.expect("--dir is required");

    let core = Core::start(dir, "headless".into(), None).expect("lanbridge starts");
    let net = core.net().clone();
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
            let target = pair_with.clone().or_else(|| snapshot.peers.iter().find(|p| !p.paired).map(|p| p.id.clone()));
            if let (Some(target), Ok(code)) = (target, std::fs::read_to_string(file)) {
                tried_pairing = true;
                let result = net.pair_with(&target, code.trim());
                eprintln!("pair with {target}: {result:?}");
            }
        }
        if let Some(peer) = snapshot.peers.iter().find(|p| p.status == "connected") {
            if let Some(control) = control.take() {
                net.set_role(&peer.id, control);
            }
            if let Some(edge) = peer_edge.take() {
                net.set_layout(&peer.id, edge);
            }
        }

        match changes.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(next) => snapshot = next,
            Err(_) => break,
        }
    }
    core.shutdown();
}
