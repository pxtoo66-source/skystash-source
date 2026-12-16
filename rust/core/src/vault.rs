//! Password-protected local vault, byte-compatible with the Electron app's
//! `src/vault.js`: scrypt (N=2^15, r=8, p=1) + AES-256-GCM, JSON on disk.
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
struct OnDisk {
    v: u32,
    salt: String,
    iv: String,
    tag: String,
    data: String,
}

pub struct Vault {
    file: PathBuf,
    key: Option<[u8; 32]>,
    salt: Vec<u8>,
    data: Map<String, Value>,
}

fn derive(password: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let params = scrypt::Params::new(15, 8, 1, 32).map_err(|e| anyhow!("scrypt params: {e}"))?;
    let mut out = [0u8; 32];
    scrypt::scrypt(password.as_bytes(), salt, &params, &mut out).map_err(|e| anyhow!("scrypt: {e}"))?;
    Ok(out)
}

impl Vault {
    pub fn new(file: impl AsRef<Path>) -> Self {
        Self { file: file.as_ref().to_path_buf(), key: None, salt: Vec::new(), data: Map::new() }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn exists(&self) -> bool {
        self.file.exists()
    }

    pub fn unlocked(&self) -> bool {
        self.key.is_some()
    }

    pub fn create(&mut self, password: &str) -> Result<()> {
        let mut salt = vec![0u8; 16];
        rand::thread_rng().fill_bytes(&mut salt);
        self.key = Some(derive(password, &salt)?);
        self.salt = salt;
        self.data = Map::new();
        self.save()
    }

    /// Ok(false) when the password is wrong.
    pub fn unlock(&mut self, password: &str) -> Result<bool> {
        let raw: OnDisk = serde_json::from_str(&std::fs::read_to_string(&self.file).context("reading vault")?)?;
        let salt = B64.decode(raw.salt)?;
        let key = derive(password, &salt)?;
        let mut sealed = B64.decode(raw.data)?;
        sealed.extend_from_slice(&B64.decode(raw.tag)?); // aes-gcm expects ciphertext || tag
        let iv = B64.decode(raw.iv)?;
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| anyhow!("{e}"))?;
        let plain = match cipher.decrypt(Nonce::from_slice(&iv), Payload { msg: &sealed, aad: b"" }) {
            Ok(p) => p,
            Err(_) => return Ok(false),
        };
        let data: Value = serde_json::from_slice(&plain)?;
        self.data = data.as_object().cloned().unwrap_or_default();
        self.salt = salt;
        self.key = Some(key);
        Ok(true)
    }

    pub fn lock(&mut self) {
        self.key = None;
        self.data = Map::new();
    }

    pub fn change_password(&mut self, old: &str, new: &str) -> Result<bool> {
        let current = derive(old, &self.salt)?;
        if Some(current) != self.key {
            return Ok(false);
        }
        let mut salt = vec![0u8; 16];
        rand::thread_rng().fill_bytes(&mut salt);
        self.key = Some(derive(new, &salt)?);
        self.salt = salt;
        self.save()?;
        Ok(true)
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.data.get(name)
    }

    pub fn get_str(&self, name: &str) -> Option<String> {
        match self.data.get(name)? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }

    pub fn set(&mut self, values: Map<String, Value>) -> Result<()> {
        for (k, v) in values {
            self.data.insert(k, v);
        }
        self.save()
    }

    pub fn save(&self) -> Result<()> {
        let key = self.key.ok_or_else(|| anyhow!("vault is locked"))?;
        let mut iv = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut iv);
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| anyhow!("{e}"))?;
        let plain = serde_json::to_vec(&Value::Object(self.data.clone()))?;
        let mut sealed = cipher.encrypt(Nonce::from_slice(&iv), Payload { msg: &plain, aad: b"" }).map_err(|e| anyhow!("{e}"))?;
        let tag = sealed.split_off(sealed.len() - 16);
        let out = OnDisk { v: 1, salt: B64.encode(&self.salt), iv: B64.encode(iv), tag: B64.encode(tag), data: B64.encode(sealed) };
        let tmp = self.file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string(&out)?)?;
        std::fs::rename(&tmp, &self.file)?;
        Ok(())
    }
}
