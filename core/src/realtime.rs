//! Supabase Realtime over WebSocket. Only signals "something changed".
use crate::Config;
use serde_json::json;
use std::{io, net::TcpStream, sync::{Arc, Mutex}, thread, time::{Duration, Instant}};
use tungstenite::{stream::MaybeTlsStream, Message, WebSocket};

/// Blocks on the socket (no polling) and reconnects with the newest token.
pub fn listen(config: Config, token: Arc<Mutex<String>>, changed: impl Fn() + Send + 'static) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    thread::spawn(move || loop {
        let current = token.lock().map(|t| t.clone()).unwrap_or_default();
        if !current.is_empty() {
            let _ = session(&config, &current, &token, &changed);
        }
        // Also lets an expired token be refreshed before reconnecting.
        changed();
        thread::sleep(Duration::from_secs(5));
    });
}

fn session(config: &Config, token: &str, latest: &Mutex<String>, changed: &impl Fn()) -> tungstenite::Result<()> {
    let base = config.url.replacen("http", "ws", 1);
    let url = format!("{base}/realtime/v1/websocket?apikey={}&vsn=1.0.0", config.key);
    let (mut socket, _) = tungstenite::connect(url)?;
    set_timeout(&socket)?;
    let join = json!({"topic": "realtime:kikya", "event": "phx_join", "ref": "1", "join_ref": "1",
        "payload": {"access_token": token, "config": {"postgres_changes":
            [{"event": "INSERT", "schema": "public", "table": "messages"},
             {"event": "INSERT", "schema": "public", "table": "call_signals"}]}}});
    socket.send(Message::text(join.to_string()))?;
    let mut beat = Instant::now();
    loop {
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
                // "system" confirms the subscription: catch up on anything missed.
                if text.contains("\"event\":\"postgres_changes\"") || text.contains("\"event\":\"system\"") {
                    changed();
                }
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(e),
        }
    }
}

fn set_timeout(socket: &WebSocket<MaybeTlsStream<TcpStream>>) -> io::Result<()> {
    let timeout = Some(Duration::from_secs(5));
    match socket.get_ref() {
        MaybeTlsStream::Plain(s) => s.set_read_timeout(timeout),
        MaybeTlsStream::Rustls(s) => s.sock.set_read_timeout(timeout),
        _ => Ok(()),
    }
}
