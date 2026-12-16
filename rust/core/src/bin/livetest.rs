//! Live test on the real drive. Everything happens inside "/SkyStash Rust test",
//! which is removed at the end (and at the start, if an earlier run crashed).
//! Password from SKY_PW. Leaves the drive as it was.
use rand::RngCore;
use skystash_core::drive::{Ctl, Drive, EncState, Stop, UploadJob};
use skystash_core::{model, vault::Vault};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

const TOP: &str = "/SkyStash Rust test";

fn check(name: &str, ok: bool, fails: &mut u32) {
    println!("{} {}", if ok { "PASS" } else { "FAIL" }, name);
    if !ok {
        *fails += 1;
    }
}

fn test_ids(d: &Drive) -> Vec<i32> {
    d.items().values().filter(|e| model::is_inside(TOP, e.folder.as_deref().or(e.path.as_deref()).unwrap_or("/"))).map(|e| e.id).collect()
}

fn random(size: usize) -> Vec<u8> {
    let mut data = vec![0u8; size];
    rand::thread_rng().fill_bytes(&mut data);
    data
}

async fn up(d: &Drive, src: &std::path::Path, folder: &str) -> anyhow::Result<model::Entry> {
    let mut last = None;
    for mut job in UploadJob::for_file(src, folder, d.new_enc())? {
        last = Some(d.upload(&mut job, &Ctl::default(), None).await?);
    }
    Ok(last.unwrap())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut fails = 0;
    let path = std::path::Path::new(&std::env::var("APPDATA")?).join("SkyStash").join("vault.json");
    let mut v = Vault::new(&path);
    anyhow::ensure!(v.unlock(&std::env::var("SKY_PW").unwrap_or_default())?, "wrong password");
    let d = Drive::open(&v.get_str("session").unwrap(), v.get_str("apiId").unwrap().parse()?, v.get_str("channelId").unwrap().parse()?, v.get_str("channelHash").unwrap().parse()?).await?;
    let t = Instant::now();
    d.refresh().await?;
    let left = test_ids(&d);
    if !left.is_empty() {
        println!("removing {} items left by an earlier run", left.len());
        d.delete_messages(&left).await?;
    }
    let before = d.items().len();
    println!("listed {} messages, {} files, {} folders in {} ms", before, d.files().len(), d.folders().len(), t.elapsed().as_millis());

    // 1. Same list as the Electron app saved.
    let saved: Vec<model::Entry> = serde_json::from_value(v.get("index").cloned().unwrap_or_default()).unwrap_or_default();
    let items = d.items();
    let same = saved.iter().filter(|s| items.get(&s.id).map(|e| e.name == s.name && e.folder == s.folder && e.size == s.size && e.group == s.group && e.path == s.path).unwrap_or(false)).count();
    check(&format!("every entry reads the same as in Electron ({same} of {})", saved.len()), same == saved.len() && saved.len() == before, &mut fails);

    let work = std::env::temp_dir().join(format!("skystash-rust-test-{}", std::process::id()));
    std::fs::create_dir_all(work.join("down"))?;
    let top = d.create_folder("/", "SkyStash Rust test").await?;
    let sub = d.create_folder(&top, "inner").await?;
    check("folders can be made", d.folders().contains(&top) && d.folders().contains(&sub), &mut fails);
    check("a second folder with the same name is refused", d.create_folder("/", "SkyStash Rust test").await.is_err(), &mut fails);

    // 2. Upload and download, small and big (8 connections).
    let mut made = vec![];
    for (name, size) in [("small.txt", 700_000usize), ("big.bin", 14 * 1024 * 1024 + 123)] {
        let data = random(size);
        let src = work.join(name);
        std::fs::write(&src, &data)?;
        let t = Instant::now();
        let e = up(&d, &src, &sub).await?;
        let secs = t.elapsed().as_secs_f64();
        made.push(e.id);
        check(&format!("{name} uploads ({:.1} MB in {:.0} s)", size as f64 / 1048576.0, secs), e.size == Some(size as i64) && e.folder.as_deref() == Some(sub.as_str()), &mut fails);
        let t = Instant::now();
        let got = d.download(e.id, &work.join("down"), &Ctl::default(), None).await?;
        let secs = t.elapsed().as_secs_f64();
        check(&format!("{name} downloads byte for byte ({:.2} MB/s)", size as f64 / 1048576.0 / secs.max(0.001)), std::fs::read(&got)? == data, &mut fails);
    }
    let big = std::fs::read(work.join("big.bin"))?;

    // 3. Pause an upload halfway, then resume it from where it stopped.
    let src = work.join("paused.bin");
    std::fs::write(&src, &big)?;
    let mut job = UploadJob::for_file(&src, &top, None)?.remove(0);
    let ctl = Arc::new(Ctl::default());
    let c2 = ctl.clone();
    let progress: skystash_core::drive::Progress = Arc::new(move |done, total| {
        if done * 2 >= total {
            c2.pause.store(true, Ordering::SeqCst);
        }
    });
    let r = d.upload(&mut job, &ctl, Some(progress)).await;
    let paused_at = job.done;
    let was_paused = r.as_ref().err().and_then(|e| e.downcast_ref::<Stop>()) == Some(&Stop::Paused);
    ctl.pause.store(false, Ordering::SeqCst);
    let sent_again = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let s2 = sent_again.clone();
    let start_at = paused_at as u64 * 512 * 1024;
    let progress: skystash_core::drive::Progress = Arc::new(move |done, _| {
        s2.store(done - start_at, Ordering::SeqCst);
    });
    let e = d.upload(&mut job, &ctl, Some(progress)).await?;
    made.push(e.id);
    check(&format!("pause stops an upload (at part {paused_at} of 29) and resume sends only the rest ({:.1} MB)", sent_again.load(Ordering::SeqCst) as f64 / 1048576.0), was_paused && paused_at > 0 && sent_again.load(Ordering::SeqCst) < big.len() as u64, &mut fails);
    let got = d.download(e.id, &work.join("down"), &Ctl::default(), None).await?;
    check("the resumed upload downloads byte for byte", std::fs::read(&got)? == big, &mut fails);

    // 4. Cancel a download: no file is left behind.
    let ctl = Arc::new(Ctl::default());
    let c2 = ctl.clone();
    let progress: skystash_core::drive::Progress = Arc::new(move |done, _| {
        if done > 2 * 1024 * 1024 {
            c2.cancel.store(true, Ordering::SeqCst);
        }
    });
    let cdir = work.join("cancel");
    let r = d.download(e.id, &cdir, &ctl, Some(progress)).await;
    let empty = std::fs::read_dir(&cdir).map(|r| r.count() == 0).unwrap_or(true);
    check("a cancelled download stops and leaves no file", r.is_err() && empty, &mut fails);

    // 5. Speed limit: 512 KB/s on a 2 MB download takes about 4 s.
    let src = work.join("two.bin");
    std::fs::write(&src, &big[..2 * 1024 * 1024])?;
    let e2 = up(&d, &src, &top).await?;
    made.push(e2.id);
    d.limiter.down.store(512, Ordering::SeqCst);
    let t = Instant::now();
    d.download(e2.id, &work.join("down"), &Ctl::default(), None).await?;
    let secs = t.elapsed().as_secs_f64();
    d.limiter.down.store(0, Ordering::SeqCst);
    d.limiter.reset();
    check(&format!("the download speed limit holds (2 MB at 512 KB/s took {secs:.1} s)"), secs >= 3.0, &mut fails);

    // 6. Encryption: stored scrambled, comes back as it was.
    let key = random(32);
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    *d.enc.lock().unwrap() = Some(EncState { on: true, salt: b64.encode(random(16)), check: b64.encode(random(16)), key: b64.encode(&key) });
    let src = work.join("secret.txt");
    let secret = random(300_000);
    std::fs::write(&src, &secret)?;
    let e3 = up(&d, &src, &top).await?;
    made.push(e3.id);
    let got = d.download(e3.id, &work.join("down"), &Ctl::default(), None).await?;
    let ok_back = std::fs::read(&got)? == secret;
    *d.enc.lock().unwrap() = None;
    let locked = d.download(e3.id, &work.join("down"), &Ctl::default(), None).await.is_err();
    check("an encrypted file comes back right, and cannot be opened without the key", e3.enc.is_some() && ok_back && locked, &mut fails);

    // 7. Rename, move, copy, move folder, delete folder.
    d.update_file(made[0], Some("renamed.txt"), Some(&top)).await?;
    d.copy_items(&[made[0]], &[], &top).await?;
    d.copy_items(&[], &[sub.clone()], &top).await?;
    d.move_folder(&format!("{top}/inner (copy)"), &format!("{top}/moved")).await?;
    d.refresh().await?;
    let files = d.files();
    let has = |folder: &str, name: &str| files.iter().any(|f| f.folder == folder && f.name == name);
    check("rename and move are stored in Telegram", has(&top, "renamed.txt"), &mut fails);
    check("copy makes \"renamed (copy).txt\"", has(&top, "renamed (copy).txt"), &mut fails);
    check("a copied and then moved folder keeps its files", has(&format!("{top}/moved"), "big.bin"), &mut fails);
    d.delete_folder(&format!("{top}/moved")).await?;
    d.refresh().await?;
    check("delete folder removes it and its files", !d.folders().contains(&format!("{top}/moved")) && d.files().iter().filter(|f| f.name == "big.bin").count() == 1, &mut fails);
    d.delete_files(&[made[1]]).await?;
    check("deleting the last file keeps its folder", d.folders().contains(&sub), &mut fails);

    // 8. Clean up everything made by the test.
    d.delete_messages(&test_ids(&d)).await?;
    d.refresh().await?;
    check("everything made by the test is gone again", d.items().len() == before && test_ids(&d).is_empty(), &mut fails);
    std::fs::remove_dir_all(&work).ok();
    d.conn.close().await;
    println!("{}", if fails == 0 { "ALL PASSED".to_string() } else { format!("{fails} FAILED") });
    std::process::exit(if fails == 0 { 0 } else { 1 });
}
