use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use hyper_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use hyper_tungstenite::tungstenite::protocol::CloseFrame;
use hyper_tungstenite::tungstenite::Message;
use hyper_tungstenite::HyperWebsocket;
use tokio::sync::mpsc;

use crate::http::CoreRequest;
use crate::metrics::MetricsRegistry;

const OUTBOUND_QUEUE_CAP: usize = 64;

/// Messages exchanged between `WsHub` / Python and the Rust WebSocket I/O task.
#[derive(Debug, Clone)]
pub enum WsPayload {
    Text(String),
    Binary(Bytes),
    Close { code: u16, reason: String },
}

/// Incoming frame delivered to Python.
#[derive(Debug, Clone)]
pub enum WsIncoming {
    Text(String),
    Binary(Bytes),
    Closed { code: u16, reason: String },
}

/// Runtime-agnostic WebSocket connection manager with rooms and broadcasting.
///
/// Broadcasting writes directly into each connection's bounded Rust `mpsc` channel
/// without crossing back into Python for every recipient.
pub struct WsHub {
    next_id: AtomicU64,
    conns: RwLock<HashMap<u64, mpsc::Sender<WsPayload>>>,
    rooms: RwLock<HashMap<String, HashSet<u64>>>,
    conn_rooms: RwLock<HashMap<u64, HashSet<String>>>,
}

impl Default for WsHub {
    fn default() -> Self {
        Self::new()
    }
}

impl WsHub {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            conns: RwLock::new(HashMap::new()),
            rooms: RwLock::new(HashMap::new()),
            conn_rooms: RwLock::new(HashMap::new()),
        }
    }

    pub fn register(&self, tx: mpsc::Sender<WsPayload>) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.conns.write().unwrap().insert(id, tx);
        id
    }

    pub fn unregister(&self, id: u64) {
        self.conns.write().unwrap().remove(&id);
        if let Some(joined) = self.conn_rooms.write().unwrap().remove(&id) {
            let mut rooms = self.rooms.write().unwrap();
            for room in joined {
                if let Some(members) = rooms.get_mut(&room) {
                    members.remove(&id);
                    if members.is_empty() {
                        rooms.remove(&room);
                    }
                }
            }
        }
    }

    pub fn join_room(&self, id: u64, room: &str) {
        if !self.conns.read().unwrap().contains_key(&id) {
            return;
        }
        self.rooms
            .write()
            .unwrap()
            .entry(room.to_owned())
            .or_default()
            .insert(id);
        self.conn_rooms
            .write()
            .unwrap()
            .entry(id)
            .or_default()
            .insert(room.to_owned());
    }

    pub fn leave_room(&self, id: u64, room: &str) {
        {
            let mut rooms = self.rooms.write().unwrap();
            if let Some(members) = rooms.get_mut(room) {
                members.remove(&id);
                if members.is_empty() {
                    rooms.remove(room);
                }
            }
        }
        let mut cr = self.conn_rooms.write().unwrap();
        if let Some(set) = cr.get_mut(&id) {
            set.remove(room);
        }
    }

    pub fn broadcast(&self, payload: WsPayload, room: Option<&str>, exclude_id: Option<u64>) -> usize {
        let targets: Vec<mpsc::Sender<WsPayload>> = {
            let conns = self.conns.read().unwrap();
            match room {
                Some(r) => {
                    let rooms = self.rooms.read().unwrap();
                    let Some(members) = rooms.get(r) else {
                        return 0;
                    };
                    members
                        .iter()
                        .filter(|id| exclude_id != Some(**id))
                        .filter_map(|id| conns.get(id).cloned())
                        .collect()
                }
                None => conns
                    .iter()
                    .filter(|(id, _)| exclude_id != Some(**id))
                    .map(|(_, tx)| tx.clone())
                    .collect(),
            }
        };

        let mut sent = 0usize;
        for tx in targets {
            if tx.try_send(payload.clone()).is_ok() {
                sent += 1;
            }
        }
        sent
    }

    pub fn active_count(&self) -> usize {
        self.conns.read().unwrap().len()
    }
}

/// Active connection handle passed to a runtime WebSocket adapter.
pub struct WsSession {
    pub id: u64,
    pub request: CoreRequest,
    pub outbound: mpsc::Sender<WsPayload>,
    pub inbound: mpsc::Receiver<WsIncoming>,
    pub hub: Arc<WsHub>,
    /// Optional JSON-serialized identity returned by pre-handshake WebSocket auth.
    pub auth_user: Option<String>,
}

