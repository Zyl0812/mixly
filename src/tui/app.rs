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

/// 可滚动行列表的命中区：屏幕区域 + 可视首行的数据下标 + 数据总长。
#[derive(Debug, Clone, Copy)]
pub struct RowZone {
    pub area: Rect,
    /// 可视区首行对应的数据下标（滚动窗口偏移，渲染时的 window_start）
    pub first_row: usize,
    /// 数据总行数（点击超出末行的空白区不算命中）
    pub len: usize,
}

impl RowZone {
    /// 命中则返回对应的数据下标
    pub fn index_at(&self, x: u16, y: u16) -> Option<usize> {
        if !point_in_rect(self.area, x, y) {
            return None;
        }
        let idx = self.first_row + (y - self.area.y) as usize;
        (idx < self.len).then_some(idx)
    }
}

/// 浮层种类（点外部关闭时的分支依据）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    Queue,
    Parts,
    AddPicker,
    Help,
    Login,
    /// 右键上下文菜单（歌曲行/歌单标签）
    ContextMenu,
}

/// 右键菜单作用的目标。行号在菜单打开时就记下；菜单存活期间列表数据不动
/// （菜单打开时导航键被吞掉），所以用下标是安全的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuTarget {
    /// 歌单视图第 i 行
    PlaylistSong(usize),
    /// 搜索结果第 i 行
    SearchSong(usize),
    /// 歌单标签第 i 个
    PlaylistTab(usize),
    /// 「模式」标签：列出全部播放模式
    PlayMode,
}

/// 右键菜单动作。标签集中在这里，渲染和执行用同一份，不会跑偏。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    Play,
    RemoveFromPlaylist,
    MoveUp,
    MoveDown,
    AddToPlaylist,
    DeletePlaylist,
    /// 直接把播放模式设为指定值（右键「模式」菜单）
    SetMode(PlayMode),
}

impl MenuAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Play => "播放",
            Self::RemoveFromPlaylist => "从歌单删除",
            Self::MoveUp => "上移一位",
            Self::MoveDown => "下移一位",
            Self::AddToPlaylist => "加入歌单…",
            Self::DeletePlaylist => "删除歌单",
            Self::SetMode(m) => m.label(),
        }
    }
}

/// 目标决定菜单内容：歌单里的歌能删能调序，搜索结果只能播放/入单，标签只删整单，
/// 「模式」标签列出全部播放模式（PlayMode 有运行期值，所以返回 Vec）。
pub fn menu_actions(target: MenuTarget) -> Vec<MenuAction> {
    match target {
        MenuTarget::PlaylistSong(_) => vec![
            MenuAction::Play,
            MenuAction::RemoveFromPlaylist,
            MenuAction::MoveUp,
            MenuAction::MoveDown,
        ],
        MenuTarget::SearchSong(_) => vec![MenuAction::Play, MenuAction::AddToPlaylist],
        MenuTarget::PlaylistTab(_) => vec![MenuAction::DeletePlaylist],
        MenuTarget::PlayMode => PlayMode::ALL.into_iter().map(MenuAction::SetMode).collect(),
    }
}

/// 打开中的右键菜单：目标 + 弹出锚点（屏幕坐标）+ 高亮项。
#[derive(Debug, Clone, Copy)]
pub struct ContextMenu {
    pub target: MenuTarget,
    pub anchor: (u16, u16),
    pub cursor: usize,
}

/// 打开中的浮层：整体矩形（点外部关闭）+ 可选的行列表区
#[derive(Debug, Clone, Copy)]
pub struct OverlayZone {
    pub kind: OverlayKind,
    pub rect: Rect,
    pub rows: Option<RowZone>,
}

