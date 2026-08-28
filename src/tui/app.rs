use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use tokio::sync::Mutex;
use tracing::warn;

use super::events::{poll_event, AppEvent};
use super::ui;
use crate::api::{bilibili_part_song, has_explicit_page, ApiClient, VideoParts};
use crate::config::ProxyDecision;
use crate::lyrics::lyrics_state_from_lrc;
use crate::models::{
    LoginState, LyricsState, Platform, PlatformLoginInfo, PlayMode, Playlist, Quality, Song,
};
use crate::player::{MpvPlayer, PlaybackSnapshot};
use crate::playlist::{PlayQueue, PlaylistStore};
use crate::relay::AudioRelay;

/// 方案 C 里歌单是顶部标签行（Tab / ⇧Tab 切换），不再是一个可聚焦的面板，
/// 所以列表主体只有「当前歌单的歌」和「搜索结果」两种内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    Songs,
    Search,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Search,
}

/// 主体区域的两种视图：列表（歌单/歌曲/队列）与播放页（封面 + 大歌词）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    List,
    Play,
}

impl ViewMode {
    pub fn toggled(self) -> Self {
        match self {
            Self::List => Self::Play,
            Self::Play => Self::List,
        }
    }
}

pub struct App {
    pub playlists: Vec<Playlist>,
    pub playlist_cursor: usize,
    pub song_cursor: usize,
    pub search_results: Vec<Song>,
    pub search_cursor: usize,
    pub focus: FocusPane,
    pub input_mode: InputMode,
    pub input_buffer: String,
    pub queue: PlayQueue,
    pub snap: PlaybackSnapshot,
    pub lyrics: LyricsState,
    pub status_message: String,
    pub proxy_active: bool,
    pub error: Option<String>,
    /// v 切换：列表 ⇄ 播放页
    pub view: ViewMode,
    /// 当前帧进度条的屏幕区域（渲染时每帧重写），鼠标点击 seek 的命中区
    pub hit_progress: Option<Rect>,
    /// b 切换：播放页封面用纯 ASCII 渲染（块字符错位时的回退），默认 Unicode
    pub logo_ascii: bool,
    /// Q 切换：播放队列浮层（方案 C 把常驻队列列换成了按需浮层）
    pub show_queue: bool,
    /// L 切换：登录状态浮层（打开时后台汇总三平台凭证，不阻塞界面）
    pub show_login: bool,
    /// 最近一次按 L 拉到的登录信息；空表示还没拉到过
    pub login_infos: Vec<PlatformLoginInfo>,
    /// 进行中的登录状态拉取任务（B站实时校验走网络，不能卡在事件循环里）
    pub login_task: Option<tokio::task::JoinHandle<Vec<PlatformLoginInfo>>>,
    /// ? 切换：快捷键浮层
    pub show_help: bool,
    /// p 切换：B站分 P 面板（选中歌曲是 B 站视频时拉取全部分 P）
    pub show_parts: bool,
    /// 分 P 面板内容；None 表示未打开过
    pub parts: Option<VideoParts>,
    pub parts_cursor: usize,
    /// 分 P 面板是否持有焦点。面板打开时默认持焦点（弹出来就是为了马上操作），
    /// Tab 才切回主列表
    pub parts_focused: bool,
    /// a 切换：「选择歌单」浮层。搜索命中 / 分 P 面板按 a（或 A）时弹出，
    /// 打开即持焦点：j/k 选歌单，Enter 确认，Esc 取消
    pub show_add_picker: bool,
    pub add_picker_cursor: usize,
    /// 待加入歌单的歌曲（确认前暂存）
    pub pending_add: Vec<Song>,
    /// 顶栏展示用
    pub quality: Quality,
    pub login_netease: bool,
    pub login_qq: bool,
    pub login_bilibili: bool,
    /// 卡顿看门狗：上次观测到 time_pos 前进时的位置与时刻。
    pub last_progress_pos: f64,
    pub last_progress_at: Instant,
}

/// 网络中断导致 time_pos 停滞超过这个时长（且未暂停、未 eof）就判定为卡死，触发重连。
const STALL_TIMEOUT: Duration = Duration::from_secs(8);

