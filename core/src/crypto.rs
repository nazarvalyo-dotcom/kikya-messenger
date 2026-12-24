//! End-to-end encryption for message envelopes and media blobs.
//!
//! Only vetted primitives are used: X25519 key agreement + XSalsa20-Poly1305 (NaCl `crypto_box`)
//! for per-message envelopes and XSalsa20-Poly1305 (`crypto_secretbox`) with a fresh random key
//! for media blobs. There is no custom cryptography here.
use crate::{data_dir, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use crypto_box::{
    aead::{rand_core::RngCore, Aead, AeadCore, OsRng},
    PublicKey, SalsaBox, SecretKey,
};
use crypto_secretbox::{aead::KeyInit, XSalsa20Poly1305};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};

const ENVELOPE_PREFIX: &str = "k1:";
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;

/// This device's long-term X25519 identity key.
pub struct Identity {
    secret: SecretKey,
}

impl Identity {
    fn file() -> PathBuf {
        data_dir().join("identity.key")
    }

    pub fn generate() -> Self {
        Self { secret: SecretKey::generate(&mut OsRng) }
    }

    pub fn from_b64(s: &str) -> Result<Self> {
        let bytes = B64.decode(s.trim()).map_err(|_| "Invalid identity key".to_owned())?;
        let arr: [u8; 32] = bytes.try_into().map_err(|_| "Invalid identity key".to_owned())?;
        Ok(Self { secret: SecretKey::from(arr) })
    }

    pub fn secret_b64(&self) -> String {
        B64.encode(self.secret.to_bytes())
    }

    pub fn public_b64(&self) -> String {
        B64.encode(self.public_bytes())
    }

    pub fn public_bytes(&self) -> [u8; 32] {
        *self.secret.public_key().as_bytes()
    }

    /// Persists the identity key into the app data folder (0600 on Unix).
    pub fn save(&self) -> Result<()> {
        let path = Self::file();
        fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
        fs::write(&path, self.secret_b64()).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    /// Loads the device identity key, creating and saving a new one on first run.
    pub fn load_or_create() -> Result<Self> {
        if let Some(id) = Self::load_existing() {
            return Ok(id);
        }
        let id = Self::generate();
        id.save()?;
        Ok(id)
    }

    pub fn load_existing() -> Option<Self> {
        fs::read_to_string(Self::file()).ok().and_then(|t| Self::from_b64(&t).ok())
    }
}

fn random_salt() -> [u8; 16] {
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    salt
}

/// Derives a 256-bit backup key from the account password using Argon2id (default parameters).
fn derive_backup_key(password: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let mut out = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::default())
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .map_err(|_| "Key derivation failed".to_owned())?;
    Ok(out)
}

/// Encrypts the identity key with a password-derived key so it can be restored after a reinstall.
/// The server stores only this authenticated ciphertext blob.
pub fn seal_backup(identity: &Identity, password: &str) -> Result<String> {
    let salt = random_salt();
    let key = derive_backup_key(password, &salt)?;
    let cipher = XSalsa20Poly1305::new(&crypto_secretbox::Key::from(key));
    let nonce = XSalsa20Poly1305::generate_nonce(&mut OsRng);
    let ct = cipher
        .encrypt(&nonce, identity.secret_b64().as_bytes())
        .map_err(|_| "Backup encryption failed".to_owned())?;
    let mut data = Vec::with_capacity(NONCE_LEN + ct.len());
    data.extend_from_slice(&nonce);
    data.extend_from_slice(&ct);
    let envelope = json!({"v": 1, "salt": B64.encode(salt), "data": B64.encode(data)});
    Ok(B64.encode(serde_json::to_vec(&envelope).map_err(|e| e.to_string())?))
}

