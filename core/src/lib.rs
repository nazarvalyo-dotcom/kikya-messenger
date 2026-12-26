//! Logic shared by all platforms: Supabase accounts, messages, media, sticker packs and realtime.
pub mod crypto;
pub mod realtime;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fs, path::PathBuf, time::Duration};

pub type Result<T> = std::result::Result<T, String>;

/// Public Storage bucket that holds chat photos, video notes and sticker images.
pub const MEDIA_BUCKET: &str = "kikya-media";

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Config {
    pub url: String,
    pub key: String,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Profile {
    pub id: String,
    pub username: String,
    /// Base64 X25519 public key used for end-to-end encrypted messages.
    #[serde(default)]
    pub public_key: Option<String>,
}

fn text_kind() -> String {
    "text".to_owned()
}

#[derive(Deserialize, Clone, Debug)]
pub struct Message {
    pub id: i64,
    pub sender: String,
    pub recipient: String,
    pub body: String,
    #[serde(default = "text_kind")]
    pub kind: String,
    #[serde(default)]
    pub media_url: Option<String>,
    #[serde(default)]
    pub meta: Value,
    pub created_at: String,
}

impl Message {
    pub fn peer<'a>(&'a self, me: &str) -> &'a str {
        if self.sender == me { &self.recipient } else { &self.sender }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StickerPack {
    pub id: i64,
    pub owner: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub published: bool,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Sticker {
    pub id: i64,
    pub pack_id: i64,
    pub image_url: String,
    #[serde(default)]
    pub emoji: String,
    #[serde(default)]
    pub position: i32,
}

pub fn valid_username(name: &str) -> bool {
    (3..=20).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub fn data_dir() -> PathBuf {
    let var = |k| std::env::var_os(k).map(PathBuf::from);
    let base = if cfg!(windows) {
        var("APPDATA")
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share")))
    };
    base.unwrap_or_else(|| PathBuf::from(".")).join("KikyaMessenger")
}

#[derive(Deserialize, Clone, Debug)]
pub struct Signal {
    pub id: i64,
    pub call_id: String,
    pub from_user: String,
    pub to_user: String,
    pub kind: String,
    pub payload: Value,
}

fn error_from(status: u16, text: &str) -> String {
    let v: Value = serde_json::from_str(text).unwrap_or_default();
    ["msg", "message", "error_description", "error"]
        .iter()
        .find_map(|k| v[*k].as_str())
        .map_or_else(|| format!("Server error {status}"), str::to_owned)
}

fn long_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into()
}

/// Downloads a public media object (photo, video note, sticker) with a generous size limit.
pub fn fetch(config: &Config, url: &str) -> Result<Vec<u8>> {
    let mut response = long_agent()
        .get(url)
        .header("apikey", &config.key)
        .call()
        .map_err(|e| format!("Network error: {e}"))?;
    let status = response.status().as_u16();
    if status >= 300 {
        return Err(format!("Download failed: HTTP {status}"));
    }
    response
        .body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| e.to_string())
}

pub struct Client {
    pub config: Config,
    agent: ureq::Agent,
    pub token: String,
    pub me: Option<Profile>,
}

impl Client {
    pub fn new(mut config: Config) -> Self {
        config.url = config.url.trim().trim_end_matches('/').to_owned();
        config.key = config.key.trim().to_owned();
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .into();
        Self { config, agent, token: String::new(), me: None }
    }

    fn send_raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        extra: &[(&str, &str)],
    ) -> Result<(u16, String)> {
        let url = format!("{}{path}", self.config.url);
        let bearer = if self.token.is_empty() { &self.config.key } else { &self.token };
        let auth = format!("Bearer {bearer}");
        let mut response = match method {
            "GET" | "DELETE" => {
                let mut req = if method == "GET" { self.agent.get(&url) } else { self.agent.delete(&url) };
                req = req.header("apikey", &self.config.key).header("Authorization", &auth);
                for (k, v) in extra {
                    req = req.header(*k, *v);
                }
                req.call()
            }
            _ => {
                let mut req = if method == "PATCH" { self.agent.patch(&url) } else { self.agent.post(&url) };
                req = req
                    .header("apikey", &self.config.key)
                    .header("Authorization", &auth)
                    .header("Content-Type", content_type.unwrap_or("application/json"));
                for (k, v) in extra {
                    req = req.header(*k, *v);
                }
                req.send(body.unwrap_or(&[]))
            }
        }
        .map_err(|e| format!("Network error: {e}"))?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().map_err(|e| e.to_string())?;
        Ok((status, text))
    }

    fn my_id(&self) -> Result<String> {
        self.me.as_ref().map(|p| p.id.clone()).ok_or_else(|| "Please sign in".into())
    }

    /// Sends a JSON request, refreshing an expired session once.
    fn call_h(&mut self, path: &str, body: Option<Value>, extra: &[(&str, &str)]) -> Result<String> {
        let payload = body.as_ref().map(|b| serde_json::to_vec(b).unwrap_or_default());
        let method = if payload.is_some() { "POST" } else { "GET" };
        let (mut status, mut text) =
            self.send_raw(method, path, payload.as_deref(), Some("application/json"), extra)?;
        if status == 401 && self.me.is_some() {
            self.resume()?;
            (status, text) =
                self.send_raw(method, path, payload.as_deref(), Some("application/json"), extra)?;
        }
        if status < 300 {
            return Ok(text);
        }
        Err(error_from(status, &text))
    }

    fn call(&mut self, path: &str, body: Option<Value>) -> Result<String> {
        self.call_h(path, body, &[])
    }

    fn get<T: DeserializeOwned>(&mut self, path: &str) -> Result<T> {
        serde_json::from_str(&self.call(path, None)?).map_err(|e| e.to_string())
    }

    fn delete_checked(&mut self, path: &str) -> Result<()> {
        let (mut status, mut text) = self.send_raw("DELETE", path, None, None, &[])?;
        if status == 401 && self.me.is_some() {
            self.resume()?;
            (status, text) = self.send_raw("DELETE", path, None, None, &[])?;
        }
        if status < 300 {
            Ok(())
        } else {
            Err(error_from(status, &text))
        }
    }

    fn session_file() -> PathBuf {
        data_dir().join("session")
    }

    fn start_session(&mut self, response: &str) -> Result<()> {
        let v: Value = serde_json::from_str(response).map_err(|e| e.to_string())?;
        let (Some(token), Some(refresh), Some(id)) =
            (v["access_token"].as_str(), v["refresh_token"].as_str(), v["user"]["id"].as_str())
        else {
            return Err("Account created. Confirm your email, then sign in.".into());
        };
        self.token = token.to_owned();
        fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
        let path = Self::session_file();
        fs::write(&path, refresh).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        let found: Vec<Profile> = self.get(&format!("/rest/v1/profiles?id=eq.{id}"))?;
        self.me = Some(found.into_iter().next().ok_or("Profile is missing: run schema.sql")?);
        Ok(())
    }

    pub fn sign_up(&mut self, email: &str, password: &str, username: &str) -> Result<()> {
        if !valid_username(username) {
            return Err("Username: 3-20 characters, a-z, 0-9 or _".into());
        }
        if password.len() < 8 {
            return Err("Password: at least 8 characters".into());
        }
        let body = json!({"email": email, "password": password, "data": {"username": username}});
        // The database trigger rejects a taken username with a generic error.
        let response = self.call("/auth/v1/signup", Some(body)).map_err(|e| {
            if e.contains("Database error") { "That username is taken".into() } else { e }
        })?;
        self.start_session(&response)
    }

    pub fn sign_in(&mut self, email: &str, password: &str) -> Result<()> {
        let body = json!({"email": email, "password": password});
        let response = self.call("/auth/v1/token?grant_type=password", Some(body))?;
        self.start_session(&response)
    }

    /// Restores the saved session.
    pub fn resume(&mut self) -> Result<()> {
        let refresh = fs::read_to_string(Self::session_file()).map_err(|_| "Please sign in")?;
        self.token.clear();
        self.me = None;
        let body = json!({"refresh_token": refresh}).to_string();
        let (status, text) = self.send_raw(
            "POST",
            "/auth/v1/token?grant_type=refresh_token",
            Some(body.as_bytes()),
            Some("application/json"),
            &[],
        )?;
        if status >= 300 {
            return Err("Session expired, please sign in".into());
        }
        self.start_session(&text)
    }

    pub fn sign_out(&mut self) {
        let _ = fs::remove_file(Self::session_file());
        self.token.clear();
        self.me = None;
    }

    pub fn find_user(&mut self, username: &str) -> Result<Profile> {
        let name = username.trim().trim_start_matches('@').to_lowercase();
        if !valid_username(&name) {
            return Err("Enter a username, for example @alex".into());
        }
        let found: Vec<Profile> = self.get(&format!("/rest/v1/profiles?username=eq.{name}"))?;
        found.into_iter().next().ok_or_else(|| format!("@{name} not found"))
    }

    pub fn profiles(&mut self, ids: &[&str]) -> Result<Vec<Profile>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.get(&format!("/rest/v1/profiles?id=in.({})", ids.join(",")))
    }

    /// Finds people by a username fragment, or lists some profiles when the query is empty.
    /// Only signed-in users can call it (RLS on `profiles`) and the current account is excluded.
    pub fn search_users(&mut self, query: &str) -> Result<Vec<Profile>> {
        let me = self.my_id()?;
        let q: String = query
            .trim()
            .trim_start_matches('@')
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
            .take(20)
            .collect();
        // `select=*` keeps this working on both the old profiles table (without
        // public_key) and the updated one.
        let path = if q.is_empty() {
            format!("/rest/v1/profiles?id=neq.{me}&order=username.asc&limit=30")
        } else {
            format!("/rest/v1/profiles?id=neq.{me}&username=ilike.*{q}*&order=username.asc&limit=30")
        };
        self.get(&path)
    }

    /// Checks whether the messages table has the newer columns (kind, media_url, meta).
    /// Used to keep the app working against an older Supabase schema.
    pub fn messages_schema_current(&mut self) -> bool {
        self.get::<Vec<Value>>("/rest/v1/messages?select=id,kind&limit=1").is_ok()
    }

    /// Checks whether the call signaling table exists and is readable.
    pub fn calls_available(&mut self) -> bool {
        self.signals(0).is_ok()
    }

    /// The latest 1000 messages of this account, oldest first.
    pub fn messages(&mut self) -> Result<Vec<Message>> {
        let mut list: Vec<Message> = self.get("/rest/v1/messages?order=id.desc&limit=1000")?;
        list.reverse();
        Ok(list)
    }

    /// Inserts several message rows in one request (bulk insert, batched to keep
    /// each request reasonably small). Used by the Rust wire protocol that
    /// carries rich messages, media and signals over the basic messages table.
    pub fn send_bodies(&mut self, recipient: &str, bodies: &[String]) -> Result<()> {
        for chunk in bodies.chunks(60) {
            let rows: Vec<Value> = chunk
                .iter()
                .map(|b| json!({"recipient": recipient, "body": b}))
                .collect();
            self.call("/rest/v1/messages", Some(Value::Array(rows)))?;
        }
        Ok(())
    }

    /// Changes the account username (works on the updated profiles schema).
    pub fn update_username(&mut self, username: &str) -> Result<()> {
        if !valid_username(username) {
            return Err("Username: 3-20 characters, a-z, 0-9 or _".into());
        }
        let id = self.my_id()?;
        let payload = serde_json::to_vec(&json!({"username": username})).unwrap_or_default();
        let path = format!("/rest/v1/profiles?id=eq.{id}");
        let (mut status, mut text) =
            self.send_raw("PATCH", &path, Some(&payload), Some("application/json"), &[])?;
        if status == 401 && self.me.is_some() {
            self.resume()?;
            (status, text) = self.send_raw("PATCH", &path, Some(&payload), Some("application/json"), &[])?;
        }
        if status >= 300 {
            return Err(error_from(status, &text));
        }
        if let Some(me) = self.me.as_mut() {
            me.username = username.to_owned();
        }
        Ok(())
    }

    /// Sends a one-time sign-in / sign-up code to the email (Supabase `/auth/v1/otp`).
    /// With `create_user` the account is created and `username` is stored as metadata
    /// for the profile trigger.
    pub fn request_email_code(&mut self, email: &str, create_user: bool, username: &str) -> Result<()> {
        let email = email.trim();
        if !email.contains('@') {
            return Err("Enter your email address".into());
        }
        if create_user && !valid_username(username) {
            return Err("Username: 3-20 characters, a-z, 0-9 or _".into());
        }
        let mut body = json!({"email": email, "create_user": create_user});
        if create_user {
            body["data"] = json!({"username": username});
        }
        self.call("/auth/v1/otp", Some(body)).map(drop)
    }

    /// Verifies the 6-digit code from the email and starts the session.
    pub fn verify_email_code(&mut self, email: &str, code: &str) -> Result<()> {
        let code: String = code.chars().filter(|c| c.is_ascii_alphanumeric()).take(12).collect();
        if code.is_empty() {
            return Err("Enter the code from the email".into());
        }
        let response = self.call(
            "/auth/v1/verify",
            Some(json!({"type": "email", "email": email.trim(), "token": code})),
        )?;
        self.start_session(&response)
    }

    pub fn send(&mut self, recipient: &str, text: &str) -> Result<()> {
        let body = json!({"recipient": recipient, "body": text});
        self.call("/rest/v1/messages", Some(body)).map(drop)
    }

    /// Sends an end-to-end encrypted message body (kind = 'enc').
    pub fn send_encrypted(&mut self, recipient: &str, envelope: &str) -> Result<()> {
        let body = json!({"recipient": recipient, "body": envelope, "kind": "enc"});
        self.call("/rest/v1/messages", Some(body)).map(drop)
    }

    /// Publishes this device's public key on the profile (only the owner can update it).
    pub fn set_public_key(&mut self, public_key: &str) -> Result<()> {
        let id = self.my_id()?;
        let payload = serde_json::to_vec(&json!({"public_key": public_key})).unwrap_or_default();
        let path = format!("/rest/v1/profiles?id=eq.{id}");
        let (mut status, mut text) =
            self.send_raw("PATCH", &path, Some(&payload), Some("application/json"), &[])?;
        if status == 401 && self.me.is_some() {
            self.resume()?;
            (status, text) =
                self.send_raw("PATCH", &path, Some(&payload), Some("application/json"), &[])?;
        }
        if status >= 300 {
            return Err(format!(
                "Could not publish encryption key ({}). Re-run supabase/schema.sql.",
                error_from(status, &text)
            ));
        }
        if let Some(me) = self.me.as_mut() {
            me.public_key = Some(public_key.to_owned());
        }
        Ok(())
    }

    /// Returns this account's encrypted identity-key backup, if any.
    /// The blob is encrypted on the device with the account password (Argon2id + XSalsa20-Poly1305);
    /// only the owner can read the row (RLS on `key_backups`).
    pub fn get_key_backup(&mut self) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct Row {
            backup: String,
        }
        let id = self.my_id()?;
        let rows: Vec<Row> =
            self.get(&format!("/rest/v1/key_backups?select=backup&user_id=eq.{id}"))?;
        Ok(rows.into_iter().next().map(|r| r.backup).filter(|b| !b.is_empty()))
    }

    /// Stores (or replaces) this account's encrypted identity-key backup.
    pub fn put_key_backup(&mut self, backup: &str) -> Result<()> {
        let id = self.my_id()?;
        let payload = serde_json::to_vec(&json!({"user_id": id, "backup": backup})).unwrap_or_default();
        let extra = [("Prefer", "resolution=merge-duplicates,return=minimal")];
        let (mut status, mut text) = self.send_raw(
            "POST", "/rest/v1/key_backups", Some(&payload), Some("application/json"), &extra,
        )?;
        if status == 401 && self.me.is_some() {
            self.resume()?;
            (status, text) = self.send_raw(
                "POST", "/rest/v1/key_backups", Some(&payload), Some("application/json"), &extra,
            )?;
        }
        if status >= 300 {
            return Err(format!(
                "Key backup failed ({}). Re-run supabase/schema.sql to create key_backups.",
                error_from(status, &text)
            ));
        }
        Ok(())
    }

    /// Sends a media message: photo, video note or sticker.
    pub fn send_media(
        &mut self, recipient: &str, kind: &str, body: &str, media_url: &str, meta: Value,
    ) -> Result<()> {
        let body = json!({
            "recipient": recipient, "body": body, "kind": kind,
            "media_url": media_url, "meta": meta,
        });
        self.call("/rest/v1/messages", Some(body)).map(drop)
    }

    /// Uploads bytes to the public `kikya-media` Storage bucket and returns the public URL.
    pub fn upload(&mut self, path: &str, bytes: &[u8], content_type: &str) -> Result<String> {
        let path = path.trim_start_matches('/');
        let endpoint = format!("/storage/v1/object/{MEDIA_BUCKET}/{path}");
        let agent = long_agent();
        let mut attempt = 0;
        loop {
            let url = format!("{}{endpoint}", self.config.url);
            let bearer = if self.token.is_empty() { &self.config.key } else { &self.token };
            let mut response = agent
                .post(&url)
                .header("apikey", &self.config.key)
                .header("Authorization", &format!("Bearer {bearer}"))
                .header("Content-Type", content_type)
                .header("x-upsert", "true")
                .send(bytes)
                .map_err(|e| format!("Upload error: {e}"))?;
            let status = response.status().as_u16();
            let text = response.body_mut().read_to_string().unwrap_or_default();
            if status == 401 && self.me.is_some() && attempt == 0 {
                attempt += 1;
                self.resume()?;
                continue;
            }
            if status >= 300 {
                return Err(format!(
                    "Upload failed ({}). Did you re-run supabase/schema.sql to create the kikya-media bucket?",
                    error_from(status, &text)
                ));
            }
            return Ok(format!("{}/storage/v1/object/public/{MEDIA_BUCKET}/{path}", self.config.url));
        }
    }

    /// Makes sure a profile username is known for sticker pack authors.
    pub fn profiles_by_ids(&mut self, ids: &[String]) -> Result<Vec<Profile>> {
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        self.profiles(&refs)
    }

    // ---- Sticker packs and store ----

    pub fn my_packs(&mut self) -> Result<Vec<StickerPack>> {
        let id = self.my_id()?;
        self.get(&format!("/rest/v1/sticker_packs?owner=eq.{id}&order=created_at.desc"))
    }

    pub fn store_packs(&mut self) -> Result<Vec<StickerPack>> {
        self.get("/rest/v1/sticker_packs?published=eq.true&order=created_at.desc&limit=100")
    }

    pub fn create_pack(&mut self, title: &str, description: &str) -> Result<i64> {
        let title = title.trim();
        if title.is_empty() || title.chars().count() > 40 {
            return Err("Pack title: 1-40 characters".into());
        }
        if description.chars().count() > 160 {
            return Err("Description is too long (max 160)".into());
        }
        let id = self.my_id()?;
        let body = json!({"owner": id, "title": title, "description": description.trim()});
        let text = self.call_h(
            "/rest/v1/sticker_packs", Some(body), &[("Prefer", "return=representation")],
        )?;
        let rows: Vec<StickerPack> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        rows.first().map(|p| p.id).ok_or_else(|| "Pack was not created".into())
    }

    pub fn update_pack(
        &mut self, id: i64, title: Option<&str>, description: Option<&str>,
        cover_url: Option<&str>, published: Option<bool>,
    ) -> Result<()> {
        let mut body = serde_json::Map::new();
        if let Some(t) = title {
            body.insert("title".into(), json!(t));
        }
        if let Some(d) = description {
            body.insert("description".into(), json!(d));
        }
        if let Some(c) = cover_url {
            body.insert("cover_url".into(), json!(c));
        }
        if let Some(p) = published {
            body.insert("published".into(), json!(p));
        }
        if body.is_empty() {
            return Ok(());
        }
        let payload = serde_json::to_vec(&Value::Object(body)).unwrap_or_default();
        let path = format!("/rest/v1/sticker_packs?id=eq.{id}");
        let (mut status, mut text) =
            self.send_raw("PATCH", &path, Some(&payload), Some("application/json"), &[])?;
        if status == 401 && self.me.is_some() {
            self.resume()?;
            (status, text) =
                self.send_raw("PATCH", &path, Some(&payload), Some("application/json"), &[])?;
        }
        if status < 300 {
            Ok(())
        } else {
            Err(error_from(status, &text))
        }
    }

    pub fn delete_pack(&mut self, id: i64) -> Result<()> {
        self.delete_checked(&format!("/rest/v1/sticker_packs?id=eq.{id}"))
    }

    pub fn pack_stickers(&mut self, pack_id: i64) -> Result<Vec<Sticker>> {
        self.get(&format!("/rest/v1/stickers?pack_id=eq.{pack_id}&order=position.asc,id.asc"))
    }

    pub fn stickers_for_packs(&mut self, ids: &[i64]) -> Result<Vec<Sticker>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let list: Vec<String> = ids.iter().map(i64::to_string).collect();
        self.get(&format!(
            "/rest/v1/stickers?pack_id=in.({})&order=pack_id.asc,position.asc,id.asc",
            list.join(",")
        ))
    }

    pub fn add_sticker(&mut self, pack_id: i64, image_url: &str, emoji: &str, position: i32) -> Result<()> {
        let body = json!({
            "pack_id": pack_id, "image_url": image_url, "emoji": emoji, "position": position,
        });
        self.call("/rest/v1/stickers", Some(body)).map(drop)
    }

    pub fn delete_sticker(&mut self, id: i64) -> Result<()> {
        self.delete_checked(&format!("/rest/v1/stickers?id=eq.{id}"))
    }

    pub fn installed_packs(&mut self) -> Result<Vec<i64>> {
        #[derive(Deserialize)]
        struct Row {
            pack_id: i64,
        }
        let id = self.my_id()?;
        let rows: Vec<Row> =
            self.get(&format!("/rest/v1/installed_packs?select=pack_id&user_id=eq.{id}"))?;
        Ok(rows.into_iter().map(|r| r.pack_id).collect())
    }

    pub fn install_pack(&mut self, pack_id: i64) -> Result<()> {
        let id = self.my_id()?;
        self.call("/rest/v1/installed_packs", Some(json!({"user_id": id, "pack_id": pack_id})))
            .map(drop)
    }

    pub fn uninstall_pack(&mut self, pack_id: i64) -> Result<()> {
        let id = self.my_id()?;
        self.delete_checked(&format!(
            "/rest/v1/installed_packs?user_id=eq.{id}&pack_id=eq.{pack_id}"
        ))
    }

    // ---- Call signaling ----

    /// Call signaling delivered through Supabase Realtime (postgres_changes).
    pub fn signals(&mut self, since: i64) -> Result<Vec<Signal>> {
        self.get(&format!("/rest/v1/call_signals?select=*&id=gt.{since}&order=id.asc&limit=100"))
    }

    /// Highest call signal id currently visible, used as a baseline so stale signals are ignored.
    pub fn latest_signal_id(&mut self) -> Result<i64> {
        let rows: Vec<Signal> =
            self.get("/rest/v1/call_signals?select=*&order=id.desc&limit=1")?;
        Ok(rows.first().map_or(0, |s| s.id))
    }

    pub fn signal(&mut self, to: &str, call_id: &str, kind: &str, payload: Value) -> Result<()> {
        let Some(me) = self.me.clone() else { return Err("Please sign in".into()) };
        let body = json!({
            "call_id": call_id, "from_user": me.id, "to_user": to,
            "kind": kind, "payload": payload,
        });
        self.call("/rest/v1/call_signals", Some(body)).map(drop)
    }

    /// Deletes old signals created by this account so the table stays small.
    pub fn clear_signals(&mut self, before: &str) {
        let Some(me) = self.me.as_ref() else { return };
        let _ = self.delete_checked(&format!(
            "/rest/v1/call_signals?from_user=eq.{}&created_at=lt.{before}", me.id
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames() {
        assert!(valid_username("nazar_01"));
        for bad in ["ab", "Nazar", "a b", "x&id=eq.1", "abcdefghijklmnopqrstu"] {
            assert!(!valid_username(bad), "{bad}");
        }
    }
}
