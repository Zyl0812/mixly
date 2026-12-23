//! 切歌加载：后台取链接 / 歌词 / 元数据，回来后落到播放状态；含坏曲目跳过与卡顿重连。

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use tracing::warn;

use super::app::{cancel_parts_request, App, TuiDeps};
use crate::api::{bilibili_part_song, has_explicit_page, ApiClient};
use crate::lyrics::lyrics_state;
use crate::models::{LyricText, LyricsState, Platform, PlayMode, Song};
use crate::playlist::PlayQueue;

/// 网络中断导致 time_pos 停滞超过这个时长（且未暂停、未 eof）就判定为卡死，触发重连。
const STALL_TIMEOUT: Duration = Duration::from_secs(8);

/// B 站多 P 视频（未显式指定 P）展开为按 P 顺序的全部条目；否则返回 None。
async fn expand_bilibili_parts(api: &ApiClient, song: &Song) -> Option<Vec<Song>> {
    if song.platform != Platform::Bilibili || has_explicit_page(&song.id) {
        return None;
    }
    match api.bilibili_parts(&song.id).await {
        Ok(v) if v.parts.len() > 1 => {
            Some(v.parts.iter().map(|p| bilibili_part_song(&v, p)).collect())
        }
        Ok(_) => None,
        Err(e) => {
            warn!(id = %song.id, error = %e, "expand bilibili parts failed; play as single");
            None
        }
    }
}

/// eof 自动切下一首：失败时后台回收阶段会自动跳过坏曲目，最多尝试 queue.len() 首
/// （见 [`apply_load_outcome`] 里 `retries_left` 的处理）。
pub(super) async fn load_after_eof(app: &mut App, deps: &TuiDeps) -> Result<()> {
    let attempts = app.queue.len().max(1) as u32;
    start_load(app, deps, None, attempts - 1, false);
    Ok(())
}

fn advance_after_load_failure(queue: &mut PlayQueue) -> bool {
    queue.mode != PlayMode::LoopOne && queue.advance()
}

/// 记录 time_pos 前进情况；未暂停/未 eof 但连续 [`STALL_TIMEOUT`] 没有前进则判定卡死。
pub(super) fn note_progress_and_check_stall(app: &mut App) -> bool {
    let progressed = (app.snap.time_pos - app.last_progress_pos).abs() > 0.25;
    // 没有当前曲目 / 加载进行中（mpv 还没拿到新文件）/ 暂停中 / 已 eof / 正常前进：
    // 都不算停滞，把水位推到当前位置
    if app.queue.current().is_none()
        || app.load_task.is_some()
        || app.snap.paused
        || app.snap.eof
        || progressed
    {
        app.last_progress_pos = app.snap.time_pos;
        app.last_progress_at = Instant::now();
        return false;
    }
    app.last_progress_at.elapsed() >= STALL_TIMEOUT
}

/// 网络中断导致 mpv 的流已死时，重新解析播放链接、reload，并跳回卡住前的位置。
/// 跳回的 seek 挪到了后台任务完成后的 [`apply_load_outcome`] 里（带上 resume_at）。
pub(super) async fn recover_stalled_playback(app: &mut App, deps: &TuiDeps) -> Result<()> {
    let resume_at = app.snap.time_pos;
    app.status_message = "播放卡顿，正在重新连接…".into();
    start_load(app, deps, Some(resume_at), 0, false);
    Ok(())
}

/// [`start_load`] 后台任务的返回值：网络结果 + 发起时的上下文。
/// `generation` 用于回收阶段丢弃过期结果（用户又切了别的歌）；
/// `resume_at` 是卡顿重连场景要跳回的位置；`retries_left` 是 eof 自动切歌时
/// 跳过坏曲目还能重试的次数（手动切歌 / 卡顿重连都是 0，失败就直接报错，不跳歌）。
pub struct LoadOutcome {
    pub(super) generation: u64,
    resume_at: Option<f64>,
    retries_left: u32,
    song: Song,
    parts: Option<Vec<Song>>,
    track: Result<crate::relay::TrackSource>,
    lyrics: Result<LyricText>,
}

/// 发起一次切歌加载：同步段设状态栏 + 重置跑马灯，网络段（enrich/resolve/lyrics
/// 并发跑，三者都只依赖 song 本身）丢进后台任务，立刻返回，不阻塞事件循环。
/// 发起前会 abort 上一个还没完成的加载任务。
pub(super) fn start_load(
    app: &mut App,
    deps: &TuiDeps,
    resume_at: Option<f64>,
    retries_left: u32,
    expand_parts: bool,
) {
    let Some(song) = app.queue.current().cloned() else {
        return;
    };
    if let Some(task) = app.load_task.take() {
        task.abort();
    }
    app.load_generation += 1;
    let generation = app.load_generation;
    app.status_message = format!("加载中 {}", song.name);
    // 新歌从头开始滚动歌名
    app.marquee_epoch = Instant::now();
    // 切曲：歌名做一次短淡入（减少动态效果 / 失焦时不做）
    app.song_anim = app.motion_enabled().then(Instant::now);
    let api = Arc::clone(&deps.api);
    app.load_task = Some(tokio::spawn(async move {
        let parts = if expand_parts {
            expand_bilibili_parts(&api, &song).await
        } else {
            None
        };
        let song = parts
            .as_ref()
            .and_then(|songs| songs.first())
            .unwrap_or(&song);
        let (enriched, track, lyrics) = tokio::join!(
            api.enrich_song_metadata(song),
            api.resolve_track(song),
            api.lyrics(song.platform, &song.id),
        );
        LoadOutcome {
            generation,
            resume_at,
            retries_left,
            parts,
            song: enriched,
            track,
            lyrics,
        }
    }));
}

