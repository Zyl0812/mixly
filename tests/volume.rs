//! 音量链路自检：确认读写的是 mpv 的 `ao-volume`（系统音量合成器里 mixly 那一条），
//! 而不是 `volume`（mpv 内部软件增益，跟系统毫无关系 —— 界面上永远对不上就是因为它）。
//!
//! 只需要 mpv，不需要网络：音源用 mpv 自带的 lavfi 正弦波。
//! 默认 ignored，跑： `cargo test --test volume -- --ignored --nocapture`
//! mpv 不在 PATH 时用 `MIXLY_MPV` 指路径。

use std::time::Duration;

use mixly::player::MpvPlayer;
use serde_json::json;

const SILENT_SOURCE: &str = "av://lavfi:sine=frequency=440:duration=30";

fn socket_path() -> &'static str {
    if cfg!(windows) {
        r"\\.\pipe\mixly-test-volume"
    } else {
        "/tmp/mixly-test-volume.sock"
    }
}

#[tokio::test]
#[ignore]
async fn volume_round_trips_through_ao_volume() {
    let mpv_path = std::env::var("MIXLY_MPV").unwrap_or_else(|_| "mpv".into());
    let mut player = match MpvPlayer::spawn(&mpv_path, socket_path()).await {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mpv 起不来，跳过：{e}");
            return;
        }
    };

    // 1) AO 还没初始化时 ao-volume 根本不存在 —— 快照必须是 None，
    //    绝不能像以前那样 unwrap_or(100.0) 编一个数出来。
    let before = player.snapshot().await.expect("snapshot");
    assert!(
        before.volume.is_none(),
        "首次 loadfile 之前音量应为未知，实际 {:?}",
        before.volume
    );

    player.loadfile(SILENT_SOURCE).await.expect("loadfile");
    player.set_pause(false).await.expect("unpause");

    // AO 初始化要一会儿
    let mut ready = None;
    for _ in 0..50 {
        if let Ok(snap) = player.snapshot().await {
            if let Some(v) = snap.volume {
                ready = Some(v);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let original = ready.expect("AO 起来之后 ao-volume 必须可读");

    // 2) 设了能回读 —— 这就是「+ / - 按下去有反应」的全部依据。
    for target in [30.0_f64, 65.0, 0.0, 100.0] {
        player.set_volume(target).await.expect("set_volume");
        let got = player
            .snapshot()
            .await
            .expect("snapshot")
            .volume
            .expect("设过音量之后必须可读");
        assert!((got - target).abs() < 1.0, "设 {target} 回读 {got}，没生效");
    }

    // 3) 防回归：确认动的是 ao-volume，mpv 内部的 volume 一动没动。
    //    如果哪天有人把属性名改回 "volume"，上面第 2 步照样过，只有这一条会红。
    let internal = player
        .command(json!(["get_property", "volume"]))
        .await
        .expect("读 mpv 内部 volume");
    let internal = internal["data"].as_f64().expect("volume 是数字");
    assert!(
        (internal - 100.0).abs() < f64::EPSILON,
        "mpv 内部 volume 被改成了 {internal}：说明写错了属性，系统音量不会跟着动"
    );

    // 还原：ao-volume 是 Windows 按 exe 记住的会话音量，别把用户的设置留在测试值上。
    let _ = player.set_volume(original).await;
    let _ = player.shutdown().await;
}

/// 响度均衡滤镜在真实 mpv 上装得上、拆得掉。mpv 保持空闲，不出声。
#[tokio::test]
#[ignore]
async fn normalize_filter_toggles_on_real_mpv() {
    let mpv_path = std::env::var("MIXLY_MPV").unwrap_or_else(|_| "mpv".into());
    let socket = format!("{}-normalize", socket_path());
    let mut player = match MpvPlayer::spawn(&mpv_path, &socket).await {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mpv 起不来，跳过：{e}");
            return;
        }
    };
    for (on, expected) in [(true, 1), (false, 0)] {
        player.set_normalize(on).await.expect("set af");
        let reply = player.command(json!(["get_property", "af"])).await.unwrap();
        let filters = reply["data"].as_array().or(reply.as_array()).cloned();
        assert_eq!(filters.map(|f| f.len()), Some(expected), "{reply}");
    }
    let _ = player.shutdown().await;
}

/// 从指定位置起播：加载后第一个有效进度就在起点附近。全程暂停，不出声。
#[tokio::test]
#[ignore]
async fn loadfile_at_starts_from_the_given_position() {
    let mpv_path = std::env::var("MIXLY_MPV").unwrap_or_else(|_| "mpv".into());
    let socket = format!("{}-start", socket_path());
    let mut player = match MpvPlayer::spawn(&mpv_path, &socket).await {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mpv 起不来，跳过：{e}");
            return;
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("silence.wav");
    std::fs::write(&wav, silent_wav(60)).unwrap();
    player.set_pause(true).await.unwrap();
    player
        .loadfile_at(&wav.to_string_lossy(), 42.5)
        .await
        .expect("loadfile");
    let mut pos = 0.0;
    for _ in 0..50 {
        let snap = player.snapshot().await.unwrap();
        if snap.duration > 0.0 && snap.time_pos > 0.0 {
            pos = snap.time_pos;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = player.shutdown().await;
    assert!((pos - 42.5).abs() < 0.5, "起播位置 {pos}");
}

/// 8 kHz 单声道 16 位静音 WAV。
fn silent_wav(secs: u32) -> Vec<u8> {
    let data = secs * 8000 * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    for v in [16u32, 0x0001_0001, 8000, 16000, 0x0010_0002] {
        out.extend(v.to_le_bytes());
    }
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.resize(44 + data as usize, 0);
    out
}
