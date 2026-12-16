//! Live check: open the real vault, connect with the saved login, read the
//! newest messages of the storage channel. Reads only. Password from SKY_PW.
use skystash_core::{telegram, vault::Vault};
use grammers_tl_types as tl;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let path = std::path::Path::new(&std::env::var("APPDATA")?).join("SkyStash").join("vault.json");
    let mut v = Vault::new(&path);
    if !v.unlock(&std::env::var("SKY_PW").unwrap_or_default())? {
        anyhow::bail!("wrong password");
    }
    println!("vault opened; files in saved list: {}", v.get("index").and_then(|x| x.as_array()).map(|a| a.len()).unwrap_or(0));
    let api_id: i32 = v.get_str("apiId").unwrap_or_default().parse()?;
    let login = v.get_str("session").ok_or_else(|| anyhow::anyhow!("no login saved"))?;
    let conn = telegram::Connection::open(&login, api_id).await?;
    println!("home data centre: {}", conn.home_dc);
    let me = conn.client.invoke(&tl::functions::users::GetUsers { id: vec![tl::enums::InputUser::UserSelf] }).await?;
    println!("signed in: {}", !me.is_empty());
    let peer = telegram::channel_peer(v.get_str("channelId").unwrap().parse()?, v.get_str("channelHash").unwrap().parse()?);
    let t = std::time::Instant::now();
    let hist = conn.client.invoke(&tl::functions::messages::GetHistory { peer, offset_id: 0, offset_date: 0, add_offset: 0, limit: 5, max_id: 0, min_id: 0, hash: 0 }).await?;
    let msgs = telegram::messages_of(hist);
    println!("newest messages read: {} in {} ms", msgs.len(), t.elapsed().as_millis());
    for m in &msgs {
        if let tl::enums::Message::Message(m) = m {
            let name = serde_json::from_str::<serde_json::Value>(&m.message).ok().and_then(|j| j.get("n").and_then(|n| n.as_str()).map(String::from)).unwrap_or_else(|| "(not a file)".into());
            println!("  #{} {}", m.id, name);
        }
    }
    conn.close().await;
    Ok(())
}
