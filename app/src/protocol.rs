//! Rust wire protocol carried inside the basic `messages.body` text column.
//!
//! The public Supabase project has only the old `profiles` and `messages`
//! (body text up to 4000 chars) tables. To keep rich features working without
//! a database migration, messages are split into protocol rows:
//!
//!   \x1fK{"t":"b","id":"...","i":0,"n":1,"d":"<base64>"}
//!
//! `t` is `b` for a payload blob (JSON, optionally an E2EE envelope) and `m`
//! for a media blob (photo, video note, sticker, avatar). Rows are hidden from
//! the chat UI and reassembled by user id + blob id.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;

pub const PREFIX: &str = "\u{1f}K";
/// Raw bytes per chunk. Base64 is 4/3 larger plus ~80 chars of JSON envelope,
/// safely below the 4000-character `messages.body` limit.
const CHUNK_RAW: usize = 2500;

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct PeerProfile {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub avatar: i32,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct LocalProfile {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub avatar: i32,
}

pub fn encode(kind: char, id: &str, bytes: &[u8]) -> Vec<String> {
    let count = bytes.len().div_ceil(CHUNK_RAW).max(1);
    (0..count)
        .map(|i| {
            let start = i * CHUNK_RAW;
            let end = ((i + 1) * CHUNK_RAW).min(bytes.len());
            let slice = if start < bytes.len() { &bytes[start..end] } else { &[][..] };
            let body = json!({"t": kind.to_string(), "id": id, "i": i, "n": count, "d": B64.encode(slice)});
            format!("{PREFIX}{body}")
        })
        .collect()
}

pub struct Chunk {
    pub kind: char,
    pub id: String,
    pub index: usize,
    pub count: usize,
    pub data: Vec<u8>,
}

pub fn is_protocol(body: &str) -> bool {
    body.starts_with(PREFIX)
}

pub fn decode(body: &str) -> Option<Chunk> {
    let v: Value = serde_json::from_str(body.strip_prefix(PREFIX)?).ok()?;
    let kind = v["t"].as_str()?.chars().next()?;
    let id = v["id"].as_str()?.to_string();
    let index = v["i"].as_u64()? as usize;
    let count = v["n"].as_u64()? as usize;
    if count == 0 || index >= count || count > 2000 {
        return None;
    }
    let data = B64.decode(v["d"].as_str()?).ok()?;
    Some(Chunk { kind, id, index, count, data })
}

/// Local folder for reassembled/prepared media blobs referenced as `inline:<id>`.
pub fn media_dir() -> PathBuf {
    kikya_core::data_dir().join("media")
}

pub fn media_path(id: &str) -> PathBuf {
    let safe: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(80).collect();
    media_dir().join(format!("{safe}.bin"))
}

pub fn store_media(id: &str, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(media_dir())?;
    std::fs::write(media_path(id), bytes)
}

pub fn load_media(id: &str) -> Option<Vec<u8>> {
    std::fs::read(media_path(id)).ok()
}

/// `inline:<id>` → Some(id)
pub fn inline_id(url: &str) -> Option<&str> {
    url.strip_prefix("inline:")
}

/// Collects media ids referenced by a content payload (`url`, `meta.thumb`).
pub fn media_refs(payload: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(id) = payload["url"].as_str().and_then(|u| inline_id(u).map(str::to_owned)) {
        out.push(id);
    }
    if let Some(id) = payload["meta"]["thumb"].as_str().and_then(|u| inline_id(u).map(str::to_owned)) {
        out.push(id);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_fit_the_old_body_limit_and_roundtrip() {
        let data: Vec<u8> = (0..6000usize).map(|i| (i % 251) as u8).collect();
        let rows = encode('b', "abc123", &data);
        assert!(rows.len() >= 3);
        for row in &rows {
            assert!(is_protocol(row));
            assert!(row.chars().count() <= 4000, "row too long: {}", row.chars().count());
        }
        let mut parts: Vec<Option<Vec<u8>>> = vec![None; rows.len()];
        for row in &rows {
            let ch = decode(row).expect("decode");
            assert_eq!((ch.kind, ch.id.as_str(), ch.count), ('b', "abc123", rows.len()));
            parts[ch.index] = Some(ch.data);
        }
        let joined: Vec<u8> = parts.into_iter().flatten().flatten().collect();
        assert_eq!(joined, data);
    }
}
