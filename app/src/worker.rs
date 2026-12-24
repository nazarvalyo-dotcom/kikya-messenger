//! Background thread: all network and media work, so the UI never blocks.
use crate::{call, Bubble, Contact, MainWindow};
use chrono::{DateTime, Local, Utc};
use kikya_core::{data_dir, realtime, Client, Config, Message, Profile, Result};
use slint::{ModelRc, SharedString, VecModel, Weak};
use std::{
    fs,
    sync::{mpsc::{channel, Sender}, Arc, Mutex},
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
}

#[derive(Default)]
struct State {
    contacts: Vec<Profile>,
    messages: Vec<Message>,
    open: String,
}

fn saved_config() -> Option<Config> {
    let file = fs::read(data_dir().join("config.json")).ok();
    file.and_then(|b| serde_json::from_slice(&b).ok()).or_else(|| {
        // Builds shared with friends can have the project baked in.
        Some(Config {
            url: option_env!("KIKYA_SUPABASE_URL")?.into(),
            key: option_env!("KIKYA_SUPABASE_KEY")?.into(),
        })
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
    thread::spawn(move || {
        let token = Arc::new(Mutex::new(String::new()));
        let mut client: Option<Client> = None;
        let mut state = State::default();
        let mut calls = call::Manager::new(ui.clone(), own.clone());
        calls.refresh();

        // Delivers live camera/screen preview and remote video to Slint at ~16 fps.
        {
            let frame_ui = ui.clone();
            let local = calls.local_frame.clone();
            let remote = calls.remote_frame.clone();
            thread::spawn(move || {
                let (mut seen_l, mut seen_r) = (0u64, 0u64);
                loop {
                    let l = local.latest(&mut seen_l);
                    let r = remote.latest(&mut seen_r);
                    if l.is_some() || r.is_some() {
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
                        });
                    }
                    thread::sleep(Duration::from_millis(60));
                }
            });
        }
        // -1 means "not initialised yet"; on sign-in/startup it is baselined to the newest signal id.
        let mut last_signal: i64 = -1;
        let mut signal_poll = Instant::now();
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
        show(&ui, client.as_ref(), &state);

        for cmd in rx {
            let background = matches!(cmd, Cmd::Sync);
            let _ = ui.upgrade_in_event_loop(move |ui| ui.set_busy(!background));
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
                cmd => match client.as_mut() {
                    Some(c) => handle(c, &mut state, &mut calls, &mut incoming, &mut last_signal, cmd),
                    None => Ok(()),
                },
            };
            if let (Some(c), Ok(mut t)) = (&client, token.lock()) {
                t.clone_from(&c.token);
            }
            show(&ui, client.as_ref(), &state);
            // A background sync must not erase the error of the user's last action.
            if !background || result.is_err() {
                let error = SharedString::from(result.err().unwrap_or_default());
                let _ = ui.upgrade_in_event_loop(move |ui| ui.set_error(error));
            }
            if signal_poll.elapsed() >= Duration::from_millis(1500) {
                signal_poll = Instant::now();
                if let Some(c) = client.as_mut() {
                    let _ = poll_signals(c, &mut calls, &mut incoming, &mut last_signal);
                }
            }
            if cleanup.elapsed() >= Duration::from_secs(180) {
                cleanup = Instant::now();
                if let Some(c) = client.as_mut() {
                    let cutoff = (Utc::now() - chrono::Duration::minutes(5)).to_rfc3339();
                    c.clear_signals(&cutoff);
                }
            }
        }
    });
    tx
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

