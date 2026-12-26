//! Supabase Realtime over WebSocket: postgres change notifications plus
//! broadcast events (typing indicators, profile updates).
use crate::Config;
use serde_json::{json, Value};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tungstenite::{stream::MaybeTlsStream, Message, WebSocket};

/// Sends ephemeral broadcast events to all clients on the shared channel.
#[derive(Clone)]
pub struct Broadcaster {
    tx: Sender<String>,
}

impl Broadcaster {
    pub fn broadcast(&self, event: &str, payload: Value) {
        let text = json!({
            "topic": "realtime:kikya",
            "event": "broadcast",
            "payload": {"type": "broadcast", "event": event, "payload": payload},
            "ref": "b"
        })
        .to_string();
        let _ = self.tx.send(text);
    }
}

/// Blocks on the socket (no polling) and reconnects with the newest token.
/// `changed` fires when something in the database changed; `broadcast` receives
/// ephemeral events `(event, payload)` from other clients.
pub fn listen(
    config: Config,
    token: Arc<Mutex<String>>,
    changed: impl Fn() + Send + 'static,
    broadcast: impl Fn(String, Value) + Send + 'static,
) -> Broadcaster {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (tx, rx) = channel::<String>();
    thread::spawn(move || loop {
        let current = token.lock().map(|t| t.clone()).unwrap_or_default();
        if !current.is_empty() {
            let _ = session(&config, &current, &token, &changed, &broadcast, &rx);
        }
        // Also lets an expired token be refreshed before reconnecting.
        changed();
        thread::sleep(Duration::from_secs(5));
    });
    Broadcaster { tx }
}

fn session(
    config: &Config,
    token: &str,
    latest: &Mutex<String>,
    changed: &impl Fn(),
    on_broadcast: &impl Fn(String, Value),
    outgoing: &Receiver<String>,
) -> tungstenite::Result<()> {
    let base = config.url.replacen("http", "ws", 1);
    let url = format!("{base}/realtime/v1/websocket?apikey={}&vsn=1.0.0", config.key);
    let (mut socket, _) = tungstenite::connect(url)?;
    set_timeout(&socket)?;
    let join = json!({"topic": "realtime:kikya", "event": "phx_join", "ref": "1", "join_ref": "1",
        "payload": {"access_token": token, "config": {
            "broadcast": {"ack": false, "self": false},
            "postgres_changes": [{"event": "INSERT", "schema": "public", "table": "messages"}]}}});
    socket.send(Message::text(join.to_string()))?;
    let mut beat = Instant::now();
    loop {
        // Flush queued outgoing broadcasts (sent by the worker thread).
        while let Ok(text) = outgoing.try_recv() {
            socket.send(Message::text(text))?;
        }
        if beat.elapsed() >= Duration::from_secs(25) {
            if latest.lock().map_or(true, |t| *t != token) {
                return Ok(());
            }
            let ping = json!({"topic": "phoenix", "event": "heartbeat", "payload": {}, "ref": "2"});
            socket.send(Message::text(ping.to_string()))?;
            beat = Instant::now();
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                if text.contains("phx_error") || text.contains("phx_close") {
                    return Ok(());
                }
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    if v["event"].as_str() == Some("broadcast") {
                        let event = v["payload"]["event"].as_str().unwrap_or("").to_string();
                        let payload = v["payload"]["payload"].clone();
                        if !event.is_empty() {
                            on_broadcast(event, payload);
                        }
                    }
                }
                // "system" confirms the subscription: catch up on anything missed.
                if text.contains("\"event\":\"postgres_changes\"") || text.contains("\"event\":\"system\"") {
                    changed();
                }
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(e),
        }
    }
}

fn set_timeout(socket: &WebSocket<MaybeTlsStream<std::net::TcpStream>>) -> std::io::Result<()> {
    // Short timeout so queued broadcasts leave promptly; reconnect happens via read errors.
    let timeout = Some(Duration::from_millis(150));
    match socket.get_ref() {
        MaybeTlsStream::Plain(s) => s.set_read_timeout(timeout),
        MaybeTlsStream::Rustls(s) => s.sock.set_read_timeout(timeout),
        _ => Ok(()),
    }
}
