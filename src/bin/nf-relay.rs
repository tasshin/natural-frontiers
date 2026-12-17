//! Lightweight zero-dependency room-code relay server for Natural Frontiers.
//!
//! Usage:
//!   cargo run --release --bin nf-relay -- [bind_addr]
//!   (defaults to `0.0.0.0:7878`)

use natural_frontiers::net::transport::{run_relay_server, DEFAULT_RELAY_PORT};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn main() {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| format!("0.0.0.0:{DEFAULT_RELAY_PORT}"));
    let listener = TcpListener::bind(&addr).unwrap_or_else(|e| {
        eprintln!("nf-relay: failed to bind {addr}: {e}");
        std::process::exit(1);
    });
    println!("nf-relay listening on {addr}");
    let stop = Arc::new(AtomicBool::new(false));
    run_relay_server(listener, stop);
}