/// 鼠标可点区域：渲染层每帧重写，事件层做命中测试。
/// 播放页没有 ▶/⏸ 按钮（那个在列表页底部播放条里），对应字段为 None。
#[derive(Debug, Default, Clone)]
pub struct HitZones {
    /// 进度条：点击/拖拽 seek
    pub progress_bar: Option<Rect>,
    /// 播放页歌名行：悬浮触发跑马灯（仅播放页）
    pub song_name: Option<Rect>,
    /// 「模式」标签：左键循环切换（同 m），右键弹出模式菜单
    pub mode_label: Option<Rect>,
    /// ▶/⏸ 按钮：点击暂停/继续（仅列表页播放条）
    pub pause_button: Option<Rect>,
    /// 音量格：点击调音量
    pub volume_cells: Option<Rect>,
    /// 歌单标签：区域 → 歌单下标（仅列表页、非搜索态）
    pub playlist_tabs: Vec<(Rect, usize)>,
    /// 主列表行区（歌单歌曲 / 搜索结果）：单击选中、双击播放、滚轮
    pub song_rows: Option<RowZone>,
    /// 打开中的浮层，按绘制顺序（后者在上）。命中测试从最顶层往回找
    pub overlays: Vec<OverlayZone>,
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
    /// 当前帧的鼠标可点区域（渲染时每帧重写）
    pub hits: HitZones,
    /// 双击判定：上一次左键按下的位置与时刻
    pub last_click: Option<(u16, u16, Instant)>,
    /// 拖拽 seek：Some = 正按在进度条上拖动（值为上次实际 seek 的时刻，用于节流）
    pub drag_seek: Option<Instant>,
    /// 歌名跑马灯的计时起点：切歌时重置，从头开始停顿再滚动
    pub marquee_epoch: Instant,
    /// 最近一次鼠标位置（Moved/Down 事件更新）；None = 还没动过鼠标
    pub mouse: Option<(u16, u16)>,
    /// 播放页鼠标是否正悬停在歌名上（渲染时每帧根据 hits.song_name 重算）
    pub name_hovered: bool,
    /// 右键菜单：Some = 打开中（持焦点，j/k 选择，Enter 执行，Esc/点外部关闭）
    pub context_menu: Option<ContextMenu>,
    /// D 删歌单的二次确认：第一次按记下 (歌单 id, 时刻)，3 秒内再按才真正删除
    pub confirm_delete_playlist: Option<(String, Instant)>,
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
    // 进 TUI 默认英文输入法（Windows IME 状态是按控制台继承的，与 TUI 无关）；
    // 搜索时用户仍可按 Shift 手动切中文。guard 在 run_tui 返回时 drop 还原。
    let _ime = super::ime::ImeGuard::enter();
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
        hits: HitZones::default(),
        last_click: None,
        drag_seek: None,
        marquee_epoch: Instant::now(),
        mouse: None,
        name_hovered: false,
        context_menu: None,
        confirm_delete_playlist: None,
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

        // 右键菜单打开即持焦点：j/k 选择，Enter 执行，Esc 关闭；鼠标照旧走命中分发。
        if app.context_menu.is_some() {
            let menu_len = menu_actions_len(app);
            match ev {
                AppEvent::Quit => break,
                AppEvent::Escape => app.context_menu = None,
                AppEvent::Up => {
                    if let Some(m) = app.context_menu.as_mut() {
                        m.cursor = m.cursor.saturating_sub(1);
                    }
                }
                AppEvent::Down => {
                    if let Some(m) = app.context_menu.as_mut() {
                        if m.cursor + 1 < menu_len {
                            m.cursor += 1;
                        }
                    }
                }
                AppEvent::Enter => run_menu_action(app, deps).await,
                AppEvent::MouseDown { x, y } => handle_mouse_down(app, deps, x, y).await,
                AppEvent::MouseRightDown { x, y } => handle_right_down(app, x, y),
                AppEvent::MouseWheel { x, y, lines } => handle_wheel(app, x, y, lines),
                _ => {}
            }
            if let Some(err) = app.error.take() {
                app.status_message = err;
            }
            continue;
        }

