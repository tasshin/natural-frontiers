//! Non-blocking framed network transport supporting both:
//!
//! 1. **Room-code Relay (`nf-relay`)**: host and clients connect outbound to a
//!    lightweight relay server using a short 6-char room code (e.g. `ALPS-42`),
//!    requiring zero router port forwarding.
//! 2. **Direct TCP (`host:port`)**: direct connection for LAN, localhost, or
//!    Tailscale/VPN tables with no relay hop.
//!
//! All socket I/O runs on dedicated background threads bridged to the `egui`
//! main loop via non-blocking [`std::sync::mpsc`] channels.

use crate::net::protocol::{decode_frame, encode_frame, ClientMsg, ServerMsg, MAX_FRAME_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub type PeerId = u32;

/// Default relay port for `nf-relay`.
pub const DEFAULT_RELAY_PORT: u16 = 7878;
/// Default direct listen port when hosting without a relay.
pub const DEFAULT_DIRECT_PORT: u16 = 7879;

// ---------------------------------------------------------------------------
// Length-prefixed frame I/O
// ---------------------------------------------------------------------------

fn write_blob(stream: &mut TcpStream, payload: &[u8]) -> Result<(), String> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(format!("payload exceeds {MAX_FRAME_BYTES} bytes"));
    }
    let len = (payload.len() as u32).to_le_bytes();
    stream.write_all(&len).map_err(|e| format!("write len: {e}"))?;
    stream.write_all(payload).map_err(|e| format!("write payload: {e}"))?;
    stream.flush().map_err(|e| format!("flush: {e}"))?;
    Ok(())
}

fn read_blob(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).map_err(|e| format!("read len: {e}"))?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(format!("incoming frame length {len} exceeds {MAX_FRAME_BYTES}"));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).map_err(|e| format!("read payload: {e}"))?;
    Ok(buf)
}

