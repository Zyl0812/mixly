//! 切歌加载与预取。
//!
//! 一次加载分成两条互不等待的后台任务：取播放链接（拿到就出声）和取歌词 / 元数据
//! （晚到就晚显示）。歌播到后段时提前取好下一首，切歌基本无缝。
//! 另外负责坏曲目跳过、卡顿重连与断点续播。

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::oneshot;
use tracing::{info, warn};

use super::app::{cancel_parts_request, App, BgMsg, TuiDeps};
use super::library::reload_playlists;
use super::ui::fmt_time;
use crate::api::{bilibili_part_song, has_explicit_page, ApiClient};
use crate::lyrics::lyrics_state;
use crate::models::{LyricText, LyricsState, Platform, PlayMode, Song};
use crate::playlist::PlayQueue;
use crate::prefetch::{should_prefetch, try_take_finished, PrefetchJob, PrefetchedTrack};
use crate::relay::TrackSource;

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

/// 一次加载的意图。默认值就是「手动切歌，从头放」。
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct LoadOptions {
    /// 从第几秒开始放
    start_at: f64,
    /// 断流后的重连：同一首歌，歌词等保持不动
    reconnect: bool,
    /// 失败后还能往下跳几首（只有自动切歌才跳，手动切歌失败直接报错）
    retries_left: u32,
    /// B 站多 P 视频展开成逐 P 的队列
    expand_parts: bool,
}

impl LoadOptions {
    /// 用户在列表里选中播放。
    pub(super) fn picked() -> Self {
        Self {
            expand_parts: true,
            ..Self::default()
        }
    }
}

/// eof 自动切下一首：失败时后台回收阶段会自动跳过坏曲目，最多尝试 queue.len() 首。
pub(super) fn load_after_eof(app: &mut App, deps: &TuiDeps) {
    let options = LoadOptions {
        retries_left: app.queue.len().saturating_sub(1) as u32,
        ..LoadOptions::default()
    };
    start_load(app, deps, options);
}

/// 手动换歌（上一首 / 下一首 / 控制指令）。真正的失败（拿不到播放链接、mpv 加载失败）
/// 在后台任务回来后由 [`apply_load_outcome`] 写进 `app.error`。
pub(super) fn load_current(app: &mut App, deps: &TuiDeps) {
    // 还在拉的分 P 列表不再需要，回来也不弹面板
    cancel_parts_request(app);
    start_load(app, deps, LoadOptions::default());
}

