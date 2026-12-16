//! Reads and writes the login string the Electron app (GramJS StringSession)
//! keeps in the vault, so both versions share one login.
use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;

#[derive(Debug, Clone, PartialEq)]
pub struct GramJsSession {
    pub dc_id: i32,
    pub address: String,
    pub port: u16,
    pub auth_key: [u8; 256],
}

pub fn parse(s: &str) -> Result<GramJsSession> {
    let rest = s.strip_prefix('1').ok_or_else(|| anyhow!("not a valid login string"))?;
    let b = B64.decode(rest)?;
    if b.len() < 1 + 2 + 2 + 256 {
        bail!("login string too short");
    }
    let dc_id = b[0] as i32;
    let (address, mut at) = if rest.len() == 352 {
        (format!("{}.{}.{}.{}", b[1], b[2], b[3], b[4]), 5)
    } else {
        let len = i16::from_be_bytes([b[1], b[2]]) as usize;
        if len > 100 {
            let v6: [u8; 16] = b[1..17].try_into()?;
            (std::net::Ipv6Addr::from(v6).to_string(), 17)
        } else {
            (String::from_utf8(b[3..3 + len].to_vec())?, 3 + len)
        }
    };
    let port = i16::from_be_bytes([b[at], b[at + 1]]) as u16;
    at += 2;
    let key: [u8; 256] = b[at..].try_into().map_err(|_| anyhow!("bad key length {}", b.len() - at))?;
    Ok(GramJsSession { dc_id, address, port, auth_key: key })
}

pub fn write(s: &GramJsSession) -> String {
    let mut b = vec![s.dc_id as u8];
    b.extend_from_slice(&(s.address.len() as i16).to_be_bytes());
    b.extend_from_slice(s.address.as_bytes());
    b.extend_from_slice(&(s.port as i16).to_be_bytes());
    b.extend_from_slice(&s.auth_key);
    format!("1{}", B64.encode(b))
}
