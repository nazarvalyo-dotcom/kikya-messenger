//! Logic shared by all platforms: Supabase accounts, messages and realtime.
pub mod realtime;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fs, path::PathBuf, time::Duration};

pub type Result<T> = std::result::Result<T, String>;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Config {
    pub url: String,
    pub key: String,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Profile {
    pub id: String,
    pub username: String,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Message {
    pub id: i64,
    pub sender: String,
    pub recipient: String,
    pub body: String,
    pub created_at: String,
}

impl Message {
    pub fn peer<'a>(&'a self, me: &str) -> &'a str {
        if self.sender == me { &self.recipient } else { &self.sender }
    }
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

    fn request(&self, path: &str, body: Option<&Value>) -> Result<(u16, String)> {
        let url = format!("{}{path}", self.config.url);
        let bearer = if self.token.is_empty() { &self.config.key } else { &self.token };
        let auth = format!("Bearer {bearer}");
        let response = match body {
            None => self.agent.get(&url)
                .header("apikey", &self.config.key)
                .header("Authorization", &auth)
                .call(),
            Some(body) => self.agent.post(&url)
                .header("apikey", &self.config.key)
                .header("Authorization", &auth)
                .header("Content-Type", "application/json")
                .send(body.to_string()),
        };
        let mut response = response.map_err(|e| format!("Network error: {e}"))?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().map_err(|e| e.to_string())?;
        Ok((status, text))
    }

    /// Sends the request, refreshing an expired session once.
    fn call(&mut self, path: &str, body: Option<Value>) -> Result<String> {
        let (mut status, mut text) = self.request(path, body.as_ref())?;
        if status == 401 && self.me.is_some() {
            self.resume()?;
            (status, text) = self.request(path, body.as_ref())?;
        }
        if status < 300 {
            return Ok(text);
        }
        let v: Value = serde_json::from_str(&text).unwrap_or_default();
        Err(["msg", "message", "error_description", "error"]
            .iter()
            .find_map(|k| v[*k].as_str())
            .map_or_else(|| format!("Server error {status}"), str::to_owned))
    }

    fn get<T: DeserializeOwned>(&mut self, path: &str) -> Result<T> {
        serde_json::from_str(&self.call(path, None)?).map_err(|e| e.to_string())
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
        fs::write(Self::session_file(), refresh).map_err(|e| e.to_string())?;
        let found: Vec<Profile> = self.get(&format!("/rest/v1/profiles?id=eq.{id}"))?;
        self.me = Some(found.into_iter().next().ok_or("Profile is missing: run schema.sql")?);
        Ok(())
    }

    pub fn sign_up(&mut self, email: &str, password: &str, username: &str) -> Result<()> {
        if !valid_username(username) {
            return Err("Username: 3-20 characters, a-z, 0-9 or _".into());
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
        let body = json!({"refresh_token": refresh});
        let (status, text) = self.request("/auth/v1/token?grant_type=refresh_token", Some(&body))?;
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
        self.get(&format!("/rest/v1/profiles?id=in.({})", ids.join(",")))
    }

    /// The latest 500 messages of this account, oldest first.
    pub fn messages(&mut self) -> Result<Vec<Message>> {
        let mut list: Vec<Message> = self.get("/rest/v1/messages?order=id.desc&limit=500")?;
        list.reverse();
        Ok(list)
    }

    pub fn send(&mut self, recipient: &str, text: &str) -> Result<()> {
        let body = json!({"recipient": recipient, "body": text});
        self.call("/rest/v1/messages", Some(body)).map(drop)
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