pub struct TuiDeps {
    pub api: Arc<ApiClient>,
    pub store: PlaylistStore,
    pub relay: AudioRelay,
    pub player: Arc<Mutex<MpvPlayer>>,
    pub proxy: ProxyDecision,
    /// 双平台搜索时优先的平台
    pub prefer: Platform,
    /// 顶栏展示的音质档位（来自 config）
    pub quality: Quality,
}

pub async fn run_tui(deps: TuiDeps) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let playlists = deps.store.list().unwrap_or_default();
    let mut app = App {
        playlists,
        playlist_cursor: 0,
        song_cursor: 0,
        search_results: Vec::new(),
        search_cursor: 0,
        focus: FocusPane::Songs,
        input_mode: InputMode::Normal,
        input_buffer: String::new(),
        queue: PlayQueue::default(),
        snap: PlaybackSnapshot::default(),
        lyrics: LyricsState::default(),
        status_message: "就绪".into(),
        proxy_active: deps.proxy.as_url().is_some(),
        error: None,
        view: ViewMode::List,
        hit_progress: None,
        logo_ascii: false,
        show_queue: false,
        show_login: false,
        login_infos: Vec::new(),
        login_task: None,
        show_help: false,
        show_parts: false,
        parts: None,
        parts_cursor: 0,
        parts_focused: false,
        show_add_picker: false,
        add_picker_cursor: 0,
        pending_add: Vec::new(),
        quality: deps.quality,
        login_netease: deps.api.is_logged_in(Platform::Netease),
        login_qq: deps.api.is_logged_in(Platform::Qq),
        login_bilibili: deps.api.is_logged_in(Platform::Bilibili),
        last_progress_pos: 0.0,
        last_progress_at: Instant::now(),
    };

    let result = run_loop(&mut terminal, &mut app, &deps).await;

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;
    result
}

