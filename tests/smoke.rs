//! Live API smoke tests — run with `cargo test -- --ignored`.

use mixly::{ApiClient, AppPaths, Platform, Quality};

#[tokio::test]
#[ignore]
async fn smoke_netease_search_url_lyrics() {
    let paths = AppPaths::discover().expect("paths");
    let api = ApiClient::new(paths, Quality::Exhigh);
    let songs = api
        .search(Platform::Netease, "海阔天空", 5)
        .await
        .expect("netease search");
    assert!(!songs.is_empty(), "expected netease search hits");

    // Try several hits — copyright / region may blank some URLs without login.
    let mut got_url = false;
    let mut last_err = String::new();
    for song in &songs {
        match api.play_url(Platform::Netease, &song.id).await {
            Ok(url) if url.starts_with("http") => {
                got_url = true;
                println!(
                    "netease url ok id={} prefix={}",
                    song.id,
                    &url[..url.len().min(48)]
                );
                break;
            }
            Ok(_) => last_err = format!("empty url for {}", song.id),
            Err(e) => last_err = e.to_string(),
        }
    }
    if !got_url {
        eprintln!(
            "netease play url unavailable without login / region ({last_err}); search still OK"
        );
    }

    let lrc = api
        .lyrics(Platform::Netease, &songs[0].id)
        .await
        .expect("netease lyrics");
    assert!(!lrc.original.is_empty(), "expected lyrics text");
}

/// 匿名客户端：配置目录指到临时目录，不读也不续期用户的登录凭证。
fn anonymous_api(dir: &std::path::Path) -> ApiClient {
    let paths = AppPaths {
        config_dir: dir.to_path_buf(),
        config_file: dir.join("settings.json"),
        playlists_dir: dir.join("playlists"),
        theme_dir: dir.join("theme"),
        netease_token: dir.join("netease_token.json"),
        qq_token: dir.join("qq_token.json"),
        bilibili_token: dir.join("bilibili_token.json"),
        now_playing: dir.join("now-playing.json"),
        local_library: dir.join("local_library.json"),
        queue_state: dir.join("queue.json"),
    };
    ApiClient::new(paths, Quality::Exhigh)
}

/// 公开榜单不需要登录；两个平台各取一张。
#[tokio::test]
#[ignore]
async fn smoke_import_public_playlists() {
    let dir = tempfile::tempdir().unwrap();
    let api = anonymous_api(dir.path());
    for link in [
        "https://music.163.com/#/discover/toplist?id=3778678",
        "https://y.qq.com/n/ryqq/toplist/26",
    ] {
        let list = api.online_playlist(link).await.expect(link);
        assert!(!list.name.is_empty() && list.songs.len() > 10, "{link}");
        println!(
            "{} {} 首, 第一首 {}",
            list.name,
            list.songs.len(),
            list.songs[0].display_line()
        );
    }
}

/// 翻页拿到的是另一批歌。
#[tokio::test]
#[ignore]
async fn smoke_search_pages_differ() {
    let dir = tempfile::tempdir().unwrap();
    let api = anonymous_api(dir.path());
    for platform in [Platform::Netease, Platform::Qq] {
        let first = api
            .search_page(platform, "周杰伦", 5, 1)
            .await
            .expect("page 1");
        let second = api
            .search_page(platform, "周杰伦", 5, 2)
            .await
            .expect("page 2");
        assert!(!second.is_empty(), "{platform}");
        let overlap = second
            .iter()
            .filter(|s| first.iter().any(|f| f.id == s.id))
            .count();
        assert!(overlap < second.len(), "{platform}: 第二页和第一页相同");
    }
}

/// 外文歌的翻译能对到原文的行上。
#[tokio::test]
#[ignore]
async fn smoke_lyric_translation() {
    let dir = tempfile::tempdir().unwrap();
    let api = anonymous_api(dir.path());
    let songs = api
        .search(Platform::Netease, "Lemon 米津玄師", 3)
        .await
        .expect("search");
    let text = api
        .lyrics(Platform::Netease, &songs[0].id)
        .await
        .expect("lyrics");
    let state = mixly::lyrics::lyrics_state(&text);
    let translated = state.translations.iter().flatten().count();
    println!(
        "{}: {} 行, {translated} 行有翻译",
        songs[0].name,
        state.lines.len()
    );
    assert!(translated * 2 > state.lines.len(), "大部分行应该有翻译");
}

#[tokio::test]
#[ignore]
async fn smoke_qq_search_url_lyrics() {
    let paths = AppPaths::discover().expect("paths");
    let api = ApiClient::new(paths, Quality::Exhigh);
    let songs = api
        .search(Platform::Qq, "晴天", 3)
        .await
        .expect("qq search");
    assert!(!songs.is_empty(), "expected qq search hits");
    let song = &songs[0];
    match api.play_url(Platform::Qq, &song.id).await {
        Ok(u) => {
            assert!(u.starts_with("http"), "url={u}");
            println!("qq url ok prefix={}", &u[..u.len().min(48)]);
        }
        Err(e) => {
            eprintln!("qq play url needs login (expected without token): {e:#}");
        }
    }
    match api.lyrics(Platform::Qq, &song.id).await {
        Ok(t) => println!("qq lyrics bytes={}", t.original.len()),
        Err(e) => eprintln!("qq lyrics: {e:#}"),
    }
}

/// Bilibili 在线 smoke：搜索 + 详情 + 取非空音频 URL。
/// 只在已扫码登录（本地会话文件存在）且显式运行 `cargo test -- --ignored` 时通过。
/// 失败日志只输出平台错误码与阶段，不输出 Cookie 或完整 URL。
#[tokio::test]
#[ignore]
async fn smoke_bilibili_search_detail_audio() {
    let paths = AppPaths::discover().expect("paths");
    let api = ApiClient::new(paths, Quality::Exhigh);
    let songs = api
        .search(Platform::Bilibili, "周杰伦", 3)
        .await
        .expect("bilibili search (需要已登录)");
    assert!(!songs.is_empty(), "expected bilibili search hits");
    let song = &songs[0];
    assert_eq!(song.platform, Platform::Bilibili);
    // 详情补全 + 取音频 URL（不完整下载）
    let detail = api
        .song_detail(Platform::Bilibili, &song.id)
        .await
        .expect("bilibili detail");
    let url = api
        .play_url(Platform::Bilibili, &detail.id)
        .await
        .expect("bilibili audio url");
    assert!(url.starts_with("http"), "audio url must be http(s)");
    println!(
        "bilibili ok bvid={} prefix={}",
        detail.id,
        &url[..url.len().min(48)]
    );
}