        // 帮助浮层打开时吞掉导航键，只留关闭与退出。
        if app.show_help {
            match ev {
                AppEvent::Quit => break,
                AppEvent::Escape | AppEvent::ToggleHelp => app.show_help = false,
                AppEvent::MouseDown { x, y } => handle_mouse_down(app, deps, x, y).await,
                AppEvent::MouseRightDown { x, y } => handle_right_down(app, x, y),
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
                AppEvent::MouseDown { x, y } => handle_mouse_down(app, deps, x, y).await,
                AppEvent::MouseRightDown { x, y } => handle_right_down(app, x, y),
                AppEvent::MouseWheel { x, y, lines } => handle_wheel(app, x, y, lines),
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
                AppEvent::MouseDown { x, y } => handle_mouse_down(app, deps, x, y).await,
                AppEvent::MouseRightDown { x, y } => handle_right_down(app, x, y),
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
                    play_selected_part(app, deps).await;
                } else {
                    play_selected(app, deps).await;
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
            AppEvent::MouseMove { x, y } => {
                // 只记位置：悬浮判定在渲染时做（命中区是渲染产物）
                app.mouse = Some((x, y));
            }
            AppEvent::MouseRightDown { x, y } => handle_right_down(app, x, y),
            AppEvent::MouseDown { x, y } => {
                app.mouse = Some((x, y));
                handle_mouse_down(app, deps, x, y).await;
            }
            AppEvent::MouseDrag { x, y } => {
                app.mouse = Some((x, y));
                // 按住进度条拖动：节流 seek（y 可能拖出条所在行，照常跟手）
                if let Some(last) = app.drag_seek {
                    if last.elapsed() >= DRAG_SEEK_INTERVAL {
                        app.drag_seek = Some(Instant::now());
                        drag_seek_to(app, deps, x).await;
                    }
                }
            }
            AppEvent::MouseUp { x, y } => {
                app.mouse = Some((x, y));
                // 松手落锤：补一次精确 seek 并退出拖拽态
                if app.drag_seek.take().is_some() {
                    drag_seek_to(app, deps, x).await;
                }
            }
            AppEvent::MouseWheel { x, y, lines } => handle_wheel(app, x, y, lines),
            AppEvent::CycleMode => {
                app.queue.cycle_mode();
                app.status_message = format!("模式: {}", app.queue.mode.label());
            }
            AppEvent::DeleteSong => delete_selected_song(app, deps),
            AppEvent::DeletePlaylist => delete_current_playlist(app, deps),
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

/// 命中矩形（含多行区域）则返回 true。
fn point_in_rect(r: Rect, x: u16, y: u16) -> bool {
    r.width > 0
        && r.height > 0
        && x >= r.x
        && x < r.x + r.width
        && y >= r.y
        && y < r.y + r.height
}

/// 命中则返回落点比例 [0,1]；条外返回 None。
fn click_seek_ratio(bar: Rect, x: u16, y: u16) -> Option<f64> {
    point_in_rect(bar, x, y).then(|| ((x - bar.x) as f64 / bar.width as f64).clamp(0.0, 1.0))
}

/// 命中音量格则返回目标音量（0-100）：点到第 i 格视为「填满到第 i 格」。
fn click_volume(cells: Rect, x: u16, y: u16) -> Option<f64> {
    if !point_in_rect(cells, x, y) {
        return None;
    }
    let i = (x - cells.x) as f64;
    Some(((i + 1.0) / cells.width as f64 * 100.0).clamp(0.0, 100.0))
}

/// 光标移动 delta 行并夹在 [0, len) 内；len 为 0 时归 0。
fn clamp_move(cur: usize, delta: i32, len: usize) -> usize {
    (cur as i32 + delta).clamp(0, len.saturating_sub(1) as i32) as usize
}

/// 双击判定窗口：同一格 400ms 内第二次按下算双击。
const DOUBLE_CLICK_MS: u128 = 400;
/// 拖拽 seek 的最小间隔，避免刷爆 mpv IPC。
const DRAG_SEEK_INTERVAL: Duration = Duration::from_millis(150);

/// 鼠标左键分发。顺序：浮层（最顶层优先；有浮层但没点中任何一个 = 点外部，
/// 关闭最顶层浮层，点击不穿透）→ ▶/⏸ → 音量格 → 进度条（按下即 seek 并进拖拽态）
/// → 歌单标签 → 主列表（单击选中、双击播放）。
/// d：删除当前歌单里选中的歌。搜索态无效（删搜索结果没有意义）。
/// 光标跟随：删掉最后一行就上移一位；播放队列是独立快照，不受影响。
fn delete_selected_song(app: &mut App, deps: &TuiDeps) {
    if app.focus != FocusPane::Songs {
        app.status_message = "搜索结果不能删除，Esc 返回歌单后再按 d".into();
        return;
    }
    let Some(pl) = app.playlists.get(app.playlist_cursor) else {
        app.status_message = "没有选中的歌单".into();
        return;
    };
    let idx = app.song_cursor;
    let Some(song) = pl.songs.get(idx) else {
        return;
    };
    let name = song.name.clone();
    let pl_id = pl.id.clone();
    match deps.store.remove_at(&pl_id, idx) {
        Ok(_) => {
            app.playlists = deps.store.list().unwrap_or_default();
            let len = app
                .playlists
                .get(app.playlist_cursor)
                .map(|p| p.songs.len())
                .unwrap_or(0);
            if app.song_cursor >= len {
                app.song_cursor = len.saturating_sub(1);
            }
            app.status_message = format!("已删除 {name}");
        }
        Err(e) => app.error = Some(format!("删除失败: {e}")),
    }
}

/// 二次确认的有效窗口：第一次按 D 后 3 秒内再按才生效。
const CONFIRM_DELETE_MS: u128 = 3000;

/// D：删除当前歌单。第一次按只是 arm（状态栏提示），3 秒内再按一次才真正删除。
/// 右键菜单的「删除歌单」也走这里，所以菜单选一次同样只是 arm。
fn delete_current_playlist(app: &mut App, deps: &TuiDeps) {
    let Some(pl) = app.playlists.get(app.playlist_cursor) else {
        app.status_message = "没有选中的歌单".into();
        return;
    };
    let armed = app
        .confirm_delete_playlist
        .as_ref()
        .map(|(id, at)| *id == pl.id && at.elapsed().as_millis() <= CONFIRM_DELETE_MS)
        .unwrap_or(false);
    if !armed {
        app.confirm_delete_playlist = Some((pl.id.clone(), Instant::now()));
        app.status_message =
            format!("再按一次 D 确认删除歌单「{}」（{} 首）", pl.name, pl.songs.len());
        return;
    }
    app.confirm_delete_playlist = None;
    let name = pl.name.clone();
    let id = pl.id.clone();
    match deps.store.delete(&id) {
        Ok(()) => {
            app.playlists = deps.store.list().unwrap_or_default();
            app.playlist_cursor = app
                .playlist_cursor
                .min(app.playlists.len().saturating_sub(1));
            app.song_cursor = 0;
            app.status_message = format!("已删除歌单「{name}」");
        }
        Err(e) => app.error = Some(format!("删除歌单失败: {e}")),
    }
}

/// 鼠标右键：有浮层时当「关闭最顶层浮层」用；否则按落点弹上下文菜单
///（歌单标签 → 删歌单；歌曲行 → 播放/删除/调序，搜索行 → 播放/加入歌单）。
/// 右键落在歌曲行上同时把光标带过去，菜单操作的就是看到的那一行。
fn handle_right_down(app: &mut App, x: u16, y: u16) {
    app.mouse = Some((x, y));
    if let Some(top) = app.hits.overlays.last().copied() {
        close_overlay(app, top.kind);
        return;
    }
    if let Some(r) = app.hits.mode_label {
        if point_in_rect(r, x, y) {
            // 高亮停在当前模式上，打开就能看到所处档位
            let cursor = PlayMode::ALL
                .iter()
                .position(|m| *m == app.queue.mode)
                .unwrap_or(0);
            app.context_menu = Some(ContextMenu {
                target: MenuTarget::PlayMode,
                anchor: (x, y),
                cursor,
            });
            return;
        }
    }
    let tab = app
        .hits
        .playlist_tabs
        .iter()
        .copied()
        .find(|(rect, _)| point_in_rect(*rect, x, y));
    if let Some((_, idx)) = tab {
        select_playlist(app, idx);
        app.context_menu = Some(ContextMenu {
            target: MenuTarget::PlaylistTab(idx),
            anchor: (x, y),
            cursor: 0,
        });
        return;
    }
    if let Some(zone) = app.hits.song_rows {
        if let Some(idx) = zone.index_at(x, y) {
            let searching = app.focus == FocusPane::Search && !app.search_results.is_empty();
            let target = if searching {
                app.search_cursor = idx;
                MenuTarget::SearchSong(idx)
            } else {
                app.song_cursor = idx;
                MenuTarget::PlaylistSong(idx)
            };
            app.context_menu = Some(ContextMenu {
                target,
                anchor: (x, y),
                cursor: 0,
            });
        }
    }
}

/// 当前菜单的项数（菜单关闭时为 0）。
fn menu_actions_len(app: &App) -> usize {
    app.context_menu
        .map(|m| menu_actions(m.target).len())
        .unwrap_or(0)
}

/// 执行右键菜单动作（Enter 与单击菜单项共用）：取走菜单（= 关闭）再分发。
async fn run_menu_action(app: &mut App, deps: &TuiDeps) {
    let Some(menu) = app.context_menu.take() else {
        return;
    };
    let Some(action) = menu_actions(menu.target).get(menu.cursor).copied() else {
        return;
    };
    match (menu.target, action) {
        (MenuTarget::PlaylistSong(i), MenuAction::Play) => {
            app.focus = FocusPane::Songs;
            app.song_cursor = i;
            play_selected(app, deps).await;
        }
        (MenuTarget::SearchSong(i), MenuAction::Play) => {
            app.focus = FocusPane::Search;
            app.search_cursor = i;
            play_selected(app, deps).await;
        }
        (MenuTarget::PlaylistSong(i), MenuAction::RemoveFromPlaylist) => {
            app.focus = FocusPane::Songs;
            app.song_cursor = i;
            delete_selected_song(app, deps);
        }
        (MenuTarget::PlaylistSong(i), MenuAction::MoveUp) => {
            app.focus = FocusPane::Songs;
            app.song_cursor = i;
            if let Err(e) = move_selected_song(app, deps, -1) {
                app.error = Some(e.to_string());
            }
        }
        (MenuTarget::PlaylistSong(i), MenuAction::MoveDown) => {
            app.focus = FocusPane::Songs;
            app.song_cursor = i;
            if let Err(e) = move_selected_song(app, deps, 1) {
                app.error = Some(e.to_string());
            }
        }
        (MenuTarget::SearchSong(i), MenuAction::AddToPlaylist) => {
            if let Some(song) = app.search_results.get(i).cloned() {
                open_add_picker(app, vec![song]);
            }
        }
        (MenuTarget::PlaylistTab(i), MenuAction::DeletePlaylist) => {
            select_playlist(app, i);
            // 和 D 键同一套二次确认：菜单选一次只是 arm，再按 D 确认
            delete_current_playlist(app, deps);
        }
        (MenuTarget::PlayMode, MenuAction::SetMode(m)) => {
            app.queue.set_mode(m);
            app.status_message = format!("模式: {}", m.label());
        }
        // 菜单内容由 menu_actions 按目标生成，正常不会落到这
        _ => {}
    }
}

async fn handle_mouse_down(app: &mut App, deps: &TuiDeps, x: u16, y: u16) {
    let now = Instant::now();
    let double = app
        .last_click
        .map(|(lx, ly, at)| {
            lx == x && ly == y && now.duration_since(at).as_millis() <= DOUBLE_CLICK_MS
        })
        .unwrap_or(false);
    app.last_click = Some((x, y, now));

    if let Some(top) = app.hits.overlays.last().copied() {
        let hit = app
            .hits
            .overlays
            .iter()
            .rev()
            .find(|z| point_in_rect(z.rect, x, y))
            .copied();
        match hit {
            Some(zone) => handle_overlay_click(app, deps, zone, x, y, double).await,
            None => close_overlay(app, top.kind),
        }
        return;
    }

    if let Some(btn) = app.hits.pause_button {
        if point_in_rect(btn, x, y) {
            let player = deps.player.lock().await;
            let _ = player.toggle_pause().await;
            return;
        }
    }
    if let Some(cells) = app.hits.volume_cells {
        if let Some(vol) = click_volume(cells, x, y) {
            set_volume_from_click(app, deps, vol).await;
            return;
        }
    }
    if let Some(r) = app.hits.mode_label {
        if point_in_rect(r, x, y) {
            app.queue.cycle_mode();
            app.status_message = format!("模式: {}", app.queue.mode.label());
            return;
        }
    }
    if seek_from_click(app, deps, x, y).await {
        // 按下落在进度条上：进入拖拽态，后续 Drag/Up 继续 seek
        app.drag_seek = Some(Instant::now());
        return;
    }
    for i in 0..app.hits.playlist_tabs.len() {
        let (rect, idx) = app.hits.playlist_tabs[i];
        if point_in_rect(rect, x, y) {
            select_playlist(app, idx);
            return;
        }
    }
    if let Some(zone) = app.hits.song_rows {
        if let Some(idx) = zone.index_at(x, y) {
            click_song_row(app, deps, idx, double).await;
        }
    }
}

/// 浮层内的点击：行区单击选中，双击确认（分 P = 播放该 P，歌单选择 = 确认加入）。
async fn handle_overlay_click(
    app: &mut App,
    deps: &TuiDeps,
    zone: OverlayZone,
    x: u16,
    y: u16,
    double: bool,
) {
    let Some(rows) = zone.rows else {
        return;
    };
    let Some(idx) = rows.index_at(x, y) else {
        return;
    };
    match zone.kind {
        OverlayKind::Parts => {
            app.parts_cursor = idx;
            app.parts_focused = true;
            if double {
                play_selected_part(app, deps).await;
            }
        }
        OverlayKind::AddPicker => {
            app.add_picker_cursor = idx;
            if double {
                confirm_add_picker(app, deps);
            }
        }
        // 菜单项单击即执行（不像分 P/歌单选择要双击确认）
        OverlayKind::ContextMenu => {
            if let Some(m) = app.context_menu.as_mut() {
                m.cursor = idx;
            }
            run_menu_action(app, deps).await;
        }
        // 队列/帮助/登录浮层没有可点行
        OverlayKind::Queue | OverlayKind::Help | OverlayKind::Login => {}
    }
}

/// 点击落在最顶层浮层之外：关闭它，这次点击不穿透到底层。
fn close_overlay(app: &mut App, kind: OverlayKind) {
    match kind {
        OverlayKind::Queue => app.show_queue = false,
        OverlayKind::Parts => close_parts(app),
        OverlayKind::AddPicker => {
            close_add_picker(app);
            app.status_message = "已取消加入歌单".into();
        }
        OverlayKind::Help => app.show_help = false,
        OverlayKind::Login => app.show_login = false,
        OverlayKind::ContextMenu => app.context_menu = None,
    }
}

/// 滚轮按位置路由：浮层内滚浮层列表，否则滚主列表（跟随当前焦点）。
fn handle_wheel(app: &mut App, x: u16, y: u16, lines: i32) {
    let hit = app
        .hits
        .overlays
        .iter()
        .rev()
        .find(|z| point_in_rect(z.rect, x, y))
        .copied();
    if let Some(zone) = hit {
        match zone.kind {
            OverlayKind::Parts => {
                app.parts_focused = true;
                let len = zone.rows.map(|r| r.len).unwrap_or(0);
                app.parts_cursor = clamp_move(app.parts_cursor, lines, len);
            }
            OverlayKind::AddPicker => {
                app.add_picker_cursor = clamp_move(app.add_picker_cursor, lines, app.playlists.len());
            }
            OverlayKind::ContextMenu => {
                let len = menu_actions_len(app);
                if let Some(m) = app.context_menu.as_mut() {
                    m.cursor = clamp_move(m.cursor, lines, len);
                }
            }
            OverlayKind::Queue | OverlayKind::Help | OverlayKind::Login => {}
        }
        return;
    }
    match app.focus {
        FocusPane::Songs => {
            let len = app
                .playlists
                .get(app.playlist_cursor)
                .map(|p| p.songs.len())
                .unwrap_or(0);
            app.song_cursor = clamp_move(app.song_cursor, lines, len);
        }
        FocusPane::Search => {
            app.search_cursor = clamp_move(app.search_cursor, lines, app.search_results.len());
        }
    }
}

/// 点击歌单标签：等价于 Tab 切到该歌单。
fn select_playlist(app: &mut App, idx: usize) {
    if idx >= app.playlists.len() {
        return;
    }
    app.playlist_cursor = idx;
    app.song_cursor = 0;
    app.search_results.clear();
    app.search_cursor = 0;
    app.focus = FocusPane::Songs;
    app.view = ViewMode::List;
}

/// 单击主列表行：光标就位；双击：播放（等价 Enter）。
async fn click_song_row(app: &mut App, deps: &TuiDeps, idx: usize, double: bool) {
    let searching = app.focus == FocusPane::Search && !app.search_results.is_empty();
    if searching {
        app.search_cursor = idx;
    } else {
        app.song_cursor = idx;
    }
    if double {
        play_selected(app, deps).await;
    }
}

/// 播放分 P 面板中选中的 P 及其后续（Enter 与双击共用）：从该 P 开始顺序连播。
async fn play_selected_part(app: &mut App, deps: &TuiDeps) {
    let Some(v) = app.parts.clone() else {
        return;
    };
    if app.parts_cursor >= v.parts.len() {
        return;
    }
    let songs: Vec<Song> = v.parts[app.parts_cursor..]
        .iter()
        .map(|p| bilibili_part_song(&v, p))
        .collect();
    let from = v.parts[app.parts_cursor].page;
    let remain = songs.len();
    app.queue = PlayQueue::from_songs(songs);
    close_parts(app);
    app.status_message = format!("从 P{from} 开始连播（还剩 {remain} P）");
    if let Err(e) = load_current(app, deps).await {
        app.error = Some(e.to_string());
    }
}

/// 播放主列表当前选中（Enter 与双击共用）：歌单整单排队 / 搜索结果单曲（多 P 展开）。
async fn play_selected(app: &mut App, deps: &TuiDeps) {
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
                        app.status_message = format!("多 P 视频：已展开 {} P 连播", parts.len());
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
            if let Some(song) = app.search_results.get(app.search_cursor).cloned() {
                // B 站多 P 视频：默认按 P 顺序从第一个开始连播
                let songs = expand_bilibili_parts(&deps.api, song.clone())
                    .await
                    .unwrap_or_else(|| vec![song]);
                if songs.len() > 1 {
                    app.status_message = format!("多 P 视频：共 {} P，按顺序连播", songs.len());
                }
                app.queue = PlayQueue::from_songs(songs);
                if let Err(e) = load_current(app, deps).await {
                    app.error = Some(e.to_string());
                }
            }
        }
    }
}

/// 点击音量格：直接设到目标音量。AO 未初始化（未播过歌）时音量未知，不编数。
async fn set_volume_from_click(app: &mut App, deps: &TuiDeps, vol: f64) {
    if app.snap.volume.is_none() {
        app.status_message = "先放一首歌才能调音量".into();
        return;
    }
    let player = deps.player.lock().await;
    match player.set_volume(vol).await {
        Ok(()) => {
            // 立即对齐本地快照，下一帧音量格就亮到位
            app.snap.volume = Some(vol);
            app.status_message = format!("音量 {vol:.0}%");
        }
        Err(e) => app.error = Some(format!("音量设置失败: {e}")),
    }
}

/// 鼠标点击进度条：按落点比例 seek。返回是否真的 seek 了（决定是否进入拖拽态）。
/// 命中区由渲染层每帧记录，点击换算和显示用的是同一个 Rect，落点不会和 ● 把手错位。
async fn seek_from_click(app: &mut App, deps: &TuiDeps, x: u16, y: u16) -> bool {
    let Some(bar) = app.hits.progress_bar else {
        return false;
    };
    let Some(ratio) = click_seek_ratio(bar, x, y) else {
        return false;
    };
    let dur = app.snap.duration;
    if !dur.is_finite() || dur <= 0.0 {
        app.status_message = "时长未知，无法跳转".into();
        return false;
    }
    seek_absolute_to(app, deps, ratio * dur).await;
    true
}

/// 拖拽中的 seek：只看 x（拖出条所在行也算跟手），由调用方按 DRAG_SEEK_INTERVAL 节流。
async fn drag_seek_to(app: &mut App, deps: &TuiDeps, x: u16) {
    let Some(bar) = app.hits.progress_bar else {
        return;
    };
    let dur = app.snap.duration;
    if bar.width == 0 || !dur.is_finite() || dur <= 0.0 {
        return;
    }
    let ratio = ((x.saturating_sub(bar.x)) as f64 / bar.width as f64).clamp(0.0, 1.0);
    seek_absolute_to(app, deps, ratio * dur).await;
}

/// seek 到绝对位置并把快照/歌词/卡顿看门狗立刻对齐到落点，不等下一轮 200ms 轮询。
async fn seek_absolute_to(app: &mut App, deps: &TuiDeps, target: f64) {
    {
        let player = deps.player.lock().await;
        if let Err(e) = player.seek_absolute(target).await {
            app.error = Some(format!("seek 失败: {e}"));
            return;
        }
    }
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
    // 新歌从头开始滚动歌名
    app.marquee_epoch = Instant::now();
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
    fn row_zone_maps_screen_row_to_data_index() {
        // 可视区从数据下标 7 开始：点屏幕第 3 行 = 数据第 10 行
        let zone = RowZone {
            area: Rect::new(0, 4, 100, 10),
            first_row: 7,
            len: 20,
        };
        assert_eq!(zone.index_at(50, 4), Some(7));
        assert_eq!(zone.index_at(50, 7), Some(10));
        // 超出末行（数据只有 20 行）、区域外、零宽都不算命中
        assert_eq!(zone.index_at(50, 4 + 13), None);
        assert_eq!(zone.index_at(50, 3), None);
        assert_eq!(zone.index_at(100, 4), None);
        assert_eq!(
            RowZone {
                area: Rect::new(0, 4, 0, 10),
                first_row: 0,
                len: 5,
            }
            .index_at(0, 4),
            None
        );
    }

    #[test]
    fn clamp_move_stays_in_bounds() {
        assert_eq!(clamp_move(0, -3, 10), 0);
        assert_eq!(clamp_move(5, 3, 10), 8);
        assert_eq!(clamp_move(8, 3, 10), 9);
        assert_eq!(clamp_move(0, 3, 0), 0);
    }

    #[test]
    fn click_volume_maps_cell_to_fill_up_to_target() {
        let cells = Rect::new(20, 5, 10, 1);
        // 点到第 i 格 = 填满到第 i 格：(i+1)/10
        assert_eq!(click_volume(cells, 20, 5), Some(10.0));
        assert_eq!(click_volume(cells, 24, 5), Some(50.0));
        assert_eq!(click_volume(cells, 29, 5), Some(100.0));
        // 格外一律 None：其它行、左、右（含右端点）、零宽
        assert_eq!(click_volume(cells, 20, 4), None);
        assert_eq!(click_volume(cells, 19, 5), None);
        assert_eq!(click_volume(cells, 30, 5), None);
        assert_eq!(click_volume(Rect::new(20, 5, 0, 1), 20, 5), None);
    }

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