async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    deps: &TuiDeps,
) -> Result<()> {
    let mut eof_latched = false;
    loop {
        // 登录状态拉取在后台跑（B站实时校验是网络请求），完成后同步顶栏圆点。
        if let Some(task) = app.login_task.take() {
            if task.is_finished() {
                if let Ok(infos) = task.await {
                    for info in &infos {
                        let ok = info.state == LoginState::LoggedIn;
                        match info.platform {
                            Platform::Netease => app.login_netease = ok,
                            Platform::Qq => app.login_qq = ok,
                            Platform::Bilibili => app.login_bilibili = ok,
                            Platform::Local => {}
                        }
                    }
                    app.login_infos = infos;
                    if app.show_login {
                        app.status_message = "登录状态已更新".into();
                    }
                }
            } else {
                app.login_task = Some(task);
            }
        }

        // Snapshot under lock, but NEVER call load_current while holding the player mutex
        // (load_current re-locks the same non-reentrant tokio Mutex → deadlock on EOF).
        let mut should_load_next = false;
        let mut stalled = false;
        {
            let mut player = deps.player.lock().await;
            if let Err(e) = player.ensure_alive().await {
                app.error = Some(format!("mpv: {e}"));
            }
            if let Ok(snap) = player.snapshot().await {
                app.snap = snap;
                app.lyrics.update_index(app.snap.time_pos);
                let advanced = if app.snap.eof && !eof_latched {
                    app.queue.advance()
                } else {
                    false
                };
                let (new_latch, load) =
                    crate::api::should_load_after_eof(app.snap.eof, eof_latched, advanced);
                eof_latched = new_latch;
                should_load_next = load;
                stalled = !should_load_next && note_progress_and_check_stall(app);
            }
        }
        if should_load_next {
            if let Err(e) = load_after_eof(app, deps).await {
                app.error = Some(e.to_string());
            }
        } else if stalled {
            if let Err(e) = recover_stalled_playback(app, deps).await {
                app.error = Some(format!("卡顿重连失败: {e}"));
            }
        }

        terminal.draw(|f| ui::draw(f, app))?;

        let Some(ev) = poll_event(
            Duration::from_millis(200),
            app.input_mode == InputMode::Search,
        )?
        else {
            continue;
        };

        if app.input_mode == InputMode::Search {
            match ev {
                AppEvent::Quit => {
                    app.input_mode = InputMode::Normal;
                    app.input_buffer.clear();
                    app.status_message = "已取消搜索".into();
                }
                AppEvent::Enter => {
                    let kw = app.input_buffer.trim().to_string();
                    app.input_mode = InputMode::Normal;
                    app.input_buffer.clear();
                    if !kw.is_empty() {
                        match search_all(&deps.api, &kw, deps.prefer).await {
                            Ok(songs) => {
                                app.search_results = songs;
                                app.search_cursor = 0;
                                app.focus = FocusPane::Search;
                                app.view = ViewMode::List;
                                app.status_message =
                                    format!("找到 {} 首", app.search_results.len());
                            }
                            Err(e) => {
                                app.error = Some(e.to_string());
                                app.status_message = "搜索失败".into();
                            }
                        }
                    }
                }
                AppEvent::Backspace => {
                    app.input_buffer.pop();
                }
                AppEvent::Char(c) => {
                    app.input_buffer.push(c);
                }
                // While searching, j/k etc. become literal chars if Char; map_key sends dedicated events.
                // Treat unhandled navigation as ignore.
                _ => {}
            }
            continue;
        }

        // 帮助浮层打开时吞掉导航键，只留关闭与退出。
        if app.show_help {
            match ev {
                AppEvent::Quit => break,
                AppEvent::Escape | AppEvent::ToggleHelp => app.show_help = false,
                _ => {}
            }
            continue;
        }

        // 「选择歌单」浮层打开即持焦点：j/k 选歌单，Enter 确认，Esc/a 取消。
        if app.show_add_picker {
            match ev {
                AppEvent::Quit => break,
                AppEvent::Escape | AppEvent::Add => {
                    close_add_picker(app);
                    app.status_message = "已取消加入歌单".into();
                }
                AppEvent::Up => {
                    if app.add_picker_cursor > 0 {
                        app.add_picker_cursor -= 1;
                    }
                }
                AppEvent::Down => {
                    if app.add_picker_cursor + 1 < app.playlists.len() {
                        app.add_picker_cursor += 1;
                    }
                }
                AppEvent::Enter => confirm_add_picker(app, deps),
                _ => {}
            }
            if let Some(err) = app.error.take() {
                app.status_message = err;
            }
            continue;
        }

        // 登录浮层打开时吞掉导航键，只留关闭与退出。
        if app.show_login {
            match ev {
                AppEvent::Quit => break,
                AppEvent::Escape | AppEvent::ToggleLogin => app.show_login = false,
                _ => {}
            }
            continue;
        }

        match ev {
            AppEvent::Quit => break,
            // Esc 先关分 P 面板，再退出搜索结果视图，最后才退出程序
            AppEvent::Escape => {
                if app.show_parts {
                    close_parts(app);
                    app.status_message = "已关闭分 P 面板".into();
                } else if app.search_results.is_empty() {
                    break;
                } else {
                    app.search_results.clear();
                    app.search_cursor = 0;
                    app.focus = FocusPane::Songs;
                    app.status_message = "已返回歌单".into();
                }
            }
            AppEvent::ToggleHelp => app.show_help = true,
            AppEvent::ToggleQueue => {
                app.show_queue = !app.show_queue;
                app.status_message = if app.show_queue {
                    "队列浮层：开".into()
                } else {
                    "队列浮层：关".into()
                };
            }
            AppEvent::ToggleLogin => {
                app.show_login = true;
                // 正在拉就不重复起任务；完成后 loop 顶部回收结果
                if app.login_task.is_none() {
                    app.status_message = "正在检查登录状态…".into();
                    let api = Arc::clone(&deps.api);
                    app.login_task = Some(tokio::spawn(async move { api.login_statuses().await }));
                }
            }
            AppEvent::ToggleView => {
                app.view = app.view.toggled();
            }
            AppEvent::ToggleLogoStyle => {
                app.logo_ascii = !app.logo_ascii;
                app.status_message = if app.logo_ascii {
                    "封面：ASCII".into()
                } else {
                    "封面：Unicode".into()
                };
            }
            AppEvent::NextPlaylist => {
                if app.show_parts {
                    app.parts_focused = !app.parts_focused;
                    app.status_message = if app.parts_focused {
                        "焦点：分 P 面板（j/k 选 P，Enter 播放，a 加此 P，A 加全部）".into()
                    } else {
                        "焦点：主列表".into()
                    };
                } else {
                    shift_playlist(app, 1);
                }
            }
            AppEvent::PrevPlaylist => {
                if app.show_parts {
                    app.parts_focused = !app.parts_focused;
                } else {
                    shift_playlist(app, -1);
                }
            }
            AppEvent::Up => {
                if app.show_parts && app.parts_focused {
                    if app.parts_cursor > 0 {
                        app.parts_cursor -= 1;
                    }
                } else {
                    match app.focus {
                        FocusPane::Songs => {
                            if app.song_cursor > 0 {
                                app.song_cursor -= 1;
                            }
                        }
                        FocusPane::Search => {
                            if app.search_cursor > 0 {
                                app.search_cursor -= 1;
                            }
                        }
                    }
                }
            }
            AppEvent::Down => {
                if app.show_parts && app.parts_focused {
                    let len = app.parts.as_ref().map(|v| v.parts.len()).unwrap_or(0);
                    if app.parts_cursor + 1 < len {
                        app.parts_cursor += 1;
                    }
                } else {
                    match app.focus {
                        FocusPane::Songs => {
                            let len = app
                                .playlists
                                .get(app.playlist_cursor)
                                .map(|p| p.songs.len())
                                .unwrap_or(0);
                            if app.song_cursor + 1 < len {
                                app.song_cursor += 1;
                            }
                        }
                        FocusPane::Search => {
                            if app.search_cursor + 1 < app.search_results.len() {
                                app.search_cursor += 1;
                            }
                        }
                    }
                }
            }
            AppEvent::Enter => {
                if app.show_parts && app.parts_focused {
                    // 焦点在分 P 面板：从选中的 P 开始往后顺序连播
                    if let Some(v) = app.parts.clone() {
                        if app.parts_cursor < v.parts.len() {
                            let songs: Vec<Song> = v.parts[app.parts_cursor..]
                                .iter()
                                .map(|p| bilibili_part_song(&v, p))
                                .collect();
                            let from = v.parts[app.parts_cursor].page;
                            let remain = songs.len();
                            app.queue = PlayQueue::from_songs(songs);
                            close_parts(app);
                            app.status_message =
                                format!("从 P{from} 开始连播（还剩 {remain} P）");
                            if let Err(e) = load_current(app, deps).await {
                                app.error = Some(e.to_string());
                            }
                        }
                    }
                } else {
                    match app.focus {
                        FocusPane::Songs => {
                            // 歌单播放：选中的 B 站多 P 视频就地展开为全部 P，从 P1 播起，
                            // 播完继续歌单后续曲目
                            let pl_songs = app
                                .playlists
                                .get(app.playlist_cursor)
                                .map(|pl| pl.songs.clone());
                            if let Some(mut songs) = pl_songs {
                                if let Some(sel) = songs.get(app.song_cursor).cloned() {
                                    let expanded = expand_bilibili_parts(&deps.api, sel).await;
                                    if let Some(parts) = expanded {
                                        app.status_message =
                                            format!("多 P 视频：已展开 {} P 连播", parts.len());
                                        songs.splice(app.song_cursor..app.song_cursor + 1, parts);
                                    }
                                }
                                app.queue = PlayQueue::from_songs(songs);
                                app.queue.jump(app.song_cursor);
                                if let Err(e) = load_current(app, deps).await {
                                    app.error = Some(e.to_string());
                                }
                            }
                        }
                        FocusPane::Search => {
                            if let Some(song) =
                                app.search_results.get(app.search_cursor).cloned()
                            {
                                // B 站多 P 视频：默认按 P 顺序从第一个开始连播
                                let songs = expand_bilibili_parts(&deps.api, song.clone())
                                    .await
                                    .unwrap_or_else(|| vec![song]);
                                if songs.len() > 1 {
                                    app.status_message =
                                        format!("多 P 视频：共 {} P，按顺序连播", songs.len());
                                }
                                app.queue = PlayQueue::from_songs(songs);
                                if let Err(e) = load_current(app, deps).await {
                                    app.error = Some(e.to_string());
                                }
                            }
                        }
                    }
                }
            }
            AppEvent::Space => {
                let player = deps.player.lock().await;
                let _ = player.toggle_pause().await;
            }
            AppEvent::Next => {
                if app.queue.next_manual() {
                    if let Err(e) = load_current(app, deps).await {
                        app.error = Some(e.to_string());
                    }
                }
            }
            AppEvent::Prev => {
                if app.queue.prev_manual() {
                    if let Err(e) = load_current(app, deps).await {
                        app.error = Some(e.to_string());
                    }
                }
            }
            AppEvent::Search => {
                app.input_mode = InputMode::Search;
                app.input_buffer.clear();
                app.status_message = "输入关键词后按 Enter 搜索，Esc 取消".into();
            }
            AppEvent::Add => {
                if app.show_parts && app.parts_focused {
                    // 分 P 面板：单 P 弹出歌单选择
                    if let Some(v) = app.parts.clone() {
                        if let Some(part) = v.parts.get(app.parts_cursor) {
                            open_add_picker(app, vec![bilibili_part_song(&v, part)]);
                        }
                    }
                } else if app.focus == FocusPane::Search {
                    if let Some(song) = app.search_results.get(app.search_cursor).cloned() {
                        open_add_picker(app, vec![song]);
                    } else {
                        app.status_message = "没有选中的搜索结果".into();
                    }
                } else {
                    app.status_message = "a：在搜索结果或分 P 面板中选歌加入歌单".into();
                }
            }
            AppEvent::AddAll => {
                // 分 P 面板开着（不限焦点）：整个视频的全部 P 弹出歌单选择
                if let Some(v) = app.parts.clone().filter(|_| app.show_parts) {
                    let songs: Vec<Song> =
                        v.parts.iter().map(|p| bilibili_part_song(&v, p)).collect();
                    open_add_picker(app, songs);
                } else {
                    app.status_message = "先按 p 打开 B 站视频的分 P 面板".into();
                }
            }
            AppEvent::ToggleParts => toggle_parts(app, deps).await,
            AppEvent::VolumeUp => nudge_volume(app, deps, 5.0).await,
            AppEvent::VolumeDown => nudge_volume(app, deps, -5.0).await,
            AppEvent::SeekForward => {
                let player = deps.player.lock().await;
                let _ = player.seek_relative(5.0).await;
            }
            AppEvent::SeekBack => {
                let player = deps.player.lock().await;
                let _ = player.seek_relative(-5.0).await;
            }
            AppEvent::MouseDown { x, y } => seek_from_click(app, deps, x, y).await,
            AppEvent::CycleMode => {
                app.queue.cycle_mode();
                app.status_message = format!("模式: {}", app.queue.mode.label());
            }
            AppEvent::MoveSongUp => {
                if let Err(e) = move_selected_song(app, deps, -1) {
                    app.error = Some(e.to_string());
                }
            }
            AppEvent::MoveSongDown => {
                if let Err(e) = move_selected_song(app, deps, 1) {
                    app.error = Some(e.to_string());
                }
            }
            AppEvent::Char(_) | AppEvent::Backspace | AppEvent::Tick => {}
        }

        if let Some(err) = app.error.take() {
            app.status_message = err;
        }
    }
    Ok(())
}