/// 加载失败（拿不到播放链接，或 loadfile/set_pause 失败）时的落点：
/// 还有重试预算就跳到队列下一首继续加载，否则把错误写进状态栏。
fn handle_load_failure(
    app: &mut App,
    deps: &TuiDeps,
    resume_at: Option<f64>,
    retries_left: u32,
    err: String,
) {
    if retries_left > 0 && advance_after_load_failure(&mut app.queue) {
        start_load(app, deps, resume_at, retries_left - 1, false);
    } else if resume_at.is_some() {
        app.error = Some(format!("卡顿重连失败: {err}"));
    } else {
        app.error = Some(err);
    }
}

/// 后台加载任务回来后，在拥有 deps 的事件循环上下文里把结果落到播放状态
///（NEVER call load_current while holding the player mutex 的约束在这里天然满足：
/// 这段代码本来就不在任何 player 锁里跑）。
pub(super) async fn apply_load_outcome(
    app: &mut App,
    deps: &TuiDeps,
    outcome: LoadOutcome,
) -> Option<Song> {
    let song = outcome.song;
    if let Some(parts) = outcome.parts {
        app.queue.expand_current(parts);
    }
    app.queue.update_current(song.clone());
    match deps.store.backfill_album(&song) {
        Ok(true) => match deps.store.list() {
            Ok(playlists) => app.playlists = playlists,
            Err(e) => warn!(error = %e, "reload playlists after album backfill failed"),
        },
        Ok(false) => {}
        Err(e) => warn!(error = %e, "persist enriched album failed"),
    }

    let resume_at = outcome.resume_at;
    let retries_left = outcome.retries_left;
    let track = match outcome.track {
        Ok(t) => t,
        Err(e) => {
            let msg = format!("获取播放链接失败 {}: {e:#}", song.id);
            handle_load_failure(app, deps, resume_at, retries_left, msg);
            return None;
        }
    };
    deps.relay.set_track(track).await;
    {
        let mut player = deps.player.lock().await;
        if let Err(e) = player.loadfile(&deps.relay.current_url()).await {
            handle_load_failure(app, deps, resume_at, retries_left, e.to_string());
            return None;
        }
        if let Err(e) = player.set_pause(false).await {
            handle_load_failure(app, deps, resume_at, retries_left, e.to_string());
            return None;
        }
    }

    match outcome.lyrics {
        Ok(text) => {
            app.lyrics = lyrics_state(&text);
            app.status_message = format!("正在播放 {}", song.name);
        }
        Err(e) => {
            app.lyrics = LyricsState::default();
            app.status_message = format!("正在播放 {}（无歌词: {e}）", song.name);
        }
    }

    if let Some(resume_at) = resume_at {
        if resume_at > 0.0 {
            let player = deps.player.lock().await;
            if let Err(e) = player.seek_absolute(resume_at).await {
                app.error = Some(format!("卡顿重连失败: {e}"));
                return Some(song);
            }
        }
        app.last_progress_pos = resume_at;
        app.last_progress_at = Instant::now();
        app.status_message = format!("已重新连接，跳转到 {resume_at:.0}s");
    }
    Some(song)
}

/// 兼容原签名的薄包装：发起后台加载，同步部分总是成功。真正的失败（拿不到播放
/// 链接、mpv loadfile 失败等）在后台任务回来后由 [`apply_load_outcome`] 写进 `app.error`。
pub(super) async fn load_current(app: &mut App, deps: &TuiDeps) -> Result<()> {
    // 手动换歌：还在拉的分 P 列表不再需要，回来也不弹面板
    cancel_parts_request(app);
    start_load(app, deps, None, 0, false);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_track_skips_sequential_but_not_loop_one() {
        fn song(id: &str) -> Song {
            Song {
                platform: Platform::Qq,
                id: id.into(),
                name: id.into(),
                artists: vec![],
                album: None,
                duration_ms: None,
                cover_url: None,
            }
        }

        let mut sequential = PlayQueue::from_songs(vec![song("a"), song("b")]);
        assert!(advance_after_load_failure(&mut sequential));
        assert_eq!(sequential.current().map(|song| song.id.as_str()), Some("b"));

        let mut loop_one = PlayQueue::from_songs(vec![song("a")]);
        loop_one.set_mode(PlayMode::LoopOne);
        assert!(!advance_after_load_failure(&mut loop_one));
        assert_eq!(loop_one.current().map(|song| song.id.as_str()), Some("a"));
    }
}