/// Spawn the full-duplex WebSocket I/O pump with automatic Ping/Pong heartbeats
/// and guaranteed hub cleanup on disconnect.
pub async fn run_ws_pump(
    websocket: HyperWebsocket,
    conn_id: u64,
    hub: Arc<WsHub>,
    metrics: Arc<MetricsRegistry>,
    mut outbound_rx: mpsc::Receiver<WsPayload>,
    inbound_tx: mpsc::Sender<WsIncoming>,
    heartbeat_interval: Option<Duration>,
) {
    let Ok(ws_stream) = websocket.await else {
        hub.unregister(conn_id);
        return;
    };

    metrics.ws_opened();
    let (mut sink, mut stream) = ws_stream.split();
    let mut close_code = 1000u16;
    let mut close_reason = String::new();

    let mut hb = heartbeat_interval.map(|dur| {
        let mut iv = tokio::time::interval(dur);
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        iv
    });

    // Skip the immediate first tick so we ping after one full interval.
    if let Some(ref mut iv) = hb {
        iv.tick().await;
    }

    loop {
        tokio::select! {
            msg_opt = stream.next() => {
                match msg_opt {
                    Some(Ok(Message::Text(text))) => {
                        if inbound_tx.send(WsIncoming::Text(text.to_string())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        if inbound_tx.send(WsIncoming::Binary(bin)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        let _ = sink.send(Message::Pong(data)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(frame))) => {
                        if let Some(f) = frame {
                            close_code = f.code.into();
                            close_reason = f.reason.to_string();
                        }
                        break;
                    }
                    Some(Ok(Message::Frame(_))) => {}
                    Some(Err(_)) | None => break,
                }
            }
            out_opt = outbound_rx.recv() => {
                match out_opt {
                    Some(WsPayload::Text(s)) => {
                        if sink.send(Message::Text(s.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(WsPayload::Binary(b)) => {
                        if sink.send(Message::Binary(b)).await.is_err() {
                            break;
                        }
                    }
                    Some(WsPayload::Close { code, reason }) => {
                        close_code = code;
                        close_reason = reason.clone();
                        let _ = sink
                            .send(Message::Close(Some(CloseFrame {
                                code: CloseCode::from(code),
                                reason: reason.into(),
                            })))
                            .await;
                        break;
                    }
                    None => break,
                }
            }
            _ = async {
                match &mut hb {
                    Some(iv) => { iv.tick().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {
                if sink.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
        }
    }

    let _ = inbound_tx
        .send(WsIncoming::Closed {
            code: close_code,
            reason: close_reason,
        })
        .await;
    hub.unregister(conn_id);
    metrics.ws_closed();
}

/// Allocate bounded channels and register a new WebSocket connection with `hub`.
pub fn create_ws_channels(
    hub: &Arc<WsHub>,
) -> (
    u64,
    mpsc::Sender<WsPayload>,
    mpsc::Receiver<WsPayload>,
    mpsc::Sender<WsIncoming>,
    mpsc::Receiver<WsIncoming>,
) {
    let (out_tx, out_rx) = mpsc::channel(OUTBOUND_QUEUE_CAP);
    let (in_tx, in_rx) = mpsc::channel(OUTBOUND_QUEUE_CAP);
    let id = hub.register(out_tx.clone());
    (id, out_tx, out_rx, in_tx, in_rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_tracks_rooms_broadcasts_and_cleans_up() {
        let hub = WsHub::new();
        let (tx1, mut rx1) = mpsc::channel(8);
        let (tx2, mut rx2) = mpsc::channel(8);
        let id1 = hub.register(tx1);
        let id2 = hub.register(tx2);
        hub.join_room(id1, "chat");
        hub.join_room(id2, "chat");
        assert_eq!(hub.active_count(), 2);

        let sent = hub.broadcast(WsPayload::Text("hi".into()), Some("chat"), Some(id1));
        assert_eq!(sent, 1);
        assert!(rx1.try_recv().is_err());
        assert!(matches!(rx2.try_recv(), Ok(WsPayload::Text(s)) if s == "hi"));

        hub.unregister(id1);
        hub.unregister(id2);
        assert_eq!(hub.active_count(), 0);
    }
}