/// Restores an identity key from a backup produced by [`seal_backup`] using the account password.
pub fn open_backup(backup_b64: &str, password: &str) -> Result<Identity> {
    let raw = B64.decode(backup_b64.trim()).map_err(|_| "Invalid key backup".to_owned())?;
    let envelope: Value = serde_json::from_slice(&raw).map_err(|_| "Invalid key backup".to_owned())?;
    let salt = B64
        .decode(envelope["salt"].as_str().unwrap_or_default())
        .map_err(|_| "Invalid key backup".to_owned())?;
    let data = B64
        .decode(envelope["data"].as_str().unwrap_or_default())
        .map_err(|_| "Invalid key backup".to_owned())?;
    if data.len() < NONCE_LEN + TAG_LEN {
        return Err("Invalid key backup".into());
    }
    let key = derive_backup_key(password, &salt)?;
    let cipher = XSalsa20Poly1305::new(&crypto_secretbox::Key::from(key));
    let (nonce, ct) = data.split_at(NONCE_LEN);
    let plain = cipher
        .decrypt(crypto_secretbox::Nonce::from_slice(nonce), ct)
        .map_err(|_| "Key backup cannot be opened with this password".to_owned())?;
    let text = String::from_utf8(plain).map_err(|_| "Invalid key backup".to_owned())?;
    Identity::from_b64(&text)
}

fn decode_key32(b64: &str) -> Result<[u8; 32]> {
    let bytes = B64.decode(b64.trim()).map_err(|_| "Invalid public key".to_owned())?;
    bytes.try_into().map_err(|_| "Invalid public key".to_owned())
}

/// Encrypts a JSON payload so only the recipient and the sender can read it.
/// Format: `k1:` + base64(24-byte nonce || XSalsa20-Poly1305 ciphertext).
pub fn seal_envelope(me: &Identity, peer_public_b64: &str, payload: &Value) -> Result<String> {
    let peer = PublicKey::from(decode_key32(peer_public_b64)?);
    let cipher = SalsaBox::new(&peer, &me.secret);
    let nonce = SalsaBox::generate_nonce(&mut OsRng);
    let plain = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let ct = cipher.encrypt(&nonce, plain.as_slice()).map_err(|_| "Encryption failed".to_owned())?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(format!("{ENVELOPE_PREFIX}{}", B64.encode(out)))
}

/// Decrypts an envelope sent by the peer (or by us to the peer: `peer_public_b64` is the other side).
pub fn open_envelope(me: &Identity, peer_public_b64: &str, body: &str) -> Result<Value> {
    let raw = body
        .strip_prefix(ENVELOPE_PREFIX)
        .ok_or_else(|| "Not an encrypted envelope".to_owned())?;
    let bytes = B64.decode(raw.trim()).map_err(|_| "Corrupt envelope".to_owned())?;
    if bytes.len() < NONCE_LEN + TAG_LEN {
        return Err("Corrupt envelope".into());
    }
    let peer = PublicKey::from(decode_key32(peer_public_b64)?);
    let cipher = SalsaBox::new(&peer, &me.secret);
    let (nonce, ct) = bytes.split_at(NONCE_LEN);
    let nonce = crypto_box::Nonce::from_slice(nonce);
    let plain = cipher
        .decrypt(nonce, ct)
        .map_err(|_| "Cannot decrypt this message on this device".to_owned())?;
    serde_json::from_slice(&plain).map_err(|_| "Corrupt envelope payload".to_owned())
}

/// Encrypts a media blob with a fresh random 256-bit key.
/// Returns (24-byte nonce || ciphertext, base64 key).
pub fn seal_blob(plain: &[u8]) -> Result<(Vec<u8>, String)> {
    let key = XSalsa20Poly1305::generate_key(&mut OsRng);
    let cipher = XSalsa20Poly1305::new(&key);
    let nonce = XSalsa20Poly1305::generate_nonce(&mut OsRng);
    let ct = cipher.encrypt(&nonce, plain).map_err(|_| "Encryption failed".to_owned())?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok((out, B64.encode(key)))
}