// ---------------------------------------------------------------------------
// Relay wire protocol (opaque packet forwarding keyed by room code)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
enum RelayHandshake {
    Host { preferred_code: Option<String> },
    Join { room_code: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum RelayHandshakeReply {
    Hosted { room_code: String },
    Joined { peer_id: PeerId },
    Error(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum RelayFrame {
    PeerConnected(PeerId),
    PeerDisconnected(PeerId),
    Data { peer_id: PeerId, payload: Vec<u8> },
}

fn normalize_room_code(raw: &str) -> String {
    raw.trim().to_ascii_uppercase()
}

fn generate_room_code(existing: &HashMap<String, Arc<Mutex<RelayRoom>>>) -> String {
    const WORDS: &[&str] = &[
        "ALPS", "NILE", "RHINE", "DOVER", "SUEZ", "MALTA", "DANUB", "VOLGA",
        "ELBE", "TAGUS", "LOIRE", "THAME", "TIBER", "BOSPH", "CRIME", "GIBRA",
    ];
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0x5A17_9E37u64, |d| d.as_nanos() as u64);
    for attempt in 0..256u64 {
        seed ^= seed.wrapping_add(attempt * 0x9E37_79B9);
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        let word = WORDS[(seed as usize) % WORDS.len()];
        let num = ((seed >> 16) % 90 + 10) as u32;
        let code = format!("{word}-{num}");
        if !existing.contains_key(&code) {
            return code;
        }
    }
    format!("NF-{:04}", (seed % 10_000) as u32)
}

struct RelayRoom {
    host_tx: Sender<Vec<u8>>,
    clients: HashMap<PeerId, Sender<Vec<u8>>>,
    next_peer: PeerId,
}

/// Run a lightweight multi-room relay server on `listener` until `stop` is set
/// (used by both `src/bin/nf-relay.rs` and automated integration tests).
pub fn run_relay_server(listener: TcpListener, stop: Arc<AtomicBool>) {
    let _ = listener.set_nonblocking(true);
    let rooms: Arc<Mutex<HashMap<String, Arc<Mutex<RelayRoom>>>>> = Arc::new(Mutex::new(HashMap::new()));

    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _addr)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_nodelay(true);
                let rooms_c = Arc::clone(&rooms);
                thread::spawn(move || handle_relay_conn(stream, rooms_c));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn spawn_writer_thread(mut stream: TcpStream, rx: Receiver<Vec<u8>>) {
    thread::spawn(move || {
        while let Ok(blob) = rx.recv() {
            if write_blob(&mut stream, &blob).is_err() {
                break;
            }
        }
        let _ = stream.shutdown(std::net::Shutdown::Both);
    });
}

fn handle_relay_conn(mut stream: TcpStream, rooms: Arc<Mutex<HashMap<String, Arc<Mutex<RelayRoom>>>>>) {
    let Ok(hs_blob) = read_blob(&mut stream) else { return };
    let Ok(hs) = decode_frame::<RelayHandshake>(&hs_blob) else { return };

    match hs {
        RelayHandshake::Host { preferred_code } => {
            let (host_tx, host_rx) = mpsc::channel::<Vec<u8>>();
            let code = {
                let mut map = rooms.lock().unwrap();
                let chosen = preferred_code
                    .map(|c| normalize_room_code(&c))
                    .filter(|c| !c.is_empty() && !map.contains_key(c))
                    .unwrap_or_else(|| generate_room_code(&map));
                let room = Arc::new(Mutex::new(RelayRoom {
                    host_tx: host_tx.clone(),
                    clients: HashMap::new(),
                    next_peer: 1,
                }));
                map.insert(chosen.clone(), room);
                chosen
            };
            let reply = encode_frame(&RelayHandshakeReply::Hosted { room_code: code.clone() }).unwrap();
            if write_blob(&mut stream, &reply).is_err() {
                rooms.lock().unwrap().remove(&code);
                return;
            }
            let Ok(writer_stream) = stream.try_clone() else {
                rooms.lock().unwrap().remove(&code);
                return;
            };
            spawn_writer_thread(writer_stream, host_rx);

            // Forward host frames to target client peers.
            let room_arc = rooms.lock().unwrap().get(&code).cloned();
            let Some(room_arc) = room_arc else { return };
            while let Ok(blob) = read_blob(&mut stream) {
                let Ok(frame) = decode_frame::<RelayFrame>(&blob) else { break };
                if let RelayFrame::Data { peer_id, payload } = frame {
                    let tx = room_arc.lock().unwrap().clients.get(&peer_id).cloned();
                    if let Some(tx) = tx {
                        let _ = tx.send(payload);
                    }
                }
            }
            // Host disconnected: tear down room and drop all client senders.
            rooms.lock().unwrap().remove(&code);
            room_arc.lock().unwrap().clients.clear();
        }
        RelayHandshake::Join { room_code } => {
            let code = normalize_room_code(&room_code);
            let room_arc = rooms.lock().unwrap().get(&code).cloned();
            let Some(room_arc) = room_arc else {
                if let Ok(err) = encode_frame(&RelayHandshakeReply::Error(format!("Room '{code}' not found"))) {
                    let _ = write_blob(&mut stream, &err);
                }
                return;
            };
            let (client_tx, client_rx) = mpsc::channel::<Vec<u8>>();
            let (peer_id, host_tx) = {
                let mut r = room_arc.lock().unwrap();
                let pid = r.next_peer;
                r.next_peer = r.next_peer.wrapping_add(1).max(1);
                r.clients.insert(pid, client_tx);
                (pid, r.host_tx.clone())
            };
            let reply = encode_frame(&RelayHandshakeReply::Joined { peer_id }).unwrap();
            if write_blob(&mut stream, &reply).is_err() {
                room_arc.lock().unwrap().clients.remove(&peer_id);
                return;
            }
            let Ok(writer_stream) = stream.try_clone() else {
                room_arc.lock().unwrap().clients.remove(&peer_id);
                return;
            };
            spawn_writer_thread(writer_stream, client_rx);

            if let Ok(conn_frame) = encode_frame(&RelayFrame::PeerConnected(peer_id)) {
                let _ = host_tx.send(conn_frame);
            }
            while let Ok(payload) = read_blob(&mut stream) {
                if let Ok(wrapped) = encode_frame(&RelayFrame::Data { peer_id, payload }) {
                    if host_tx.send(wrapped).is_err() {
                        break;
                    }
                }
            }
            room_arc.lock().unwrap().clients.remove(&peer_id);
            if let Ok(disc_frame) = encode_frame(&RelayFrame::PeerDisconnected(peer_id)) {
                let _ = host_tx.send(disc_frame);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// HostEndpoint & ClientEndpoint (unified interface over Direct TCP & Relay)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum HostNetEvent {
    PeerConnected(PeerId),
    PeerDisconnected(PeerId),
    Message(PeerId, ClientMsg),
    TransportError(String),
}

#[derive(Debug)]
pub enum ClientNetEvent {
    Message(ServerMsg),
    Disconnected(String),
}

enum HostBackend {
    Direct {
        peers: Arc<Mutex<HashMap<PeerId, Sender<Vec<u8>>>>>,
        stop: Arc<AtomicBool>,
    },
    Relay {
        relay_tx: Sender<Vec<u8>>,
        stop: Arc<AtomicBool>,
    },
}

/// Non-blocking host networking handle owned by `HostSession`.
pub struct HostEndpoint {
    pub join_info: String,
    pub local_addr: Option<SocketAddr>,
    pub room_code: Option<String>,
    rx: Receiver<HostNetEvent>,
    backend: HostBackend,
}

impl HostEndpoint {
    /// Start hosting directly on `bind_addr` (e.g. `"0.0.0.0:7879"` or `"127.0.0.1:0"`).
    pub fn bind_direct(bind_addr: &str) -> Result<Self, String> {
        let listener = TcpListener::bind(bind_addr).map_err(|e| format!("bind {bind_addr}: {e}"))?;
        let local_addr = listener.local_addr().map_err(|e| format!("local_addr: {e}"))?;
        let _ = listener.set_nonblocking(true);

        let (ev_tx, ev_rx) = mpsc::channel::<HostNetEvent>();
        let peers: Arc<Mutex<HashMap<PeerId, Sender<Vec<u8>>>>> = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let peers_c = Arc::clone(&peers);
        let stop_c = Arc::clone(&stop);
        thread::spawn(move || {
            let mut next_peer: PeerId = 1;
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_nodelay(true);
                        let pid = next_peer;
                        next_peer = next_peer.wrapping_add(1).max(1);
                        let (tx, rx) = mpsc::channel::<Vec<u8>>();
                        let Ok(writer_stream) = stream.try_clone() else { continue };
                        spawn_writer_thread(writer_stream, rx);
                        peers_c.lock().unwrap().insert(pid, tx);
                        let _ = ev_tx.send(HostNetEvent::PeerConnected(pid));

                        let ev_tx_c = ev_tx.clone();
                        let peers_r = Arc::clone(&peers_c);
                        let stop_r = Arc::clone(&stop_c);
                        thread::spawn(move || {
                            while !stop_r.load(Ordering::Relaxed) {
                                match read_blob(&mut stream) {
                                    Ok(blob) => match decode_frame::<ClientMsg>(&blob) {
                                        Ok(msg) => {
                                            if ev_tx_c.send(HostNetEvent::Message(pid, msg)).is_err() {
                                                break;
                                            }
                                        }
                                        Err(e) => {
                                            let _ = ev_tx_c.send(HostNetEvent::TransportError(format!(
                                                "peer {pid} decode error: {e}"
                                            )));
                                            break;
                                        }
                                    },
                                    Err(_) => break,
                                }
                            }
                            peers_r.lock().unwrap().remove(&pid);
                            let _ = ev_tx_c.send(HostNetEvent::PeerDisconnected(pid));
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => {
                        thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        });

        Ok(Self {
            join_info: local_addr.to_string(),
            local_addr: Some(local_addr),
            room_code: None,
            rx: ev_rx,
            backend: HostBackend::Direct { peers, stop },
        })
    }

    /// Connect outbound to an `nf-relay` server and claim a room code.
    pub fn connect_relay(relay_addr: &str, preferred_code: Option<String>) -> Result<Self, String> {
        let mut stream = connect_with_timeout(relay_addr, Duration::from_secs(5))?;
        let hs = encode_frame(&RelayHandshake::Host { preferred_code })?;
        write_blob(&mut stream, &hs)?;
        let reply_blob = read_blob(&mut stream)?;
        let reply: RelayHandshakeReply = decode_frame(&reply_blob)?;
        let room_code = match reply {
            RelayHandshakeReply::Hosted { room_code } => room_code,
            RelayHandshakeReply::Error(e) => return Err(e),
            _ => return Err("unexpected relay handshake reply".into()),
        };

        let (ev_tx, ev_rx) = mpsc::channel::<HostNetEvent>();
        let (relay_tx, relay_rx) = mpsc::channel::<Vec<u8>>();
        let stop = Arc::new(AtomicBool::new(false));

        let writer_stream = stream.try_clone().map_err(|e| format!("clone socket: {e}"))?;
        spawn_writer_thread(writer_stream, relay_rx);

        let stop_c = Arc::clone(&stop);
        thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match read_blob(&mut stream) {
                    Ok(blob) => match decode_frame::<RelayFrame>(&blob) {
                        Ok(RelayFrame::PeerConnected(pid)) => {
                            let _ = ev_tx.send(HostNetEvent::PeerConnected(pid));
                        }
                        Ok(RelayFrame::PeerDisconnected(pid)) => {
                            let _ = ev_tx.send(HostNetEvent::PeerDisconnected(pid));
                        }
                        Ok(RelayFrame::Data { peer_id, payload }) => match decode_frame::<ClientMsg>(&payload) {
                            Ok(msg) => {
                                let _ = ev_tx.send(HostNetEvent::Message(peer_id, msg));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(HostNetEvent::TransportError(format!(
                                    "peer {peer_id} decode: {e}"
                                )));
                            }
                        },
                        Err(e) => {
                            let _ = ev_tx.send(HostNetEvent::TransportError(format!("relay frame decode: {e}")));
                            break;
                        }
                    },
                    Err(e) => {
                        let _ = ev_tx.send(HostNetEvent::TransportError(format!("relay disconnected: {e}")));
                        break;
                    }
                }
            }
        });

        Ok(Self {
            join_info: format!("relay://{relay_addr}/{room_code}"),
            local_addr: None,
            room_code: Some(room_code),
            rx: ev_rx,
            backend: HostBackend::Relay { relay_tx, stop },
        })
    }

    pub fn try_recv(&self) -> Option<HostNetEvent> {
        self.rx.try_recv().ok()
    }

    pub fn send(&self, peer_id: PeerId, msg: &ServerMsg) -> Result<(), String> {
        let payload = encode_frame(msg)?;
        match &self.backend {
            HostBackend::Direct { peers, .. } => {
                if let Some(tx) = peers.lock().unwrap().get(&peer_id) {
                    tx.send(payload).map_err(|_| format!("peer {peer_id} channel closed"))
                } else {
                    Err(format!("peer {peer_id} not connected"))
                }
            }
            HostBackend::Relay { relay_tx, .. } => {
                let wrapped = encode_frame(&RelayFrame::Data { peer_id, payload })?;
                relay_tx.send(wrapped).map_err(|_| "relay channel closed".into())
            }
        }
    }

    pub fn shutdown(&self) {
        match &self.backend {
            HostBackend::Direct { peers, stop } => {
                stop.store(true, Ordering::Relaxed);
                peers.lock().unwrap().clear();
            }
            HostBackend::Relay { stop, .. } => {
                stop.store(true, Ordering::Relaxed);
            }
        }
    }
}

impl Drop for HostEndpoint {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Non-blocking client networking handle owned by `ClientSession`.
pub struct ClientEndpoint {
    tx: Sender<Vec<u8>>,
    rx: Receiver<ClientNetEvent>,
    stop: Arc<AtomicBool>,
}

impl ClientEndpoint {
    /// Connect directly to a host at `host_addr` (e.g. `"127.0.0.1:7879"`).
    pub fn connect_direct(host_addr: &str) -> Result<Self, String> {
        let stream = connect_with_timeout(host_addr, Duration::from_secs(5))?;
        Self::from_stream(stream)
    }

    /// Connect to a hosted room via an `nf-relay` server.
    pub fn connect_relay(relay_addr: &str, room_code: &str) -> Result<Self, String> {
        let mut stream = connect_with_timeout(relay_addr, Duration::from_secs(5))?;
        let hs = encode_frame(&RelayHandshake::Join {
            room_code: normalize_room_code(room_code),
        })?;
        write_blob(&mut stream, &hs)?;
        let reply_blob = read_blob(&mut stream)?;
        let reply: RelayHandshakeReply = decode_frame(&reply_blob)?;
        match reply {
            RelayHandshakeReply::Joined { .. } => Self::from_stream(stream),
            RelayHandshakeReply::Error(e) => Err(e),
            _ => Err("unexpected relay join reply".into()),
        }
    }

    /// Parse either `"relay://host:port/CODE"` or `"host:port"` and connect.
    pub fn connect_target(target: &str) -> Result<Self, String> {
        let trimmed = target.trim();
        if let Some(rest) = trimmed.strip_prefix("relay://") {
            let (addr, code) = rest
                .rsplit_once('/')
                .ok_or("Relay target must look like relay://host:port/ROOM-CODE")?;
            Self::connect_relay(addr, code)
        } else {
            Self::connect_direct(trimmed)
        }
    }

    fn from_stream(mut stream: TcpStream) -> Result<Self, String> {
        let (tx, write_rx) = mpsc::channel::<Vec<u8>>();
        let (ev_tx, ev_rx) = mpsc::channel::<ClientNetEvent>();
        let stop = Arc::new(AtomicBool::new(false));

        let writer_stream = stream.try_clone().map_err(|e| format!("clone socket: {e}"))?;
        spawn_writer_thread(writer_stream, write_rx);

        let stop_c = Arc::clone(&stop);
        thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match read_blob(&mut stream) {
                    Ok(blob) => match decode_frame::<ServerMsg>(&blob) {
                        Ok(msg) => {
                            if ev_tx.send(ClientNetEvent::Message(msg)).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = ev_tx.send(ClientNetEvent::Disconnected(format!("decode error: {e}")));
                            break;
                        }
                    },
                    Err(e) => {
                        let _ = ev_tx.send(ClientNetEvent::Disconnected(format!("disconnected: {e}")));
                        break;
                    }
                }
            }
        });

        Ok(Self {
            tx,
            rx: ev_rx,
            stop,
        })
    }

    pub fn send(&self, msg: &ClientMsg) -> Result<(), String> {
        let payload = encode_frame(msg)?;
        self.tx.send(payload).map_err(|_| "connection closed".into())
    }

    pub fn try_recv(&self) -> Option<ClientNetEvent> {
        self.rx.try_recv().ok()
    }

    pub fn disconnect(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for ClientEndpoint {
    fn drop(&mut self) {
        self.disconnect();
    }
}

fn connect_with_timeout(addr: &str, timeout: Duration) -> Result<TcpStream, String> {
    let sock = addr
        .to_socket_addrs()
        .map_err(|e| format!("resolve {addr}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address resolved for {addr}"))?;
    let stream = TcpStream::connect_timeout(&sock, timeout).map_err(|e| format!("connect {addr}: {e}"))?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}