#[allow(clippy::too_many_arguments)]
fn handle(
    client: &mut Client, state: &mut State, calls: &mut call::Manager,
    incoming: &mut Option<(String, String)>, last_signal: &mut i64, cmd: Cmd,
) -> Result<()> {
    match cmd {
        Cmd::Auth { register, email, password, username } => {
            calls.hangup();
            if register {
                client.sign_up(&email, &password, &username)?;
            } else {
                client.sign_in(&email, &password)?;
            }
            *last_signal = -1;
            *state = State::default();
            calls.refresh();
            sync(client, state)
        }
        Cmd::Add(name) => {
            let found = client.find_user(&name)?;
            state.open = found.id.clone();
            if !state.contacts.iter().any(|c| c.id == found.id) {
                state.contacts.push(found);
            }
            Ok(())
        }
        Cmd::Open(id) => {
            state.open = id;
            Ok(())
        }
        Cmd::Send(text) => {
            client.send(&state.open, &text)?;
            sync(client, state)
        }
        Cmd::Sync => {
            if client.me.is_none() && client.resume().is_err() {
                return Ok(());
            }
            if *last_signal < 0 {
                *last_signal = client.latest_signal_id().unwrap_or(0);
            }
            sync(client, state)?;
            poll_signals(client, calls, incoming, last_signal)
        }
        Cmd::SignOut => {
            calls.hangup();
            client.sign_out();
            *last_signal = -1;
            *state = State::default();
            Ok(())
        }
        Cmd::CallStart(with_video) => {
            if client.me.is_none() {
                return Err("Please sign in".into());
            }
            if state.open.is_empty() {
                return Err("Select a chat first".into());
            }
            let cid = call_id();
            let name = state.contacts.iter().find(|c| c.id == state.open)
                .map(|c| c.username.clone()).unwrap_or_default();
            let ui = calls.ui().clone();
            let _ = ui.upgrade_in_event_loop(move |ui| ui.set_call_peer(name.into()));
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
                    let ui = calls.ui().clone();
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        ui.set_call_peer(name.into());
                        ui.set_call_status("Incoming call".into());
                    });
                }
                call::Event::Status(status) => {
                    let ui = calls.ui().clone();
                    let _ = ui.upgrade_in_event_loop(move |ui| ui.set_call_status(status.into()));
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
        Cmd::Setup(..) => Ok(()),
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
    Ok(())
}

fn time(stamp: &str) -> String {
    DateTime::parse_from_rfc3339(stamp)
        .map(|t| t.with_timezone(&Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

fn initial(name: &str) -> SharedString {
    name.chars().take(1).collect::<String>().to_uppercase().into()
}

fn show(ui: &Weak<MainWindow>, client: Option<&Client>, state: &State) {
    let configured = client.is_some();
    let me = client.and_then(|c| c.me.clone());
    let my_id = me.as_ref().map_or("", |p| p.id.as_str());

    // Newest conversation first; freshly added contacts on top.
    let mut chats: Vec<(i64, Contact)> = state.contacts.iter().map(|c| {
        let last = state.messages.iter().rev().find(|m| m.peer(my_id) == c.id);
        (last.map_or(i64::MAX, |m| m.id), Contact {
            id: c.id.as_str().into(),
            name: c.username.as_str().into(),
            initial: initial(&c.username),
            preview: last.map_or("Say hello", |m| &m.body).replace('\n', " ").into(),
            time: last.map_or_else(String::new, |m| time(&m.created_at)).into(),
        })
    }).collect();
    chats.sort_by_key(|c| std::cmp::Reverse(c.0));
    let contacts: Vec<Contact> = chats.into_iter().map(|c| c.1).collect();

    let bubbles: Vec<Bubble> = state.messages.iter()
        .filter(|m| m.peer(my_id) == state.open)
        .map(|m| Bubble {
            text: m.body.as_str().into(),
            time: time(&m.created_at).into(),
            mine: m.sender == my_id,
        })
        .collect();
    let active: SharedString = state.open.as_str().into();
    let name: SharedString = state.contacts.iter()
        .find(|c| c.id == state.open)
        .map_or("", |c| &c.username)
        .into();
    let my_name: SharedString = me.map_or_else(String::new, |p| p.username).into();

    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_configured(configured);
        ui.set_my_name(my_name);
        ui.set_contacts(ModelRc::new(VecModel::from(contacts)));
        ui.set_messages(ModelRc::new(VecModel::from(bubbles)));
        ui.set_peer_initial(initial(&name));
        ui.set_peer_name(name);
        ui.set_active(active);
        ui.set_busy(false);
    });
}