/// 空格 / 点击暂停键。刚恢复出来的队列还没加载过，这时是「从上次的位置接着放」。
pub(super) async fn toggle_play(app: &mut App, deps: &TuiDeps) {
    if let Some(position) = app.resume_at {
        let options = LoadOptions {
            start_at: position,
            ..LoadOptions::default()
        };
        start_load(app, deps, options);
        return;
    }
    let player = deps.player.lock().await;
    let _ = player.toggle_pause().await;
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

/// 网络中断导致 mpv 的流已死时，重新解析播放链接，从卡住的位置接着放。
pub(super) fn recover_stalled_playback(app: &mut App, deps: &TuiDeps) {
    let options = LoadOptions {
        start_at: app.snap.time_pos,
        reconnect: true,
        ..LoadOptions::default()
    };
    start_load(app, deps, options);
    app.status_message = "播放卡顿，正在重新连接…".into();
}

/// 音源：提前取好的，或刚解析出来的。
///
/// 预取的临时文件归 [`PrefetchedTrack`] 管，交给中继之前加载被放弃时会自动删掉。
enum ReadyTrack {
    Prefetched(PrefetchedTrack),
    Resolved(TrackSource),
}

impl ReadyTrack {
    fn into_source(self) -> TrackSource {
        match self {
            Self::Prefetched(p) => p.into_track(),
            Self::Resolved(t) => t,
        }
    }
}

/// [`start_load`] 取链接任务的结果。`generation` 对不上说明用户又切了别的歌，整个丢弃。
pub struct LoadOutcome {
    pub(super) generation: u64,
    options: LoadOptions,
    parts: Option<Vec<Song>>,
    track: Result<ReadyTrack>,
}

/// 歌词与补全后的元数据。可能比播放链接先到，也可能晚到。
pub struct SongMeta {
    generation: u64,
    song: Song,
    lyrics: Result<LyricText>,
}

/// 发起一次加载：同步段设状态栏 + 重置跑马灯，网络段全部在后台，立刻返回。
/// 上一次还没完成的加载会被中止。
pub(super) fn start_load(app: &mut App, deps: &TuiDeps, options: LoadOptions) {
    let Some(song) = app.queue.current().cloned() else {
        return;
    };
    cancel_load(app);
    app.resume_at = None;
    app.load_start = options.start_at;
    let generation = app.load_generation;
    app.status_message = format!("加载中 {}", song.name);
    if !options.reconnect {
        // 新歌从头开始滚动歌名
        app.marquee_epoch = Instant::now();
        // 切曲：曲目信息做一次短扫入（减少动态效果 / 失焦时不做）
        app.song_anim = app.motion_enabled().then(Instant::now);
    }
    let prefetched = app.prefetch.take(&song);
    let api = Arc::clone(&deps.api);
    // 多 P 视频要等展开后才知道第一 P 是谁，所以由取链接的任务告诉取元数据的任务
    let (target_tx, target_rx) = oneshot::channel::<Song>();
    app.load_task = Some(tokio::spawn(async move {
        let parts = if options.expand_parts {
            expand_bilibili_parts(&api, &song).await
        } else {
            None
        };
        let song = parts
            .as_ref()
            .and_then(|songs| songs.first())
            .unwrap_or(&song);
        let _ = target_tx.send(song.clone());
        let track = match prefetched {
            // 展开成多 P 后要放的已经不是原来那条
            Some(p) if p.matches(song) => Ok(ReadyTrack::Prefetched(p)),
            _ => api.resolve_track(song).await.map(ReadyTrack::Resolved),
        };
        LoadOutcome {
            generation,
            options,
            parts,
            track,
        }
    }));

    let api = Arc::clone(&deps.api);
    let tx = app.bg_tx.clone();
    app.meta_task = Some(tokio::spawn(async move {
        let Ok(song) = target_rx.await else {
            return;
        };
        let (enriched, lyrics) = tokio::join!(
            api.enrich_song_metadata(&song),
            api.lyrics(song.platform, &song.id),
        );
        let _ = tx.send(BgMsg::Meta(SongMeta {
            generation,
            song: enriched,
            lyrics,
        }));
    }));
}

/// 中止进行中的加载，并让已经在路上的结果作废。
fn cancel_load(app: &mut App) {
    if let Some(task) = app.load_task.take() {
        task.abort();
    }
    if let Some(task) = app.meta_task.take() {
        task.abort();
    }
    app.pending_meta = None;
    app.load_generation += 1;
}

/// 加载失败（拿不到播放链接，或 mpv 加载失败）时的落点：
/// 还有重试预算就跳到队列下一首继续加载，否则把错误写进状态栏。
fn handle_load_failure(app: &mut App, deps: &TuiDeps, options: LoadOptions, err: String) {
    if options.retries_left > 0 && advance_after_load_failure(&mut app.queue) {
        let next = LoadOptions {
            retries_left: options.retries_left - 1,
            ..LoadOptions::default()
        };
        start_load(app, deps, next);
        return;
    }
    // 歌没放出来，它的歌词也不要再换上来
    cancel_load(app);
    if options.start_at > 0.0 && !options.reconnect {
        // 续播没成功（比如还没联网）：进度留着，再按空格重试
        app.resume_at = Some(options.start_at);
    }
    app.error = Some(if options.reconnect {
        format!("卡顿重连失败: {err}")
    } else {
        err
    });
}

/// 取链接的任务回来后，把结果落到播放状态，返回开始播放的歌。
/// 只在事件循环里调用，此时没有持有 player 锁。
pub(super) async fn apply_load_outcome(
    app: &mut App,
    deps: &TuiDeps,
    outcome: LoadOutcome,
) -> Option<Song> {
    let options = outcome.options;
    if let Some(parts) = outcome.parts {
        app.queue.expand_current(parts);
    }
    let song = app.queue.current().cloned()?;
    let track = match outcome.track {
        Ok(t) => t.into_source(),
        Err(e) => {
            let msg = format!("获取播放链接失败 {}: {e:#}", song.id);
            handle_load_failure(app, deps, options, msg);
            return None;
        }
    };
    deps.relay.set_track(track).await;
    let started = {
        let mut player = deps.player.lock().await;
        let url = deps.relay.current_url();
        match player.loadfile_at(&url, options.start_at).await {
            Ok(()) => player.set_pause(false).await,
            Err(e) => Err(e),
        }
    };
    if let Err(e) = started {
        handle_load_failure(app, deps, options, e.to_string());
        return None;
    }

    app.last_progress_pos = options.start_at;
    app.last_progress_at = Instant::now();
    if options.reconnect {
        app.status_message = format!("已重新连接，从 {} 继续", fmt_time(options.start_at));
    } else {
        // 上一首的歌词先撤掉，新的到了再换上
        app.lyrics = LyricsState::default();
        app.status_message = if options.start_at > 0.0 {
            format!("继续播放 {}（{}）", song.name, fmt_time(options.start_at))
        } else {
            format!("正在播放 {}", song.name)
        };
    }
    Some(song)
}

/// 收下歌词与元数据。过期的直接丢弃；歌还没放出来就先存着。
pub(super) fn receive_meta(app: &mut App, meta: SongMeta) {
    if meta.generation == app.load_generation {
        app.pending_meta = Some(meta);
    }
}

/// 歌已经在放、元数据也到了：补全队列和歌单里的信息并换上歌词。
/// 返回补全后的歌，供状态栏快照使用。
pub(super) fn apply_pending_meta(app: &mut App, deps: &TuiDeps) -> Option<Song> {
    if app.load_task.is_some() {
        return None;
    }
    let meta = app.pending_meta.take()?;
    app.meta_task = None;
    let same = app
        .queue
        .current()
        .is_some_and(|s| s.platform == meta.song.platform && s.id == meta.song.id);
    if !same {
        return None;
    }
    app.queue.update_current(meta.song.clone());
    match deps.store.backfill_album(&meta.song) {
        Ok(true) => reload_playlists(app, &deps.store),
        Ok(false) => {}
        Err(e) => warn!(error = %e, "persist enriched album failed"),
    }
    match meta.lyrics {
        Ok(text) => {
            app.lyrics = lyrics_state(&text);
            app.lyrics.update_index(app.snap.time_pos);
        }
        Err(e) => {
            warn!(error = %e, "歌词获取失败");
            app.status_message = format!("正在播放 {}（无歌词: {e}）", meta.song.name);
        }
    }
    Some(meta.song)
}

/// 下一首的预取状态。
///
/// 网易云 / QQ 整段下载到临时文件，B 站只提前解析链接。每次快照后核对「下一首」是谁：
/// 换了播放模式、插了歌之后，不再是下一首的会被丢掉并重新取。
#[derive(Default)]
pub struct Prefetcher {
    job: Option<PrefetchJob>,
    ready: Option<PrefetchedTrack>,
    /// 预取失败过的歌，不反复重试；真切到它时走正常加载
    failed: Option<(Platform, String)>,
}

impl Prefetcher {
    /// 取走这首歌的预取结果。还没下完的直接放弃：等它下完反而比边下边播慢。
    fn take(&mut self, song: &Song) -> Option<PrefetchedTrack> {
        if let Some(job) = self.job.take() {
            job.abort();
        }
        self.failed = None;
        self.ready.take().filter(|p| p.matches(song))
    }

    /// 不再是下一首的预取丢掉（临时文件随之删除）。
    fn retain(&mut self, next: Option<&Song>) {
        if !matches!((&self.ready, next), (Some(p), Some(n)) if p.matches(n)) {
            self.ready = None;
        }
        if let Some(job) = self
            .job
            .take_if(|job| !next.is_some_and(|n| job.matches_song(n)))
        {
            job.abort();
        }
    }

    fn wants(&self, next: &Song) -> bool {
        self.job.is_none()
            && self.ready.is_none()
            && !matches!(&self.failed, Some((p, id)) if *p == next.platform && *id == next.id)
    }
}

/// 每次快照后调用：回收完成的预取，到时候了就开始取下一首。
pub(super) async fn tick_prefetch(app: &mut App, deps: &TuiDeps) {
    if let Some(job) = &app.prefetch.job {
        let key = (job.platform, job.id.clone());
        match try_take_finished(&mut app.prefetch.job).await {
            Some(Ok(track)) => app.prefetch.ready = Some(track),
            Some(Err(e)) => {
                warn!(error = %format!("{e:#}"), "预取失败，切歌时再实时获取");
                app.prefetch.failed = Some(key);
            }
            None => {}
        }
    }
    let next = app.queue.peek_next().cloned();
    app.prefetch.retain(next.as_ref());
    let Some(next) = next else {
        return;
    };
    if app.load_task.is_none()
        && should_prefetch(app.snap.time_pos, app.snap.duration)
        && app.prefetch.wants(&next)
    {
        info!(song = %next.display_line(), "开始预取下一首");
        app.prefetch.job = Some(PrefetchJob::spawn(
            Arc::clone(&deps.api),
            deps.http.clone(),
            next,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Quality;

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

    fn prefetched(dir: &std::path::Path, id: &str) -> (PrefetchedTrack, std::path::PathBuf) {
        let path = dir.join(id);
        std::fs::write(&path, b"audio").unwrap();
        let track = PrefetchedTrack {
            song: song(id),
            track: TrackSource {
                url: String::new(),
                platform: Platform::Qq,
                refresh: None,
                local_cache: Some(path.clone()),
                referer: None,
            },
            cache_path: path.clone(),
            ephemeral: true,
        };
        (track, path)
    }

    /// 队列变了（插歌、换模式）：不再是下一首的预取要丢掉，临时文件也要删。
    #[test]
    fn prefetch_follows_the_queue_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = Prefetcher::default();
        let (track, path) = prefetched(dir.path(), "b");
        p.ready = Some(track);
        p.retain(Some(&song("b")));
        assert!(!p.wants(&song("b")), "已经取好了");
        p.retain(Some(&song("c")));
        assert!(p.ready.is_none() && !path.exists());
        assert!(p.wants(&song("c")));

        p.failed = Some((Platform::Qq, "c".into()));
        assert!(!p.wants(&song("c")), "失败过的不反复重试");
        assert!(p.wants(&song("d")));
    }

    #[test]
    fn prefetched_track_is_only_used_for_its_own_song() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = Prefetcher::default();
        let (track, path) = prefetched(dir.path(), "b");
        p.ready = Some(track);
        assert!(p.take(&song("x")).is_none());
        assert!(!path.exists(), "用不上的缓存随手删掉");

        let (track, path) = prefetched(dir.path(), "b");
        p.ready = Some(track);
        let source = ReadyTrack::Prefetched(p.take(&song("b")).unwrap()).into_source();
        assert_eq!(source.local_cache.as_deref(), Some(path.as_path()));
        assert!(path.exists(), "交给中继后由中继负责删除");
    }

    /// 歌词先到也要等歌放出来；用户又切了歌，旧歌词就不能再用。
    #[test]
    fn metadata_waits_for_playback_and_stale_ones_are_dropped() {
        let mut app = App::new(Vec::new(), Platform::Qq, Quality::default());
        let meta = |generation| SongMeta {
            generation,
            song: song("a"),
            lyrics: Ok(LyricText::default()),
        };
        app.load_generation = 3;
        receive_meta(&mut app, meta(2));
        assert!(app.pending_meta.is_none());
        receive_meta(&mut app, meta(3));
        assert!(app.pending_meta.is_some());
        cancel_load(&mut app);
        assert!(app.pending_meta.is_none(), "重新加载时作废");
        receive_meta(&mut app, meta(3));
        assert!(app.pending_meta.is_none());
    }
}
