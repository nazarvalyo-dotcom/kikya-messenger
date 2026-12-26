//! Background thread: all network and media work, so the UI never blocks.
use crate::{call, media, notes, updater, Bubble, Contact, MainWindow, PackItem, Person, StickerItem, Theme};
use crate::media::RawImage;
use chrono::{DateTime, Local, Utc};
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use kikya_core::{
    crypto::{self, Identity},
    data_dir, realtime, Client, Config, Message, Profile, Result, Sticker, StickerPack,
};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::{
    collections::HashMap,
    fs,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{channel, Sender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub enum Cmd {
    Setup(String, String),
    Auth { register: bool, email: String, password: String, username: String },
    Add(String),
    Open(String),
    Send(String),
    Sync,
    SignOut,
    CallStart(bool),
    CallAccept,
    CallDecline,
    CallEnd,
    CallSetMic(i32),
    CallSetSpeaker(i32),
    CallSetSource(i32),
    CallRefresh,
    CallEvent(call::Event),
    PickPhoto,
    RecordStart,
    RecordStop,
    RecordCancel,
    RecordReady(Result<notes::Recording>),
    PlayNote(i64),
    StopNote,
    NoteDone { id: i64, error: Option<String> },
    StickerPanel(bool),
    SendSticker(i64),
    StoreOpen,
    OpenPack(i64),
    TogglePublish(i64),
    DeletePack(i64),
    InstallPack(i64),
    UninstallPack(i64),
    CreatePack(String, String),
    DeleteSticker(i64),
    EditorOpen(i64),
    EditorPick,
    EditorPreview { bg: f32, zoom: f32, outline: f32, circle: bool },
    EditorSave(String),
    EditorClose,
    MediaReady { url: String, image: Option<RawImage> },
    SaveSettings { accent: i32, dark: bool, wallpaper: i32, chat_font: f32, compact: bool },
    SearchPeople(String),
    OpenPerson(String),
    UpdateCheck,
    UpdateInstall,
    UpdateEvent(updater::UpdateEvent),
}

/// User interface preferences persisted in `settings.json` in the app data folder.
#[derive(Serialize, Deserialize, Clone)]
pub struct Settings {
    #[serde(default)]
    pub accent: i32,
    #[serde(default = "default_true")]
    pub dark: bool,
    #[serde(default)]
    pub wallpaper: i32,
    #[serde(default = "default_font")]
    pub chat_font: f32,
    #[serde(default)]
    pub compact: bool,
    /// Highest message id the user has already seen in each chat.
    #[serde(default)]
    pub last_read: HashMap<String, i64>,
}

fn default_true() -> bool {
    true
}

fn default_font() -> f32 {
    14.0
}

impl Default for Settings {
    fn default() -> Self {
        Self { accent: 0, dark: true, wallpaper: 0, chat_font: 14.0, compact: false, last_read: HashMap::new() }
    }
}

fn settings_file() -> std::path::PathBuf {
    data_dir().join("settings.json")
}

fn load_settings() -> Settings {
    fs::read(settings_file())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn store_settings(s: &Settings) {
    if let Ok(json) = serde_json::to_vec_pretty(s) {
        let _ = fs::create_dir_all(data_dir());
        let _ = fs::write(settings_file(), json);
    }
}

/// Applies saved preferences (accent, theme, wallpaper, chat text size, density) before the UI runs.
pub fn apply_saved_settings(ui: &MainWindow) {
    let s = load_settings();
    let theme = ui.global::<Theme>();
    theme.set_accent(s.accent.clamp(0, 7));
    theme.set_dark(s.dark);
    theme.set_wallpaper(s.wallpaper.clamp(0, 5));
    theme.set_chat_font(s.chat_font.clamp(12.0, 18.0));
    theme.set_compact(s.compact);
    ui.set_app_version(updater::VERSION.into());
    ui.set_update_status(format!("Version {}. Press “Check for updates”.", updater::VERSION).into());
}

struct EditorState {
    pack_id: i64,
    source: Option<RgbaImage>,
    params: media::StickerParams,
}

struct RecorderState {
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

/// A message after decryption (or a legacy plaintext message), in the shape the UI needs.
#[derive(Clone, Default)]
struct Opened {
    kind: String,
    text: String,
    url: Option<String>,
    key: Option<String>,
    meta: Value,
}

#[derive(Default)]
struct State {
    contacts: Vec<Profile>,
    messages: Vec<Message>,
    open: String,
    cache: HashMap<String, Option<RawImage>>,
    authors: HashMap<String, String>,
    store_packs: Vec<StickerPack>,
    my_packs: Vec<StickerPack>,
    installed: Vec<i64>,
    stickers: HashMap<i64, Vec<Sticker>>,
    selected_pack: i64,
    packs_loaded: bool,
    editor: Option<EditorState>,
    recording: Option<RecorderState>,
    record_peer: String,
    record_cancelled: bool,
    note_player: Option<(i64, Arc<AtomicBool>)>,
    identity: Option<Identity>,
    opened: HashMap<i64, Opened>,
    people: Vec<Profile>,
    searching: bool,
    /// The server has the newer schema: E2EE keys, message kinds, media.
    e2ee: bool,
    /// We already asked the server about the encryption-key column this session.
    e2ee_checked: bool,
    /// The server has the sticker tables and the media bucket works.
    packs_ok: bool,
    /// The server has call_signals; probed once per session.
    calls_ok: bool,
    calls_checked: bool,
    /// Highest seen message id per chat, for unread badges.
    last_read: HashMap<String, i64>,
    /// Latest update found by the OTA check.
    update: Option<updater::Update>,
}

#[derive(Clone)]
struct Live {
    record: call::video::SharedFrame,
    note: call::video::SharedFrame,
    note_progress: Arc<AtomicU32>,
}

#[derive(Clone)]
struct Ctx {
    ui: Weak<MainWindow>,
    own: Sender<Cmd>,
    live: Live,
}

fn ui_call(ctx: &Ctx, f: impl FnOnce(MainWindow) + Send + 'static) {
    let _ = ctx.ui.upgrade_in_event_loop(f);
}

/// Public Supabase project used by official builds. The publishable key is designed to ship inside
/// clients and is protected by row level security on the server; never put a secret key here.
/// Users can still point the app at their own project by saving a config.json in the data folder.
const DEFAULT_SUPABASE_URL: &str = "https://qodgetljcalxkgnigeti.supabase.co";
const DEFAULT_SUPABASE_KEY: &str = "sb_publishable_rAJQ_nIvoBwBvwP_cTJVMA_NxzJi0GW";

fn saved_config() -> Option<Config> {
    let file = fs::read(data_dir().join("config.json")).ok();
    if let Some(cfg) = file.and_then(|b| serde_json::from_slice::<Config>(&b).ok()) {
        if !cfg.url.trim().is_empty() && !cfg.key.trim().is_empty() {
            return Some(cfg);
        }
    }
    // Fresh install (or a build with KIKYA_SUPABASE_* at compile time): use the bundled project
    // so people see the sign-in screen instead of being asked to connect a Supabase project.
    Some(Config {
        url: option_env!("KIKYA_SUPABASE_URL").unwrap_or(DEFAULT_SUPABASE_URL).into(),
        key: option_env!("KIKYA_SUPABASE_KEY").unwrap_or(DEFAULT_SUPABASE_KEY).into(),
    })
}

fn call_id() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let a = (nanos as u64) ^ ((std::process::id() as u64) << 32);
    let b = ((nanos >> 64) as u32) ^ 0x9e37_79b9;
    let x = a as u32 ^ b;
    format!("{:08x}-{:04x}-4{:03x}-a{:03x}-{:08x}{:04x}",
        (a >> 32) as u32, (a >> 16) & 0xffff, x & 0xfff, b & 0xfff, a as u32, b & 0xffff)
}

pub fn start(ui: Weak<MainWindow>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    let own = tx.clone();
    let live = Live {
        record: call::video::SharedFrame::default(),
        note: call::video::SharedFrame::default(),
        note_progress: Arc::new(AtomicU32::new(0)),
    };
    let ctx = Ctx { ui: ui.clone(), own: own.clone(), live: live.clone() };
    thread::spawn(move || {
        let token = Arc::new(Mutex::new(String::new()));
        let mut client: Option<Client> = None;
        let mut state = State::default();
        state.last_read = load_settings().last_read;
        let mut calls = call::Manager::new(ui.clone(), own.clone());
        calls.refresh();

        // Delivers live call video, recorder preview, note playback frames and progress to Slint.
        {
            let frame_ui = ui.clone();
            let local = calls.local_frame.clone();
            let remote = calls.remote_frame.clone();
            let record = live.record.clone();
            let note = live.note.clone();
            let progress = live.note_progress.clone();
            thread::spawn(move || {
                let (mut seen_l, mut seen_r, mut seen_rec, mut seen_note) = (0u64, 0u64, 0u64, 0u64);
                let mut last_progress = u32::MAX;
                loop {
                    let l = local.latest(&mut seen_l);
                    let r = remote.latest(&mut seen_r);
                    let rec = record.latest(&mut seen_rec);
                    let n = note.latest(&mut seen_note);
                    let p = progress.load(Ordering::Relaxed);
                    let p_changed = p != last_progress;
                    last_progress = p;
                    if l.is_some() || r.is_some() || rec.is_some() || n.is_some() || p_changed {
                        let _ = frame_ui.upgrade_in_event_loop(move |ui| {
                            if let Some((w, h, rgba)) = l {
                                let has = w > 0 && h > 0 && !rgba.is_empty();
                                ui.set_has_local_preview(has);
                                ui.set_local_video(if has { make_image(w, h, rgba) } else { slint::Image::default() });
                            }
                            if let Some((w, h, rgba)) = r {
                                let has = w > 0 && h > 0 && !rgba.is_empty();
                                ui.set_has_remote_video(has);
                                ui.set_remote_video(if has { make_image(w, h, rgba) } else { slint::Image::default() });
                            }
                            if let Some((w, h, rgba)) = rec {
                                let has = w > 0 && h > 0 && !rgba.is_empty();
                                ui.set_has_record_video(has);
                                ui.set_record_video(if has { make_image(w, h, rgba) } else { slint::Image::default() });
                            }
                            if let Some((w, h, rgba)) = n {
                                let has = w > 0 && h > 0 && !rgba.is_empty();
                                if has {
                                    ui.set_note_video(make_image(w, h, rgba));
                                }
                            }
                            if p_changed {
                                ui.set_note_progress(p as f32 / 1000.0);
                            }
                        });
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            });
        }
        // -1 means "not initialised yet"; on sign-in/startup it is baselined to the newest signal id.
        let mut last_signal: i64 = -1;
        let mut incoming: Option<(String, String)> = None;
        let mut cleanup = Instant::now();
        let connect = |config: Config| {
            let tx = own.clone();
            realtime::listen(config.clone(), token.clone(), move || {
                let _ = tx.send(Cmd::Sync);
            });
            Client::new(config)
        };
        if let Some(config) = saved_config() {
            let mut c = connect(config);
            let _ = c.resume();
            client = Some(c);
            let _ = own.send(Cmd::Sync);
        }
        show(&ui, client.as_ref(), &mut state, &own);
        // Automatic OTA check a few seconds after launch; failures stay silent.
        {
            let tx = own.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(3));
                let res = updater::check();
                let _ = tx.send(Cmd::UpdateEvent(updater::UpdateEvent::Checked(res)));
            });
        }

        let mut last_sync = Instant::now();
        loop {
            let cmd = match rx.recv_timeout(Duration::from_millis(350)) {
                Ok(c) => Some(c),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if let Some(cmd) = cmd {
                let is_media = matches!(&cmd, Cmd::MediaReady { .. });
                let is_update = matches!(&cmd, Cmd::UpdateEvent(_) | Cmd::UpdateCheck | Cmd::UpdateInstall);
                let background = is_media || is_update || matches!(&cmd, Cmd::Sync);
                if !is_media && !is_update {
                    let _ = ui.upgrade_in_event_loop(move |ui| ui.set_busy(!background));
                }
                let result = match cmd {
                    Cmd::Setup(url, key) => {
                        let c = connect(Config { url, key });
                        let saved = save_config(&c.config);
                        if saved.is_ok() {
                            client = Some(c);
                            calls.refresh();
                        }
                        saved
                    }
                    Cmd::UpdateCheck => {
                        let tx = own.clone();
                        thread::spawn(move || {
                            let res = updater::check();
                            let _ = tx.send(Cmd::UpdateEvent(updater::UpdateEvent::Checked(res)));
                        });
                        Ok(())
                    }
                    Cmd::UpdateInstall => {
                        if let Some(u) = state.update.clone() {
                            let tx = own.clone();
                            thread::spawn(move || {
                                let progress_tx = tx.clone();
                                let res = updater::download_and_install(&u, &|msg| {
                                    let _ = progress_tx.send(Cmd::UpdateEvent(updater::UpdateEvent::Status(msg)));
                                });
                                let _ = tx.send(Cmd::UpdateEvent(updater::UpdateEvent::Installed(res)));
                            });
                        }
                        Ok(())
                    }
                    Cmd::UpdateEvent(ev) => {
                        apply_update_event(&ui, &mut state, ev);
                        Ok(())
                    }
                    cmd => match client.as_mut() {
                        Some(c) => handle(c, &mut state, &mut calls, &mut incoming, &mut last_signal, &ctx, cmd),
                        None => match cmd {
                            Cmd::MediaReady { url, image } => {
                                state.cache.insert(url, image);
                                Ok(())
                            }
                            _ => Ok(()),
                        },
                    },
                };
                if let (Some(c), Ok(mut t)) = (&client, token.lock()) {
                    t.clone_from(&c.token);
                }
                if !is_update {
                    show(&ui, client.as_ref(), &mut state, &own);
                    // A background sync must not erase the error of the user's last action.
                    if !background || result.is_err() {
                        let error = SharedString::from(result.err().unwrap_or_default());
                        let _ = ui.upgrade_in_event_loop(move |ui| ui.set_error(error));
                    }
                } else if let Err(e) = result {
                    let _ = ui.upgrade_in_event_loop(move |ui| ui.set_update_status(e.into()));
                }
            }
            // Fallback polling: messages and call invites still arrive when Realtime
            // is unavailable or the server does not publish those tables.
            if last_sync.elapsed() >= Duration::from_millis(2000) {
                last_sync = Instant::now();
                if client.as_ref().is_some_and(|c| c.me.is_some()) {
                    if let Some(c) = client.as_mut() {
                        let _ = handle(c, &mut state, &mut calls, &mut incoming, &mut last_signal, &ctx, Cmd::Sync);
                    }
                    if let (Some(c), Ok(mut t)) = (&client, token.lock()) {
                        t.clone_from(&c.token);
                    }
                    show(&ui, client.as_ref(), &mut state, &own);
                }
            }
            if cleanup.elapsed() >= Duration::from_secs(180) {
                cleanup = Instant::now();
                if let Some(c) = client.as_mut() {
                    if state.calls_ok {
                        let cutoff = (Utc::now() - chrono::Duration::minutes(5)).to_rfc3339();
                        c.clear_signals(&cutoff);
                    }
                }
            }
        }
    });
    tx
}

fn apply_update_event(ui: &Weak<MainWindow>, state: &mut State, ev: updater::UpdateEvent) {
    match ev {
        updater::UpdateEvent::Checked(Ok(Some(u))) => {
            state.update = Some(u.clone());
            let status = format!("Version {} is available.", u.version);
            let version = u.version.clone();
            let _ = ui.upgrade_in_event_loop(move |ui| {
                ui.set_update_available(true);
                ui.set_update_version(version.into());
                ui.set_update_status(status.into());
            });
        }
        updater::UpdateEvent::Checked(Ok(None)) => {
            state.update = None;
            let _ = ui.upgrade_in_event_loop(move |ui| {
                ui.set_update_available(false);
                ui.set_update_version(SharedString::new());
                ui.set_update_status(format!("You are up to date (version {}).", updater::VERSION).into());
            });
        }
        updater::UpdateEvent::Checked(Err(e)) => {
            let _ = ui.upgrade_in_event_loop(move |ui| ui.set_update_status(e.into()));
        }
        updater::UpdateEvent::Status(s) => {
            let _ = ui.upgrade_in_event_loop(move |ui| ui.set_update_status(s.into()));
        }
        updater::UpdateEvent::Installed(Ok(())) => {
            let _ = ui.upgrade_in_event_loop(move |ui| {
                ui.set_update_status("Update downloaded — confirm the installation on your device.".into());
            });
        }
        updater::UpdateEvent::Installed(Err(e)) => {
            let _ = ui.upgrade_in_event_loop(move |ui| ui.set_update_status(e.into()));
        }
    }
}

fn make_image(w: u32, h: u32, rgba: Vec<u8>) -> slint::Image {
    let (w, h) = (w.max(1), h.max(1));
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
    let need = (w * h * 4) as usize;
    if rgba.len() >= need {
        buf.make_mut_bytes().copy_from_slice(&rgba[..need]);
    }
    slint::Image::from_rgba8(buf)
}

fn save_config(config: &Config) -> Result<()> {
    let local = config.url.starts_with("http://127.0.0.1");
    if !(config.url.starts_with("https://") || local) || config.key.is_empty() {
        return Err("Enter the https:// Project URL and the publishable key".into());
    }
    if config.key.starts_with("sb_secret_") {
        return Err("That is a secret key. Use the publishable key.".into());
    }
    fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
    let json = serde_json::to_vec(config).map_err(|e| e.to_string())?;
    fs::write(data_dir().join("config.json"), json).map_err(|e| e.to_string())
}

fn ensure_image(
    cache: &mut HashMap<String, Option<RawImage>>, config: &Config, url: &str,
    max_side: u32, tx: &Sender<Cmd>, key: Option<String>,
) {
    if url.is_empty() || cache.contains_key(url) {
        return;
    }
    cache.insert(url.to_owned(), None);
    let url_owned = url.to_owned();
    let config = config.clone();
    let tx = tx.clone();
    thread::spawn(move || {
        let image = kikya_core::fetch(&config, &url_owned)
            .ok()
            .and_then(|bytes| match key {
                Some(k) => crypto::open_blob(&bytes, &k).ok(),
                None => Some(bytes),
            })
            .and_then(|plain| media::decode_raw(&plain, max_side));
        let _ = tx.send(Cmd::MediaReady { url: url_owned, image });
    });
}

/// Loads this device's encryption key and publishes its public half if the server has it.
/// On an older server schema (no `profiles.public_key`) this quietly turns encryption off
/// instead of failing sign-in or sync; text chats keep working.
fn ensure_identity(client: &mut Client, state: &mut State) -> Result<()> {
    if client.me.is_none() {
        return Ok(());
    }
    if state.identity.is_none() {
        state.identity = Some(Identity::load_or_create()?);
    }
    let pubkey = state.identity.as_ref().map(Identity::public_b64).unwrap_or_default();
    let published = client.me.as_ref().and_then(|p| p.public_key.clone());
    if published.as_deref() == Some(pubkey.as_str()) {
        state.e2ee = true;
        state.e2ee_checked = true;
        return Ok(());
    }
    if state.e2ee_checked && !state.e2ee {
        return Ok(());
    }
    state.e2ee_checked = true;
    match client.set_public_key(&pubkey) {
        Ok(()) => state.e2ee = true,
        Err(_) => state.e2ee = false,
    }
    Ok(())
}

/// Restores the account's identity key from its password-encrypted backup (e.g. after a reinstall),
/// or uploads an encrypted backup of the current key when no usable backup exists yet.
/// Key backup is best-effort: an older server without the `key_backups` table just skips it.
fn reconcile_identity(client: &mut Client, state: &mut State, password: &str) -> Result<()> {
    if state.identity.is_none() {
        state.identity = Some(Identity::load_existing().unwrap_or(Identity::load_or_create()?));
    }
    match client.get_key_backup() {
        Ok(Some(blob)) => {
            if let Ok(restored) = crypto::open_backup(&blob, password) {
                let local = state.identity.as_ref().map(Identity::public_b64);
                if local.as_deref() != Some(restored.public_b64().as_str()) && restored.save().is_ok() {
                    state.identity = Some(restored);
                }
            }
            return Ok(());
        }
        Ok(None) => {}
        // No key_backups table on this server: keep the local key, skip the backup.
        Err(_) => return Ok(()),
    }
    // No usable backup (first sign-in, or the password changed): store a fresh one if possible.
    if let Some(identity) = state.identity.as_ref() {
        if let Ok(sealed) = crypto::seal_backup(identity, password) {
            let _ = client.put_key_backup(&sealed);
        }
    }
    Ok(())
}

/// Returns the peer's published encryption key, fetching the profile when it is unknown or stale.
fn peer_key(client: &mut Client, state: &mut State, peer_id: &str) -> Result<String> {
    let known = state
        .contacts
        .iter()
        .find(|c| c.id == peer_id)
        .and_then(|c| c.public_key.clone())
        .filter(|k| !k.is_empty());
    if let Some(key) = known {
        return Ok(key);
    }
    let mut list = client.profiles(&[peer_id])?;
    let Some(profile) = list.pop() else {
        return Err("Contact profile is missing".into());
    };
    let key = profile.public_key.clone().filter(|k| !k.is_empty());
    if let Some(existing) = state.contacts.iter_mut().find(|c| c.id == peer_id) {
        *existing = profile;
    } else {
        state.contacts.push(profile);
    }
    key.ok_or_else(|| "This contact has no encryption key yet".into())
}

/// Seals a JSON payload end-to-end for `recipient` and stores only the ciphertext on the server.
/// Falls back to a normal message when encryption is not available (old server schema or a
/// contact that never published a key), so chatting never gets stuck on key errors.
fn send_sealed(client: &mut Client, state: &mut State, recipient: &str, payload: Value) -> Result<()> {
    let kind = payload["kind"].as_str().unwrap_or("text").to_owned();
    if state.e2ee {
        if let Ok(key) = peer_key(client, state, recipient) {
            if let Some(identity) = state.identity.as_ref() {
                if let Ok(envelope) = crypto::seal_envelope(identity, &key, &payload) {
                    match client.send_encrypted(recipient, &envelope) {
                        Ok(()) => return Ok(()),
                        Err(e) if kind == "text" => { let _ = e; }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
    }
    if kind == "text" {
        return client.send(recipient, payload["text"].as_str().unwrap_or(""));
    }
    if kind == "sticker" {
        // Sticker files are public by design, so a plain media message is fine here.
        let url = payload["url"].as_str().unwrap_or("");
        if !url.is_empty() {
            return client.send_media(recipient, "sticker", "", url, payload["meta"].clone());
        }
    }
    Err("Attachments need the updated server database (run supabase/schema.sql).".into())
}

fn opened_from_payload(v: &Value) -> Opened {
    Opened {
        kind: v["kind"].as_str().unwrap_or("text").to_owned(),
        text: v["text"].as_str().unwrap_or("").to_owned(),
        url: v["url"].as_str().filter(|u| !u.is_empty()).map(str::to_owned),
        key: v["key"].as_str().filter(|k| !k.is_empty()).map(str::to_owned),
        meta: v["meta"].clone(),
    }
}

/// The decrypted view of a message: new `enc` envelopes are opened, legacy plaintext rows pass through.
fn opened_for(state: &State, m: &Message) -> Opened {
    if m.kind == "enc" {
        if let Some(o) = state.opened.get(&m.id) {
            return o.clone();
        }
        return Opened {
            kind: "locked".into(),
            text: "Can't read this message on this device".into(),
            ..Default::default()
        };
    }
    Opened {
        kind: if m.kind.is_empty() { "text".into() } else { m.kind.clone() },
        text: m.body.clone(),
        url: m.media_url.clone(),
        key: None,
        meta: m.meta.clone(),
    }
}

/// Decrypts every encrypted message whose peer key is published and caches the result.
fn decrypt_messages(me_id: &str, state: &mut State) {
    let Some(identity) = state.identity.as_ref() else { return; };
    for m in &state.messages {
        if m.kind != "enc" || state.opened.contains_key(&m.id) {
            continue;
        }
        let peer = m.peer(me_id);
        let Some(pubkey) = state
            .contacts
            .iter()
            .find(|c| c.id == peer)
            .and_then(|c| c.public_key.clone())
            .filter(|k| !k.is_empty())
        else {
            continue;
        };
        if let Ok(payload) = crypto::open_envelope(identity, &pubkey, &m.body) {
            state.opened.insert(m.id, opened_from_payload(&payload));
        }
    }
}

fn stop_note(state: &mut State, ctx: &Ctx) {
    if let Some((_, stop)) = state.note_player.take() {
        stop.store(true, Ordering::Relaxed);
    }
    ctx.live.note_progress.store(0, Ordering::Relaxed);
    ui_call(ctx, |ui| {
        ui.set_note_playing(0);
        ui.set_note_progress(0.0);
        ui.set_note_video(slint::Image::default());
    });
}

fn refresh_packs(client: &mut Client, state: &mut State, ctx: &Ctx) -> Result<()> {
    if client.me.is_none() {
        return Ok(());
    }
    match client.my_packs() {
        Ok(packs) => {
            state.packs_ok = true;
            state.my_packs = packs;
            state.store_packs = client.store_packs().unwrap_or_default();
            state.installed = client.installed_packs().unwrap_or_default();
        }
        Err(_) => {
            // Older server without the sticker tables: hide the store until it is updated.
            state.packs_ok = false;
            state.my_packs.clear();
            state.store_packs.clear();
            state.installed.clear();
            state.stickers.clear();
            state.packs_loaded = true;
            return Ok(());
        }
    }

    let mut owners: Vec<String> = state.store_packs.iter().map(|p| p.owner.clone()).collect();
    owners.sort();
    owners.dedup();
    let missing: Vec<String> = owners.into_iter().filter(|id| !state.authors.contains_key(id)).collect();
    if !missing.is_empty() {
        if let Ok(list) = client.profiles_by_ids(&missing) {
            for p in list {
                state.authors.insert(p.id, p.username);
            }
        }
    }

    let covers: Vec<String> = state
        .my_packs
        .iter()
        .chain(state.store_packs.iter())
        .filter_map(|p| p.cover_url.clone())
        .collect();
    let cfg = client.config.clone();
    for url in covers {
        ensure_image(&mut state.cache, &cfg, &url, 160, &ctx.own, None);
    }

    let own: Vec<i64> = state.my_packs.iter().map(|p| p.id).collect();
    let mut wanted: Vec<i64> = own;
    for id in &state.installed {
        if !wanted.contains(id) {
            wanted.push(*id);
        }
    }
    if !wanted.is_empty() {
        let rows = client.stickers_for_packs(&wanted).unwrap_or_default();
        let mut map: HashMap<i64, Vec<Sticker>> = HashMap::new();
        for s in rows {
            map.entry(s.pack_id).or_default().push(s);
        }
        for id in &wanted {
            state.stickers.insert(*id, map.remove(id).unwrap_or_default());
        }
    }
    let sticker_urls: Vec<String> = wanted
        .iter()
        .filter_map(|id| state.stickers.get(id))
        .flatten()
        .map(|s| s.image_url.clone())
        .collect();
    for url in sticker_urls {
        ensure_image(&mut state.cache, &cfg, &url, 160, &ctx.own, None);
    }
    if let Some(list) = state.stickers.get(&state.selected_pack) {
        let urls: Vec<String> = list.iter().map(|s| s.image_url.clone()).collect();
        for url in urls {
            ensure_image(&mut state.cache, &cfg, &url, 160, &ctx.own, None);
        }
    }
    let known = |state: &State, id: i64| {
        state.my_packs.iter().any(|p| p.id == id) || state.store_packs.iter().any(|p| p.id == id)
    };
    if !known(state, state.selected_pack) {
        state.selected_pack = state
            .my_packs
            .first()
            .map(|p| p.id)
            .or_else(|| state.store_packs.first().map(|p| p.id))
            .unwrap_or(0);
    }
    state.packs_loaded = true;
    Ok(())
}

/// Detects optional server features once per session so the UI can hide what
/// the connected Supabase project does not have yet.
fn probe_features(client: &mut Client, state: &mut State) {
    if !state.calls_checked {
        state.calls_ok = client.calls_available();
        state.calls_checked = true;
    }
}

/// Remembers that everything currently loaded in `peer` has been seen and
/// persists it for unread badges across restarts.
fn mark_read(state: &mut State, peer: &str) {
    if peer.is_empty() {
        return;
    }
    let max_id = state
        .messages
        .iter()
        .filter(|m| m.sender == peer || m.recipient == peer)
        .map(|m| m.id)
        .max()
        .unwrap_or(0);
    let entry = state.last_read.entry(peer.to_owned()).or_insert(0);
    if max_id > *entry {
        *entry = max_id;
        let mut s = load_settings();
        s.last_read = state.last_read.clone();
        store_settings(&s);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle(
    client: &mut Client, state: &mut State, calls: &mut call::Manager,
    incoming: &mut Option<(String, String)>, last_signal: &mut i64, ctx: &Ctx, cmd: Cmd,
) -> Result<()> {
    if !state.packs_ok
        && matches!(
            &cmd,
            Cmd::SendSticker(_)
                | Cmd::OpenPack(_)
                | Cmd::TogglePublish(_)
                | Cmd::DeletePack(_)
                | Cmd::InstallPack(_)
                | Cmd::UninstallPack(_)
                | Cmd::CreatePack(..)
                | Cmd::DeleteSticker(_)
                | Cmd::EditorOpen(_)
                | Cmd::EditorPick
                | Cmd::EditorPreview { .. }
                | Cmd::EditorSave(_)
        )
    {
        return Err("Stickers need the updated server database (run supabase/schema.sql).".into());
    }
    if !state.packs_ok && matches!(&cmd, Cmd::StickerPanel(_) | Cmd::StoreOpen) {
        return Ok(());
    }
    match cmd {
        Cmd::Auth { register, email, password, username } => {
            calls.hangup();
            stop_note(state, ctx);
            if register {
                client.sign_up(&email, &password, &username)?;
            } else {
                client.sign_in(&email, &password)?;
            }
            *last_signal = -1;
            let last_read = std::mem::take(&mut state.last_read);
            *state = State::default();
            state.last_read = last_read;
            calls.refresh();
            // Both are best-effort: an older server without key tables must not
            // block sign-in — the app just works in plain-text mode there.
            reconcile_identity(client, state, &password)?;
            ensure_identity(client, state)?;
            probe_features(client, state);
            sync(client, state)?;
            refresh_packs(client, state, ctx)?;
            Ok(())
        }
        Cmd::Add(name) => {
            let found = client.find_user(&name)?;
            state.open = found.id.clone();
            if !state.contacts.iter().any(|c| c.id == found.id) {
                state.contacts.push(found);
            }
            let peer = state.open.clone();
            mark_read(state, &peer);
            Ok(())
        }
        Cmd::Open(id) => {
            state.open = id;
            let peer = state.open.clone();
            mark_read(state, &peer);
            Ok(())
        }
        Cmd::Send(text) => {
            let peer = state.open.clone();
            if peer.is_empty() {
                return Err("Select a chat first".into());
            }
            send_sealed(client, state, &peer, json!({"v": 1, "kind": "text", "text": text}))?;
            sync(client, state)
        }
        Cmd::Sync => {
            if client.me.is_none() && client.resume().is_err() {
                return Ok(());
            }
            probe_features(client, state);
            ensure_identity(client, state)?;
            if *last_signal < 0 && state.calls_ok {
                *last_signal = client.latest_signal_id().unwrap_or(0);
            }
            sync(client, state)?;
            if !state.packs_loaded {
                let _ = refresh_packs(client, state, ctx);
            }
            if state.calls_ok && poll_signals(client, calls, incoming, last_signal).is_err() {
                // Signaling is optional; a hiccup must not pop an error over the chat.
            }
            Ok(())
        }
        Cmd::SignOut => {
            calls.hangup();
            stop_note(state, ctx);
            if let Some(rec) = state.recording.take() {
                rec.stop.store(true, Ordering::Relaxed);
            }
            client.sign_out();
            *last_signal = -1;
            *state = State::default();
            Ok(())
        }
        Cmd::CallStart(with_video) => {
            if client.me.is_none() {
                return Err("Please sign in".into());
            }
            if !state.calls_ok {
                return Err("Calls need the updated server database (run supabase/schema.sql).".into());
            }
            if state.open.is_empty() {
                return Err("Select a chat first".into());
            }
            let cid = call_id();
            let name = state.contacts.iter().find(|c| c.id == state.open)
                .map(|c| c.username.clone()).unwrap_or_default();
            ui_call(ctx, move |ui| ui.set_call_peer(name.into()));
            calls.invite(state.open.clone(), cid, with_video);
            Ok(())
        }
        Cmd::CallAccept => {
            if let Some((from, cid)) = incoming.take() {
                calls.accept(from, cid);
            }
            Ok(())
        }
        Cmd::CallDecline => {
            if let Some((from, cid)) = incoming.take() {
                calls.decline(from, cid);
            }
            Ok(())
        }
        Cmd::CallEnd => {
            *incoming = None;
            calls.hangup();
            Ok(())
        }
        Cmd::CallSetMic(i) => {
            if let Some(name) = calls.mic_at(i) { calls.select_mic(name); }
            Ok(())
        }
        Cmd::CallSetSpeaker(i) => {
            if let Some(name) = calls.speaker_at(i) { calls.select_speaker(name); }
            Ok(())
        }
        Cmd::CallSetSource(i) => { calls.select_source(i); Ok(()) }
        Cmd::CallRefresh => { calls.refresh(); Ok(()) }
        Cmd::CallEvent(ev) => {
            match ev {
                call::Event::Signal { to, call_id, kind, payload } => {
                    client.signal(&to, &call_id, &kind, payload)?;
                }
                call::Event::Incoming { from, call_id } => {
                    *incoming = Some((from.clone(), call_id));
                    let name = state.contacts.iter().find(|c| c.id == from)
                        .map(|c| c.username.clone())
                        .unwrap_or_else(|| from.chars().take(8).collect());
                    ui_call(ctx, move |ui| {
                        ui.set_call_peer(name.into());
                        ui.set_call_status("Incoming call".into());
                    });
                }
                call::Event::Status(status) => {
                    ui_call(ctx, move |ui| ui.set_call_status(status.into()));
                }
                call::Event::Ended => {
                    *incoming = None;
                    calls.hangup();
                }
                call::Event::Error(msg) => {
                    calls.hangup();
                    return Err(msg);
                }
            }
            Ok(())
        }
        Cmd::PickPhoto => {
            #[cfg(target_os = "android")]
            return Err("Photo picking is not available on Android yet".into());
            #[cfg(not(target_os = "android"))]
            {
                if !state.e2ee {
                    return Err("Photos need the updated server database (run supabase/schema.sql).".into());
                }
                if state.open.is_empty() {
                    return Err("Select a chat first".into());
                }
                let Some(path) = media::pick_image_file() else { return Ok(()); };
                let bytes = fs::read(&path).map_err(|e| e.to_string())?;
                let prepared = media::prepare_photo(&bytes)?;
                let me = client.me.as_ref().map(|p| p.id.clone()).ok_or("Please sign in")?;
                let (sealed, key) = crypto::seal_blob(&prepared.bytes)?;
                let url = client.upload(&format!("photos/{me}/{}.bin", call_id()), &sealed, "application/octet-stream")?;
                let peer = state.open.clone();
                send_sealed(client, state, &peer, json!({
                    "v": 1, "kind": "photo", "text": "", "url": url, "key": key,
                    "meta": {"w": prepared.width, "h": prepared.height},
                }))?;
                sync(client, state)
            }
        }
        Cmd::RecordStart => {
            if !state.e2ee {
                return Err("Video notes need the updated server database (run supabase/schema.sql).".into());
            }
            if state.open.is_empty() {
                return Err("Select a chat first".into());
            }
            if state.recording.is_some() {
                return Ok(());
            }
            let stop = Arc::new(AtomicBool::new(false));
            let stop_thread = stop.clone();
            let preview = ctx.live.record.clone();
            let tx = ctx.own.clone();
            let join = thread::spawn(move || {
                let result = notes::record(stop_thread, preview);
                let _ = tx.send(Cmd::RecordReady(result));
            });
            state.recording = Some(RecorderState { stop, join: Some(join) });
            state.record_peer = state.open.clone();
            state.record_cancelled = false;
            ui_call(ctx, |ui| {
                ui.set_record_open(true);
                ui.set_has_record_video(false);
                ui.set_record_video(slint::Image::default());
            });
            Ok(())
        }
        Cmd::RecordStop => {
            if let Some(rec) = &state.recording {
                rec.stop.store(true, Ordering::Relaxed);
            }
            Ok(())
        }
        Cmd::RecordCancel => {
            state.record_cancelled = true;
            if let Some(rec) = &state.recording {
                rec.stop.store(true, Ordering::Relaxed);
            }
            ui_call(ctx, |ui| {
                ui.set_record_open(false);
                ui.set_has_record_video(false);
            });
            Ok(())
        }
        Cmd::RecordReady(res) => {
            let join = state.recording.take().and_then(|mut r| r.join.take());
            if let Some(j) = join {
                let _ = j.join();
            }
            ui_call(ctx, |ui| {
                ui.set_record_open(false);
                ui.set_has_record_video(false);
                ui.set_record_video(slint::Image::default());
            });
            let cancelled = std::mem::replace(&mut state.record_cancelled, false);
            match res {
                Ok(rec) if !cancelled && !state.record_peer.is_empty() => {
                    let me = client.me.as_ref().map(|p| p.id.clone()).ok_or("Please sign in")?;
                    let id = call_id();
                    let mut meta = json!({"w": rec.width, "h": rec.height, "dur_ms": rec.duration_ms});
                    if !rec.thumb_jpeg.is_empty() {
                        let (thumb_sealed, thumb_key) = crypto::seal_blob(&rec.thumb_jpeg)?;
                        let thumb_url = client.upload(
                            &format!("notes/{me}/{id}_thumb.bin"), &thumb_sealed, "application/octet-stream",
                        )?;
                        meta["thumb"] = json!(thumb_url);
                        meta["thumb_key"] = json!(thumb_key);
                    }
                    let (sealed, key) = crypto::seal_blob(&rec.bytes)?;
                    let url = client.upload(&format!("notes/{me}/{id}.bin"), &sealed, "application/octet-stream")?;
                    let peer = std::mem::take(&mut state.record_peer);
                    send_sealed(client, state, &peer, json!({
                        "v": 1, "kind": "video_note", "text": "", "url": url, "key": key, "meta": meta,
                    }))?;
                    sync(client, state)
                }
                Ok(_) => Ok(()),
                Err(e) => Err(e),
            }
        }
        Cmd::PlayNote(id) => {
            stop_note(state, ctx);
            let Some(msg) = state.messages.iter().find(|m| m.id == id) else { return Ok(()); };
            let op = opened_for(state, msg);
            if op.kind != "video_note" {
                return Ok(());
            }
            let Some(url) = op.url.clone() else { return Err("Video note has no media".into()); };
            let key = op.key.clone();
            let stop = Arc::new(AtomicBool::new(false));
            state.note_player = Some((id, stop.clone()));
            ctx.live.note_progress.store(0, Ordering::Relaxed);
            let config = client.config.clone();
            let frame = ctx.live.note.clone();
            let progress = ctx.live.note_progress.clone();
            let tx = ctx.own.clone();
            ui_call(ctx, move |ui| {
                ui.set_note_playing(id as i32);
                ui.set_note_progress(0.0);
            });
            thread::spawn(move || {
                let result = (|| -> Result<()> {
                    let bytes = kikya_core::fetch(&config, &url)?;
                    let plain = match key {
                        Some(k) => crypto::open_blob(&bytes, &k)?,
                        None => bytes,
                    };
                    notes::play(&plain, stop, frame, progress)
                })();
                let _ = tx.send(Cmd::NoteDone { id, error: result.err() });
            });
            Ok(())
        }
        Cmd::StopNote => {
            stop_note(state, ctx);
            Ok(())
        }
        Cmd::NoteDone { id, error } => {
            let current = state.note_player.as_ref().map(|(i, _)| *i);
            if current == Some(id) {
                state.note_player = None;
            }
            let playing_now = current.unwrap_or(0) as i32;
            let still_current = current == Some(id);
            ui_call(ctx, move |ui| {
                if still_current {
                    ui.set_note_playing(playing_now);
                    ui.set_note_progress(0.0);
                    ui.set_note_video(slint::Image::default());
                }
            });
            if let Some(e) = error {
                return Err(e);
            }
            Ok(())
        }
        Cmd::StickerPanel(open) => {
            if open {
                refresh_packs(client, state, ctx)?;
            }
            Ok(())
        }
        Cmd::SendSticker(id) => {
            if state.open.is_empty() {
                return Err("Select a chat first".into());
            }
            let Some(st) = state.stickers.values().flatten().find(|s| s.id == id).cloned() else {
                return Err("Sticker is no longer available".into());
            };
            let peer = state.open.clone();
            let payload = json!({
                "v": 1, "kind": "sticker", "text": "", "url": st.image_url,
                "emoji": st.emoji, "meta": {"pack": st.pack_id},
            });
            send_sealed(client, state, &peer, payload)?;
            sync(client, state)
        }
        Cmd::StoreOpen => refresh_packs(client, state, ctx),
        Cmd::OpenPack(id) => {
            let rows = client.pack_stickers(id)?;
            let cfg = client.config.clone();
            for s in &rows {
                ensure_image(&mut state.cache, &cfg, &s.image_url, 160, &ctx.own, None);
            }
            state.stickers.insert(id, rows);
            state.selected_pack = id;
            Ok(())
        }
        Cmd::TogglePublish(id) => {
            let Some(pack) = state.my_packs.iter().find(|p| p.id == id) else {
                return Err("Pack not found".into());
            };
            let new_state = !pack.published;
            if new_state {
                let count = state.stickers.get(&id).map_or(0, Vec::len);
                if count == 0 {
                    return Err("Add at least one sticker before publishing".into());
                }
            }
            client.update_pack(id, None, None, None, Some(new_state))?;
            refresh_packs(client, state, ctx)
        }
        Cmd::DeletePack(id) => {
            client.delete_pack(id)?;
            if state.selected_pack == id {
                state.selected_pack = 0;
            }
            state.stickers.remove(&id);
            refresh_packs(client, state, ctx)
        }
        Cmd::InstallPack(id) => {
            client.install_pack(id)?;
            refresh_packs(client, state, ctx)
        }
        Cmd::UninstallPack(id) => {
            client.uninstall_pack(id)?;
            refresh_packs(client, state, ctx)
        }
        Cmd::CreatePack(title, description) => {
            let id = client.create_pack(&title, &description)?;
            refresh_packs(client, state, ctx)?;
            state.selected_pack = id;
            state.stickers.insert(id, Vec::new());
            Ok(())
        }
        Cmd::DeleteSticker(id) => {
            let pack = state.stickers.iter().find_map(|(pack, list)| {
                list.iter().any(|s| s.id == id).then_some(*pack)
            });
            client.delete_sticker(id)?;
            if let Some(pack) = pack {
                let rows = client.pack_stickers(pack)?;
                state.stickers.insert(pack, rows);
            }
            refresh_packs(client, state, ctx)
        }
        Cmd::EditorOpen(pack_id) => {
            if !state.my_packs.iter().any(|p| p.id == pack_id) {
                return Err("You can only edit your own packs".into());
            }
            state.editor = Some(EditorState {
                pack_id,
                source: None,
                params: media::StickerParams { bg: 0.0, zoom: 100.0, outline: 0.0, circle: false },
            });
            ui_call(ctx, |ui| {
                ui.set_editor_open(true);
                ui.set_editor_has_source(false);
                ui.set_editor_image(slint::Image::default());
                ui.set_editor_bg(0.0);
                ui.set_editor_zoom(100.0);
                ui.set_editor_outline(0.0);
                ui.set_editor_circle(false);
            });
            Ok(())
        }
        Cmd::EditorPick => {
            #[cfg(target_os = "android")]
            return Err("Photo picking is not available on Android yet".into());
            #[cfg(not(target_os = "android"))]
            {
                if state.editor.is_none() {
                    return Ok(());
                }
                let Some(path) = media::pick_image_file() else { return Ok(()); };
                let bytes = fs::read(&path).map_err(|e| e.to_string())?;
                let rgba = media::load_rgba(&bytes, 1024)?;
                let raw = {
                    let ed = state.editor.as_mut().unwrap();
                    ed.source = Some(rgba);
                    media::raw_from_rgba(
                        &media::render_sticker(ed.source.as_ref().unwrap(), &ed.params, 260), 260,
                    )
                };
                ui_call(ctx, move |ui| {
                    ui.set_editor_has_source(true);
                    ui.set_editor_image(media::raw_to_slint(&raw));
                });
                Ok(())
            }
        }
        Cmd::EditorPreview { bg, zoom, outline, circle } => {
            let raw = if let Some(ed) = state.editor.as_mut() {
                ed.params = media::StickerParams { bg, zoom, outline, circle };
                ed.source.as_ref().map(|src| {
                    media::raw_from_rgba(&media::render_sticker(src, &ed.params, 260), 260)
                })
            } else {
                None
            };
            if let Some(raw) = raw {
                ui_call(ctx, move |ui| ui.set_editor_image(media::raw_to_slint(&raw)));
            }
            Ok(())
        }
        Cmd::EditorSave(emoji) => {
            let (pack_id, source, params) = match &state.editor {
                Some(ed) => (ed.pack_id, ed.source.clone(), ed.params),
                None => return Ok(()),
            };
            let Some(source) = source else {
                return Err("Choose a photo for the sticker first".into());
            };
            let img = media::render_sticker(&source, &params, 512);
            let png = media::encode_png(&img)?;
            let me = client.me.as_ref().map(|p| p.id.clone()).ok_or("Please sign in")?;
            let url = client.upload(&format!("stickers/{me}/{}.png", call_id()), &png, "image/png")?;
            client.add_sticker(pack_id, &url, emoji.trim(), 0)?;
            let needs_cover = state.my_packs.iter().find(|p| p.id == pack_id).is_some_and(|p| p.cover_url.is_none());
            if needs_cover {
                client.update_pack(pack_id, None, None, Some(&url), None)?;
            }
            state.editor = None;
            state.selected_pack = pack_id;
            refresh_packs(client, state, ctx)?;
            let rows = client.pack_stickers(pack_id)?;
            let cfg = client.config.clone();
            for s in &rows {
                ensure_image(&mut state.cache, &cfg, &s.image_url, 160, &ctx.own, None);
            }
            state.stickers.insert(pack_id, rows);
            ui_call(ctx, |ui| ui.set_editor_open(false));
            Ok(())
        }
        Cmd::EditorClose => {
            state.editor = None;
            ui_call(ctx, |ui| ui.set_editor_open(false));
            Ok(())
        }
        Cmd::MediaReady { url, image } => {
            state.cache.insert(url, image);
            Ok(())
        }
        Cmd::SaveSettings { accent, dark, wallpaper, chat_font, compact } => {
            let mut s = load_settings();
            s.accent = accent.clamp(0, 7);
            s.dark = dark;
            s.wallpaper = wallpaper.clamp(0, 5);
            s.chat_font = chat_font.clamp(12.0, 18.0);
            s.compact = compact;
            store_settings(&s);
            Ok(())
        }
        Cmd::SearchPeople(query) => {
            if client.me.is_none() {
                state.people.clear();
                return Ok(());
            }
            state.searching = true;
            let result = client.search_users(&query);
            state.searching = false;
            match result {
                Ok(list) => {
                    state.people = list;
                    Ok(())
                }
                Err(e) => {
                    state.people.clear();
                    Err(e)
                }
            }
        }
        Cmd::OpenPerson(id) => {
            let found = match state.people.iter().find(|p| p.id == id).cloned() {
                Some(p) => Some(p),
                None => client.profiles(&[id.as_str()])?.into_iter().next(),
            };
            let Some(profile) = found else { return Err("Profile not found".into()); };
            if !state.contacts.iter().any(|c| c.id == profile.id) {
                state.contacts.push(profile.clone());
            }
            state.open = profile.id;
            let peer = state.open.clone();
            mark_read(state, &peer);
            Ok(())
        }
        Cmd::Setup(..) | Cmd::UpdateCheck | Cmd::UpdateInstall | Cmd::UpdateEvent(_) => Ok(()),
    }
}

fn poll_signals(
    client: &mut Client, calls: &mut call::Manager,
    incoming: &mut Option<(String, String)>, last_signal: &mut i64,
) -> Result<()> {
    let Some(me) = client.me.clone() else { return Ok(()) };
    let signals = client.signals(*last_signal)?;
    for s in &signals {
        *last_signal = (*last_signal).max(s.id);
        // Only signals addressed to me by someone else.
        if s.from_user == me.id || s.to_user != me.id {
            continue;
        }
        if let Some((_, cid)) = incoming.as_ref() {
            if *cid == s.call_id && (s.kind == "hangup" || s.kind == "reject") {
                *incoming = None;
                let ui = calls.ui().clone();
                let _ = ui.upgrade_in_event_loop(|ui| ui.set_call_status("".into()));
                continue;
            }
        }
        if calls.handle(s) && s.kind == "invite" && incoming.is_none() {
            *incoming = Some((s.from_user.clone(), s.call_id.clone()));
        }
    }
    Ok(())
}

fn sync(client: &mut Client, state: &mut State) -> Result<()> {
    let Some(me) = client.me.clone() else { return Ok(()) };
    state.messages = client.messages()?;
    let mut unknown: Vec<&str> = state.messages.iter().map(|m| m.peer(&me.id)).collect();
    unknown.sort_unstable();
    unknown.dedup();
    unknown.retain(|id| !state.contacts.iter().any(|c| c.id == *id));
    if !unknown.is_empty() {
        state.contacts.extend(client.profiles(&unknown)?);
    }
    // Contacts added before they published a key: refresh their profile once.
    let missing_keys: Vec<String> = state
        .contacts
        .iter()
        .filter(|c| c.public_key.as_deref().unwrap_or("").is_empty())
        .map(|c| c.id.clone())
        .collect();
    if !missing_keys.is_empty() {
        if let Ok(list) = client.profiles_by_ids(&missing_keys) {
            for p in list {
                if let Some(existing) = state.contacts.iter_mut().find(|c| c.id == p.id) {
                    *existing = p;
                }
            }
        }
    }
    decrypt_messages(&me.id, state);
    // If some envelopes still do not open, the peer may have reinstalled (new key): refresh keys.
    let mut unresolved: Vec<String> = Vec::new();
    for m in &state.messages {
        if m.kind == "enc" && !state.opened.contains_key(&m.id) {
            let peer = m.peer(&me.id).to_owned();
            if !unresolved.contains(&peer) {
                unresolved.push(peer);
            }
        }
    }
    if !unresolved.is_empty() {
        if let Ok(list) = client.profiles_by_ids(&unresolved) {
            let mut changed = false;
            for p in list {
                if let Some(existing) = state.contacts.iter_mut().find(|c| c.id == p.id) {
                    if existing.public_key != p.public_key {
                        changed = true;
                    }
                    *existing = p;
                }
            }
            if changed {
                decrypt_messages(&me.id, state);
            }
        }
    }
    let open = state.open.clone();
    mark_read(state, &open);
    Ok(())
}

fn time(stamp: &str) -> String {
    DateTime::parse_from_rfc3339(stamp)
        .map(|t| t.with_timezone(&Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

/// "Today" / "Yesterday" / DD.MM.YYYY for day separators in a chat.
fn day_label(stamp: &str) -> String {
    let Ok(t) = DateTime::parse_from_rfc3339(stamp) else { return String::new() };
    let local = t.with_timezone(&Local);
    let today = Local::now().date_naive();
    let date = local.date_naive();
    if date == today {
        "Today".into()
    } else if Some(date) == today.pred_opt() {
        "Yesterday".into()
    } else {
        local.format("%d.%m.%Y").to_string()
    }
}

fn fmt_duration(ms: u64) -> String {
    let secs = ms / 1000;
    format!("0:{:02}", secs)
}

fn initial(name: &str) -> SharedString {
    name.chars().take(1).collect::<String>().to_uppercase().into()
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn message_preview(state: &State, m: &Message) -> String {
    let op = opened_for(state, m);
    match op.kind.as_str() {
        "photo" => "Photo".into(),
        "video_note" => "Video note".into(),
        "sticker" => "Sticker".into(),
        "locked" => "Encrypted message".into(),
        _ => op.text.replace('\n', " "),
    }
}

struct BubbleData { id: i32, text: String, time: String, mine: bool, kind: String, image: Option<RawImage>, meta: String }
struct PackData { id: i32, title: String, description: String, author: String, cover: Option<RawImage>, installed: bool, mine: bool, published: bool }
struct StickerData { id: i32, pack: i32, image: Option<RawImage> }

fn show(ui: &Weak<MainWindow>, client: Option<&Client>, state: &mut State, own: &Sender<Cmd>) {
    let configured = client.is_some();
    let me = client.and_then(|c| c.me.clone());
    let my_id = me.as_ref().map_or("", |p| p.id.as_str()).to_owned();
    let cfg = client.map(|c| c.config.clone());

    // Start downloading (and decrypting) images that are visible right now.
    if let Some(cfg) = &cfg {
        let mut needed: Vec<(String, u32, Option<String>)> = Vec::new();
        for m in state.messages.iter().filter(|m| m.peer(&my_id) == state.open) {
            let op = opened_for(state, m);
            match op.kind.as_str() {
                "photo" => {
                    if let Some(u) = op.url {
                        needed.push((u, 720, op.key.clone()));
                    }
                }
                "sticker" => {
                    if let Some(u) = op.url {
                        needed.push((u, 160, None));
                    }
                }
                "video_note" => {
                    if let Some(u) = op.meta["thumb"].as_str() {
                        let tk = op.meta["thumb_key"].as_str().map(str::to_owned);
                        needed.push((u.to_owned(), 320, tk));
                    }
                }
                _ => {}
            }
        }
        for (url, size, key) in needed {
            ensure_image(&mut state.cache, cfg, &url, size, own, key);
        }
    }

    // Newest conversation first; freshly added contacts on top.
    let last_read = &state.last_read;
    let mut chats: Vec<(i64, Contact)> = state.contacts.iter().map(|c| {
        let last = state.messages.iter().rev().find(|m| m.peer(&my_id) == c.id);
        let preview = last.map_or_else(|| "Say hello 👋".to_owned(), |m| message_preview(state, m));
        let seen = last_read.get(&c.id).copied().unwrap_or(0);
        let unread = state
            .messages
            .iter()
            .filter(|m| m.sender == c.id && m.id > seen)
            .count()
            .min(99) as i32;
        (last.map_or(i64::MAX, |m| m.id), Contact {
            id: c.id.as_str().into(),
            name: c.username.as_str().into(),
            initial: initial(&c.username),
            preview: preview.into(),
            time: last.map_or_else(String::new, |m| time(&m.created_at)).into(),
            unread,
        })
    }).collect();
    chats.sort_by_key(|c| std::cmp::Reverse(c.0));
    let contacts: Vec<Contact> = chats.into_iter().map(|c| c.1).collect();

    let raw = |url: Option<&str>| -> Option<RawImage> {
        url.and_then(|u| state.cache.get(u)).and_then(|o| o.clone())
    };

    let mut bubbles: Vec<BubbleData> = Vec::new();
    let mut last_day = String::new();
    for m in state.messages.iter().filter(|m| m.peer(&my_id) == state.open) {
        let day = day_label(&m.created_at);
        if !day.is_empty() && day != last_day {
            last_day = day.clone();
            bubbles.push(BubbleData {
                id: -(bubbles.len() as i32 + 1),
                text: day,
                time: String::new(),
                mine: false,
                kind: "day".into(),
                image: None,
                meta: String::new(),
            });
        }
        let op = opened_for(state, m);
        let kind = op.kind.as_str();
        let url = match kind {
            "photo" | "sticker" => op.url.as_deref(),
            "video_note" => op.meta["thumb"].as_str(),
            _ => None,
        };
        let meta = if kind == "video_note" {
            fmt_duration(op.meta["dur_ms"].as_u64().unwrap_or(0))
        } else {
            String::new()
        };
        bubbles.push(BubbleData {
            id: m.id as i32,
            text: op.text.clone(),
            time: time(&m.created_at),
            mine: m.sender == my_id,
            kind: kind.to_owned(),
            image: raw(url),
            meta,
        });
    }

    let people_items: Vec<(String, String, String)> = state
        .people
        .iter()
        .map(|p| (p.id.clone(), p.username.clone(), initial(&p.username).to_string()))
        .collect();

    let pack_item = |p: &StickerPack, mine: bool| -> PackData {
        PackData {
            id: p.id as i32,
            title: p.title.clone(),
            description: p.description.clone(),
            author: state.authors.get(&p.owner).cloned().unwrap_or_else(|| "unknown".into()),
            cover: raw(p.cover_url.as_deref()),
            installed: state.installed.contains(&p.id),
            mine,
            published: p.published,
        }
    };
    let store_items: Vec<PackData> = state.store_packs.iter().map(|p| pack_item(p, p.owner == my_id)).collect();
    let my_items: Vec<PackData> = state.my_packs.iter().map(|p| pack_item(p, true)).collect();

    let sticker_item = |s: &Sticker| -> StickerData {
        StickerData { id: s.id as i32, pack: s.pack_id as i32, image: raw(Some(&s.image_url)) }
    };
    let pack_stickers: Vec<StickerData> = state
        .stickers
        .get(&state.selected_pack)
        .map(|list| list.iter().map(sticker_item).collect())
        .unwrap_or_default();

    let mut send_stickers: Vec<StickerData> = Vec::new();
    let mut seen: Vec<i64> = Vec::new();
    let mut packs: Vec<i64> = state.my_packs.iter().map(|p| p.id).collect();
    for id in &state.installed {
        if !packs.contains(id) {
            packs.push(*id);
        }
    }
    for pack in packs {
        if !seen.contains(&pack) {
            seen.push(pack);
            if let Some(list) = state.stickers.get(&pack) {
                send_stickers.extend(list.iter().map(sticker_item));
            }
        }
    }

    let sel = state
        .my_packs
        .iter()
        .find(|p| p.id == state.selected_pack)
        .map(|p| (p, true))
        .or_else(|| state.store_packs.iter().find(|p| p.id == state.selected_pack).map(|p| (p, false)));
    let (sel_title, sel_desc, sel_author, sel_mine, sel_published, sel_installed) = match sel {
        Some((p, mine)) => (
            p.title.clone(),
            p.description.clone(),
            state.authors.get(&p.owner).cloned().unwrap_or_else(|| "unknown".into()),
            mine,
            p.published,
            state.installed.contains(&p.id),
        ),
        None => (String::new(), String::new(), String::new(), false, false, false),
    };

    let active: SharedString = state.open.as_str().into();
    let name: SharedString = state.contacts.iter()
        .find(|c| c.id == state.open)
        .map_or("", |c| &c.username)
        .into();
    let my_name: SharedString = me.map_or_else(String::new, |p| p.username).into();
    let signed_in = !my_id.is_empty();
    let selected_pack = state.selected_pack as i32;
    let (encrypted, media_ok, stickers_ok, calls_ok) =
        (state.e2ee, state.e2ee, state.packs_ok, state.calls_ok);

    // Slint images are not Send: build every model on the UI thread from sendable raw pixels.
    let _ = ui.upgrade_in_event_loop(move |ui| {
        let bubbles: Vec<Bubble> = bubbles.into_iter().map(|b| {
            let has_image = b.image.is_some();
            let image = b.image.as_ref().map(media::raw_to_slint).unwrap_or_default();
            Bubble {
                id: b.id, text: b.text.into(), time: b.time.into(), mine: b.mine,
                kind: b.kind.into(), image, has_image, meta: b.meta.into(),
            }
        }).collect();
        let packs = |items: Vec<PackData>| -> Vec<PackItem> {
            items.into_iter().map(|p| {
                let has_cover = p.cover.is_some();
                let cover = p.cover.as_ref().map(media::raw_to_slint).unwrap_or_default();
                PackItem {
                    id: p.id, title: p.title.into(), description: p.description.into(),
                    author: p.author.into(), cover, has_cover, installed: p.installed,
                    mine: p.mine, published: p.published,
                }
            }).collect()
        };
        let stickers = |items: Vec<StickerData>| -> Vec<StickerItem> {
            items.into_iter().map(|s| {
                let has_image = s.image.is_some();
                let image = s.image.as_ref().map(media::raw_to_slint).unwrap_or_default();
                StickerItem { id: s.id, pack: s.pack, image, has_image }
            }).collect()
        };
        let people = people_items.into_iter().map(|(id, name, initial)| Person {
            id: id.into(),
            name: name.into(),
            initial: initial.into(),
        }).collect();
        ui.set_configured(configured);
        ui.set_my_name(my_name);
        ui.set_contacts(model(contacts));
        ui.set_messages(model(bubbles));
        ui.set_peer_initial(initial(&name));
        ui.set_peer_name(name);
        ui.set_active(active);
        ui.set_busy(false);
        ui.set_people(model(people));
        ui.set_encrypted(encrypted);
        ui.set_media_ok(media_ok);
        ui.set_stickers_ok(stickers_ok);
        ui.set_calls_ok(calls_ok);
        ui.set_store_packs(model(packs(store_items)));
        ui.set_my_packs(model(packs(my_items)));
        ui.set_pack_stickers(model(stickers(pack_stickers)));
        ui.set_send_stickers(model(stickers(send_stickers)));
        ui.set_selected_pack_id(selected_pack);
        ui.set_selected_pack_title(sel_title.into());
        ui.set_selected_pack_desc(sel_desc.into());
        ui.set_selected_pack_author(sel_author.into());
        ui.set_selected_pack_mine(sel_mine);
        ui.set_selected_pack_published(sel_published);
        ui.set_selected_pack_installed(sel_installed);
        if !signed_in {
            ui.set_store_open(false);
            ui.set_stickers_open(false);
            ui.set_editor_open(false);
            ui.set_record_open(false);
            ui.set_note_playing(0);
        }
    });
}
