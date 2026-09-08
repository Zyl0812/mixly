//! QQ 凭证续期诊断探针：用本地保存的 qq_token.json 直接调上游 refresh 接口。
//! 用法: cargo run --example qq_refresh_probe -- <path-to-qq_token.json>
//! 用于验证 musickey 有效期内续期是否成功（排查 QQ 源过期问题）。

use netease_qq_music_api::models::{LoginToken, Platform};
use netease_qq_music_api::MusicClient;

#[tokio::main]
async fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: qq_refresh_probe <qq_token.json>");
    let text = std::fs::read_to_string(&path).expect("read token file");
    let token: LoginToken = serde_json::from_str(&text).expect("parse token");
    let LoginToken::Tencent(t) = &token else {
        panic!("not a tencent token");
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let fmt = |exp: Option<i64>| match exp {
        Some(e) => {
            let left = e - now;
            format!("{e}（剩余 {}h{}m）", left / 3600, (left % 3600) / 60)
        }
        None => "未知".to_string(),
    };
    println!("music_key 过期: {}", fmt(Some(t.expires_at().unwrap_or(0))));
    println!("session   过期: {}", fmt(t.session_expires_at()));

    let client = MusicClient::new();
    match client
        .login()
        .platform(Platform::Tencent)
        .refresh()
        .token(t)
        .send()
        .await
    {
        Ok(LoginToken::Tencent(nt)) => {
            println!("REFRESH OK: 新 music_key 过期: {}", fmt(nt.expires_at()));
        }
        Ok(_) => println!("unexpected token variant"),
        Err(e) => println!("REFRESH ERR: {e}"),
    }
}
