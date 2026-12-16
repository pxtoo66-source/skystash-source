//! Connection to Telegram, built on grammers, using the login the Electron
//! app already saved (no new sign-in needed).
use crate::gramjs::{self, GramJsSession};
use anyhow::{anyhow, Result};
use grammers_client::Client;
use grammers_mtsender::{ConnectionParams, SenderPool};
use grammers_session::storages::MemorySession;
use grammers_session::{Session, SessionData};
use grammers_tl_types as tl;
use std::sync::Arc;
use tokio::task::JoinHandle;

pub struct Connection {
    pub client: Client,
    pub home_dc: i32,
    session: Arc<MemorySession>,
    runner: JoinHandle<()>,
}

impl Connection {
    /// One connection to Telegram from a GramJS login string.
    pub async fn open(login: &str, api_id: i32) -> Result<Self> {
        let s = gramjs::parse(login)?;
        Self::from_session(&s, api_id).await
    }

    pub async fn from_session(s: &GramJsSession, api_id: i32) -> Result<Self> {
        let mut data = SessionData::default();
        data.home_dc = s.dc_id;
        let dc = data.dc_options.get_mut(&s.dc_id).ok_or_else(|| anyhow!("unknown data centre {}", s.dc_id))?;
        dc.auth_key = Some(s.auth_key);
        Ok(Self::start(data, api_id))
    }

    /// A connection with no login yet, for signing in.
    pub fn fresh(api_id: i32) -> Self {
        Self::start(SessionData::default(), api_id)
    }

    fn start(data: SessionData, api_id: i32) -> Self {
        let session = Arc::new(MemorySession::from(data));
        let params = ConnectionParams {
            device_model: "SkyStash Desktop".into(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            ..Default::default()
        };
        let home_dc = session.home_dc_id().unwrap_or(2);
        let SenderPool { runner, handle, .. } = SenderPool::with_configuration(session.clone(), api_id, params);
        let client = Client::new(handle);
        let runner = tokio::spawn(runner.run());
        Self { client, home_dc, session, runner }
    }

    /// The login of this connection in the format the Electron app saves.
    pub fn export(&self) -> Result<GramJsSession> {
        let dc_id = self.session.home_dc_id().map_err(|_| anyhow!("no session"))?;
        let dc = self.session.dc_option(dc_id).ok().flatten().ok_or_else(|| anyhow!("no data centre"))?;
        let auth_key = dc.auth_key.ok_or_else(|| anyhow!("not signed in"))?;
        Ok(GramJsSession { dc_id, address: dc.ipv4.ip().to_string(), port: dc.ipv4.port(), auth_key })
    }

    pub async fn close(self) {
        drop(self.client);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), self.runner).await;
    }
}

pub fn channel_peer(channel_id: i64, access_hash: i64) -> tl::enums::InputPeer {
    tl::enums::InputPeer::Channel(tl::types::InputPeerChannel { channel_id, access_hash })
}

/// Messages from a raw `messages.Messages` answer.
pub fn messages_of(m: tl::enums::messages::Messages) -> Vec<tl::enums::Message> {
    use tl::enums::messages::Messages as M;
    match m {
        M::Messages(x) => x.messages,
        M::Slice(x) => x.messages,
        M::ChannelMessages(x) => x.messages,
        M::NotModified(_) => vec![],
    }
}