/// Decrypts a media blob produced by [`seal_blob`].
pub fn open_blob(cipher_bytes: &[u8], key_b64: &str) -> Result<Vec<u8>> {
    let key = crypto_secretbox::Key::from(decode_key32(key_b64)?);
    let cipher = XSalsa20Poly1305::new(&key);
    if cipher_bytes.len() < NONCE_LEN + TAG_LEN {
        return Err("Corrupt media blob".into());
    }
    let (nonce, ct) = cipher_bytes.split_at(NONCE_LEN);
    let nonce = crypto_secretbox::Nonce::from_slice(nonce);
    cipher.decrypt(nonce, ct).map_err(|_| "Cannot decrypt media".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn envelopes_only_open_for_the_two_peers() {
        let alice = Identity::generate();
        let bob = Identity::generate();
        let eve = Identity::generate();
        let payload = json!({"v": 1, "kind": "text", "text": "secret hello"});
        let sealed = seal_envelope(&alice, &bob.public_b64(), &payload).unwrap();
        assert!(sealed.starts_with("k1:"));
        assert!(!sealed.contains("secret"));
        assert_eq!(open_envelope(&bob, &alice.public_b64(), &sealed).unwrap(), payload);
        // The sender can read their own copy too.
        assert_eq!(open_envelope(&alice, &bob.public_b64(), &sealed).unwrap(), payload);
        // A third party, or the wrong peer key, cannot.
        assert!(open_envelope(&eve, &alice.public_b64(), &sealed).is_err());
        assert!(open_envelope(&bob, &eve.public_b64(), &sealed).is_err());
        // Tampering is rejected by the Poly1305 tag.
        let mut tampered = sealed.clone().into_bytes();
        let last = tampered.len() - 1;
        tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
        assert!(open_envelope(&bob, &alice.public_b64(), std::str::from_utf8(&tampered).unwrap()).is_err());
        assert!(open_envelope(&bob, &alice.public_b64(), "plain text").is_err());
    }

    #[test]
    fn blobs_are_authenticated_and_key_bound() {
        let data = b"photo bytes \x00\x01\x02 real payload".repeat(10);
        let (blob, key) = seal_blob(&data).unwrap();
        assert_ne!(&blob[..], &data[..]);
        assert_eq!(open_blob(&blob, &key).unwrap(), data);
        let (_, other_key) = seal_blob(&data).unwrap();
        assert!(open_blob(&blob, &other_key).is_err());
        let mut broken = blob.clone();
        broken[30] ^= 0xff;
        assert!(open_blob(&broken, &key).is_err());
        assert!(open_blob(b"short", &key).is_err());
    }

    #[test]
    fn identity_file_roundtrip() {
        let id = Identity::generate();
        let parsed = Identity::from_b64(&id.secret_b64()).unwrap();
        assert_eq!(parsed.public_b64(), id.public_b64());
    }

    #[test]
    fn key_backup_restores_only_with_the_right_password() {
        let id = Identity::generate();
        let sealed = seal_backup(&id, "correct horse battery").unwrap();
        assert!(!sealed.contains(&id.secret_b64()));
        // A fresh backup is randomized (new salt and nonce).
        assert_ne!(sealed, seal_backup(&id, "correct horse battery").unwrap());
        let restored = open_backup(&sealed, "correct horse battery").unwrap();
        assert_eq!(restored.public_b64(), id.public_b64());
        assert_eq!(restored.secret_b64(), id.secret_b64());
        assert!(open_backup(&sealed, "wrong password").is_err());
        let mut broken = sealed.clone().into_bytes();
        let mid = broken.len() / 2;
        broken[mid] = if broken[mid] == b'A' { b'B' } else { b'A' };
        assert!(open_backup(std::str::from_utf8(&broken).unwrap(), "correct horse battery").is_err());
        assert!(open_backup("not base64!!", "x").is_err());
    }
}