/// Tab / ⇧Tab 切歌单。切走时丢掉搜索结果，回到该歌单的歌曲列表。
fn shift_playlist(app: &mut App, delta: i32) {
    let n = app.playlists.len();
    if n == 0 {
        app.status_message = "还没有歌单".into();
        return;
    }
    let cur = app.playlist_cursor as i32;
    app.playlist_cursor = (cur + delta).rem_euclid(n as i32) as usize;
    app.song_cursor = 0;
    app.search_results.clear();
    app.search_cursor = 0;
    app.focus = FocusPane::Songs;
    app.view = ViewMode::List;
}

fn close_parts(app: &mut App) {
    app.show_parts = false;
    app.parts = None;
    app.parts_cursor = 0;
    app.parts_focused = false;
}

/// p：开/关 B站分 P 面板。打开时按选中歌曲（搜索结果或歌单条目）拉取全部分 P。
async fn toggle_parts(app: &mut App, deps: &TuiDeps) {
    if app.show_parts {
        close_parts(app);
        return;
    }
    let song = match app.focus {
        FocusPane::Songs => app
            .playlists
            .get(app.playlist_cursor)
            .and_then(|pl| pl.songs.get(app.song_cursor))
            .cloned(),
        FocusPane::Search => app.search_results.get(app.search_cursor).cloned(),
    };
    let Some(song) = song else {
        app.status_message = "没有选中的歌曲".into();
        return;
    };
    if song.platform != Platform::Bilibili {
        app.status_message = "仅 B 站视频支持分 P".into();
        return;
    }
    app.status_message = "拉取分 P 列表…".into();
    match deps.api.bilibili_parts(&song.id).await {
        Ok(v) if v.parts.len() > 1 => {
            let n = v.parts.len();
            app.parts = Some(v);
            app.parts_cursor = 0;
            // 面板打开即持焦点：弹出来就是为了马上选 P，不该再按一次 Tab
            app.parts_focused = true;
            app.show_parts = true;
            app.status_message = format!("共 {n} P，j/k 选择，Enter 播放，Tab 返回主列表");
        }
        Ok(_) => app.status_message = "该视频只有一个分 P".into(),
        Err(e) => app.error = Some(format!("分 P 拉取失败: {e}")),
    }
}

