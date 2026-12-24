//! Background thread: all network work, so the UI never blocks.
use crate::{Bubble, Contact, MainWindow};
use chrono::{DateTime, Local};
use kikya_core::{data_dir, realtime, Client, Config, Message, Profile, Result};
use slint::{ModelRc, SharedString, VecModel, Weak};
use std::{fs, sync::{mpsc::{channel, Sender}, Arc, Mutex}, thread};

pub enum Cmd {
    Setup(String, String),
    Auth { register: bool, email: String, password: String, username: String },
    Add(String),
    Open(String),
    Send(String),
    Sync,
    SignOut,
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

pub fn start(ui: Weak<MainWindow>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    let own = tx.clone();
    thread::spawn(move || {
        let token = Arc::new(Mutex::new(String::new()));
        let mut client: Option<Client> = None;
        let mut state = State::default();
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
                    }
                    saved
                }
                cmd => match client.as_mut() {
                    Some(c) => handle(c, &mut state, cmd),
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
        }
    });
    tx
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

fn handle(client: &mut Client, state: &mut State, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Auth { register, email, password, username } => {
            if register {
                client.sign_up(&email, &password, &username)?;
            } else {
                client.sign_in(&email, &password)?;
            }
            *state = State::default();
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
            sync(client, state)
        }
        Cmd::SignOut => {
            client.sign_out();
            *state = State::default();
            Ok(())
        }
        Cmd::Setup(..) => Ok(()),
    }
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
