// Builds the window, and takes the app's built-in Telegram key material from
// the Electron app's private src/secrets.js (kept out of git), so the key
// never sits in this source tree. Without that file the app asks for keys.
fn main() {
    let secrets = std::fs::read_to_string("../../src/secrets.js").unwrap_or_default();
    let after = secrets.split_once("P: [").map(|(_, rest)| rest).unwrap_or("");
    let list = after.split(']').next().unwrap_or("");
    let quoted: Vec<String> = list.split('\'').skip(1).step_by(2).map(String::from).collect();
    let p = if quoted.len() >= 3 { quoted[..3].join("|") } else { String::new() };
    println!("cargo:rustc-env=SKY_KEY_P={p}");
    println!("cargo:rerun-if-changed=../../src/secrets.js");
    tauri_build::build()
}