/// B 站多 P 视频（未显式指定 P）展开为按 P 顺序的全部条目；否则返回 None。
async fn expand_bilibili_parts(api: &ApiClient, song: Song) -> Option<Vec<Song>> {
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

/// a：把待加入的歌曲暂存起来并弹出歌单选择浮层（打开即持焦点）。
fn open_add_picker(app: &mut App, songs: Vec<Song>) {
    if app.playlists.is_empty() {
        app.status_message = "还没有歌单，无法加入".into();
        return;
    }
    let n = songs.len();
    app.pending_add = songs;
    // 默认停在当前歌单上，多数情况下就是要加到这里
    app.add_picker_cursor = app.playlist_cursor.min(app.playlists.len() - 1);
    app.show_add_picker = true;
    app.status_message = if n > 1 {
        format!("选择歌单（{n} 首）：j/k 移动，Enter 确认，Esc 取消")
    } else {
        "选择歌单：j/k 移动，Enter 确认，Esc 取消".into()
    };
}

fn close_add_picker(app: &mut App) {
    app.show_add_picker = false;
    app.pending_add.clear();
    app.add_picker_cursor = 0;
}

/// 浮层里按 Enter：把暂存的歌曲加进选中的歌单。
fn confirm_add_picker(app: &mut App, deps: &TuiDeps) {
    let songs = std::mem::take(&mut app.pending_add);
    let idx = app.add_picker_cursor;
    app.show_add_picker = false;
    app.add_picker_cursor = 0;
    add_songs_to_playlist(app, deps, idx, songs);
}

/// 一组歌曲加入指定歌单并刷新本地缓存的歌单列表。
fn add_songs_to_playlist(app: &mut App, deps: &TuiDeps, pl_idx: usize, songs: Vec<Song>) {
    let Some(pl) = app.playlists.get(pl_idx) else {
        app.status_message = "没有选中的歌单".into();
        return;
    };
    let total = songs.len();
    let pl_id = pl.id.clone();
    let pl_name = pl.name.clone();
    let mut added = 0usize;
    for song in songs {
        match deps.store.add_song(&pl_id, song) {
            Ok(_) => added += 1,
            Err(e) => {
                app.error = Some(format!("加入歌单失败: {e}"));
                break;
            }
        }
    }
    app.playlists = deps.store.list().unwrap_or_default();
    app.status_message = if total <= 1 {
        format!("已加入歌单「{pl_name}」")
    } else {
        format!("已把 {added}/{total} P 加入歌单「{pl_name}」")
    };
}

/// `+` / `-` 调音量。失败不再吞掉——音量看不见就是当初被删掉的原因。
async fn nudge_volume(app: &mut App, deps: &TuiDeps, delta: f64) {
    let Some(cur) = app.snap.volume else {
        // AO 要等第一次 loadfile 才初始化，此前 ao-volume 根本不存在。
        app.status_message = "先放一首歌才能调音量".into();
        return;
    };
    let next = (cur + delta).clamp(0.0, 100.0);
    let player = deps.player.lock().await;
    match player.set_volume(next).await {
        Ok(()) => app.status_message = format!("音量 {next:.0}%"),
        Err(e) => app.error = Some(format!("音量设置失败: {e}")),
    }
}

/// 命中则返回落点比例 [0,1]；条外（其它行 / 条左右 / 零宽）返回 None。
fn click_seek_ratio(bar: Rect, x: u16, y: u16) -> Option<f64> {
    if bar.width == 0 || y != bar.y || x < bar.x || x >= bar.x + bar.width {
        return None;
    }
    Some(((x - bar.x) as f64 / bar.width as f64).clamp(0.0, 1.0))
}

/// 鼠标点击进度条：按落点比例 seek 到绝对位置。命中区由渲染层每帧记录，
/// 点击换算和显示用的是同一个 Rect，落点不会和 ● 把手错位。
async fn seek_from_click(app: &mut App, deps: &TuiDeps, x: u16, y: u16) {
    let Some(bar) = app.hit_progress else {
        return;
    };
    let Some(ratio) = click_seek_ratio(bar, x, y) else {
        return;
    };
    let dur = app.snap.duration;
    if !dur.is_finite() || dur <= 0.0 {
        app.status_message = "时长未知，无法跳转".into();
        return;
    }
    let target = ratio * dur;
    {
        let player = deps.player.lock().await;
        if let Err(e) = player.seek_absolute(target).await {
            app.error = Some(format!("seek 失败: {e}"));
            return;
        }
    }
    // 立刻把快照、歌词与卡顿看门狗对齐到落点，不用等下一轮 200ms 轮询
    app.snap.time_pos = target;
    app.lyrics.update_index(target);
    app.last_progress_pos = target;
    app.last_progress_at = Instant::now();
    app.status_message = format!("跳转到 {}", ui::fmt_time(target));
}

async fn load_after_eof(app: &mut App, deps: &TuiDeps) -> Result<()> {
    let attempts = app.queue.len().max(1);
    let mut last_error = None;
    for attempt in 0..attempts {
        match load_current(app, deps).await {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 == attempts || !advance_after_load_failure(&mut app.queue) {
                    break;
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("播放队列没有可加载的歌曲")))
}

fn advance_after_load_failure(queue: &mut PlayQueue) -> bool {
    queue.mode != PlayMode::LoopOne && queue.advance()
}

/// 是否处于「本该前进却没前进」的卡顿观察窗口：有当前曲目、未暂停、未 eof、time_pos 没变。
fn is_stall_condition(has_current: bool, paused: bool, eof: bool, progressed: bool) -> bool {
    has_current && !paused && !eof && !progressed
}

/// 记录 time_pos 前进情况；未暂停/未 eof 但连续 [`STALL_TIMEOUT`] 没有前进则判定卡死。
fn note_progress_and_check_stall(app: &mut App) -> bool {
    let has_current = app.queue.current().is_some();
    let progressed = (app.snap.time_pos - app.last_progress_pos).abs() > 0.25;
    if !is_stall_condition(has_current, app.snap.paused, app.snap.eof, progressed) {
        app.last_progress_pos = app.snap.time_pos;
        app.last_progress_at = Instant::now();
        return false;
    }
    app.last_progress_at.elapsed() >= STALL_TIMEOUT
}

/// 网络中断导致 mpv 的流已死时，重新解析播放链接、reload，并跳回卡住前的位置。
async fn recover_stalled_playback(app: &mut App, deps: &TuiDeps) -> Result<()> {
    let resume_at = app.snap.time_pos;
    app.status_message = "播放卡顿，正在重新连接…".into();
    load_current(app, deps).await?;
    if resume_at > 0.0 {
        let player = deps.player.lock().await;
        player.seek_absolute(resume_at).await?;
    }
    app.last_progress_pos = resume_at;
    app.last_progress_at = Instant::now();
    app.status_message = format!("已重新连接，跳转到 {resume_at:.0}s");
    Ok(())
}

async fn search_all(api: &ApiClient, keyword: &str, prefer: Platform) -> Result<Vec<Song>> {
    // 三平台顺序：首选在前，其余固定顺序补齐；Bilibili 未登录时跳过
    let order = crate::cli::PlatformArg::All.as_online_platforms(prefer);
    let mut all = Vec::new();
    for p in order {
        if p == Platform::Bilibili && !api.is_logged_in(Platform::Bilibili) {
            continue;
        }
        match api.search(p, keyword, 15).await {
            Ok(mut s) => all.append(&mut s),
            Err(e) => warn!(%p, error = %e, "search platform failed"),
        }
    }
    Ok(all)
}

/// `delta`: -1 上移，+1 下移。仅在焦点为歌曲列表时生效。
fn move_selected_song(app: &mut App, deps: &TuiDeps, delta: i32) -> Result<()> {
    if app.focus != FocusPane::Songs {
        app.status_message = "搜索结果里不能调序，Esc 返回歌单后再试（K/J 或 Ctrl+↑/↓）".into();
        return Ok(());
    }
    let Some(pl) = app.playlists.get(app.playlist_cursor) else {
        app.status_message = "没有选中的歌单".into();
        return Ok(());
    };
    let from = app.song_cursor;
    let len = pl.songs.len();
    if len < 2 {
        app.status_message = "歌曲不足，无需调序".into();
        return Ok(());
    }
    let to = from as i32 + delta;
    if to < 0 || to >= len as i32 {
        app.status_message = "已经到顶/底了".into();
        return Ok(());
    }
    let to = to as usize;
    let pl_id = pl.id.clone();
    deps.store.reorder(&pl_id, from, to)?;
    app.playlists = deps.store.list().unwrap_or_default();
    // 光标跟随被移动的那一首
    app.song_cursor = to;
    app.status_message = format!("已调序：{from} → {to}");
    Ok(())
}

async fn load_current(app: &mut App, deps: &TuiDeps) -> Result<()> {
    let Some(mut song) = app.queue.current().cloned() else {
        return Ok(());
    };
    // 缺专辑等元数据时按歌曲所属平台补全，并写回队列供播放条/列表展示
    song = deps.api.enrich_song_metadata(&song).await;
    app.queue.update_current(song.clone());
    match deps.store.backfill_album(&song) {
        Ok(true) => match deps.store.list() {
            Ok(playlists) => app.playlists = playlists,
            Err(e) => warn!(error = %e, "reload playlists after album backfill failed"),
        },
        Ok(false) => {}
        Err(e) => warn!(error = %e, "persist enriched album failed"),
    }

    app.status_message = format!("加载中 {}", song.name);
    let track = deps
        .api
        .resolve_track(&song)
        .await
        .with_context(|| format!("获取播放链接失败 {}", song.id))?;
    deps.relay.set_track(track).await;

    {
        let mut player = deps.player.lock().await;
        player.loadfile(&deps.relay.current_url()).await?;
        player.set_pause(false).await?;
    }

    match deps.api.lyrics(song.platform, &song.id).await {
        Ok(lrc) => {
            app.lyrics = lyrics_state_from_lrc(&lrc);
            app.status_message = format!("正在播放 {}", song.name);
        }
        Err(e) => {
            app.lyrics = LyricsState::default();
            app.status_message = format!("正在播放 {}（无歌词: {e}）", song.name);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_seek_ratio_maps_hit_to_unit_interval() {
        let bar = Rect::new(7, 10, 40, 1);
        assert_eq!(click_seek_ratio(bar, 7, 10), Some(0.0));
        assert_eq!(click_seek_ratio(bar, 26, 10), Some(0.475));
        assert_eq!(click_seek_ratio(bar, 46, 10), Some(0.975));
        // 条外一律 None：其它行、条左、条右（含右端点）、零宽条
        assert_eq!(click_seek_ratio(bar, 26, 11), None);
        assert_eq!(click_seek_ratio(bar, 6, 10), None);
        assert_eq!(click_seek_ratio(bar, 47, 10), None);
        assert_eq!(click_seek_ratio(Rect::new(7, 10, 0, 1), 7, 10), None);
    }

    #[test]
    fn stall_condition_requires_current_unpaused_not_eof_and_no_progress() {
        assert!(is_stall_condition(true, false, false, false));
        assert!(!is_stall_condition(false, false, false, false)); // 没有当前曲目
        assert!(!is_stall_condition(true, true, false, false)); // 暂停中
        assert!(!is_stall_condition(true, false, true, false)); // 已 eof
        assert!(!is_stall_condition(true, false, false, true)); // 正常前进
    }

    #[test]
    fn view_mode_toggles() {
        assert_eq!(ViewMode::List.toggled(), ViewMode::Play);
        assert_eq!(ViewMode::Play.toggled(), ViewMode::List);
    }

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
