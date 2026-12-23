use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Position, Rect};
use ratatui::Terminal;
use tokio::sync::{mpsc, Mutex};
use tracing::warn;

use super::cover::{self, CoverMode, CoverReply, CoverState, SixelReply};
use super::events::{
    paste_to_single_line, push_input, AppEvent, Input, InputReader, INPUT_MAX_CHARS,
};
use super::library::{
    apply_import, close_add_picker, confirm_add_picker, create_playlist, delete_current_playlist,
    delete_selected_song, move_selected_song, open_add_picker, reload_playlists,
    rename_current_playlist, start_import, sync_playlists,
};
use super::motion;
use super::playback::{
    apply_load_outcome, apply_pending_meta, load_after_eof, load_current,
    note_progress_and_check_stall, receive_meta, recover_stalled_playback, start_load,
    tick_prefetch, toggle_play, LoadOptions, LoadOutcome, Prefetcher, SongMeta,
};
use super::resume::{self, ResumeSaver};
use super::search::{default_tab, relocate_cursor, SearchReply, SearchSession};
use super::settings::{self, SettingItem};
use super::term::TerminalGuard;
use super::ui;
use crate::api::{
    bilibili_part_song, looks_like_playlist_link, ApiClient, OnlinePlaylist, VideoParts,
};
use crate::config::{AppPaths, ProxyDecision, UiConfig};
use crate::models::{
    LoginState, LyricsState, Platform, PlatformLoginInfo, PlayMode, Playlist, Quality, Song,
};
use crate::player::{MpvPlayer, PlaybackSnapshot};
use crate::playlist::{PlayQueue, PlaylistStore};
use crate::relay::AudioRelay;
use crate::session::{ControlRequest, Session, SessionConfig, SessionSource};

/// 方案 C 里歌单是顶部标签行（Tab / [ ] 切换），不再是一个可聚焦的面板，
/// 所以列表主体只有「当前歌单的歌」和「搜索结果」两种内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    Songs,
    Search,
}

/// 搜索结果分两个源：音乐平台（QQ + 网易云合并）一个标签，B站一个标签。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchTab {
    Music,
    Bilibili,
}

impl SearchTab {
    pub fn toggled(self) -> Self {
        match self {
            Self::Music => Self::Bilibili,
            Self::Bilibili => Self::Music,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Music => "音乐",
            Self::Bilibili => "B站",
        }
    }
}

/// 一次搜索的分源结果：music 按 prefer 顺序拼接 QQ/网易云，bilibili 单独成源。
#[derive(Debug, Default, Clone)]
pub struct SearchResults {
    pub music: Vec<Song>,
    pub bilibili: Vec<Song>,
}

impl SearchResults {
    pub fn clear(&mut self) {
        self.music.clear();
        self.bilibili.clear();
    }

    /// 任一源是否有结果（当前源为空时仍可切换到另一个源）
    pub fn has_any(&self) -> bool {
        !self.music.is_empty() || !self.bilibili.is_empty()
    }

    pub fn total(&self) -> usize {
        self.music.len() + self.bilibili.len()
    }

    pub fn active(&self, tab: SearchTab) -> &[Song] {
        match tab {
            SearchTab::Music => &self.music,
            SearchTab::Bilibili => &self.bilibili,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Search,
    /// 新建歌单：输入名称
    CreatePlaylist,
    /// 重命名当前歌单：输入框预填当前名称
    RenamePlaylist,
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
        if !self.area.contains(Position::new(x, y)) {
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
    /// s：设置浮层（优先平台 / 代理状态）
    Settings,
    /// 右键上下文菜单（歌曲行/歌单标签）
    ContextMenu,
}

/// 右键菜单作用的目标。菜单弹出时光标/歌单就已经选到落点那一行了
/// （菜单存活期间导航键被吞掉，列表不会动），所以这里只需要区分种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuTarget {
    /// 歌单视图里选中的歌
    PlaylistSong,
    /// 搜索结果里选中的歌
    SearchSong,
    /// 当前歌单标签
    PlaylistTab,
    /// 「模式」标签：列出全部播放模式
    PlayMode,
}

/// 右键菜单动作。标签集中在这里，渲染和执行用同一份，不会跑偏。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    Play,
    PlayNext,
    Enqueue,
    RemoveFromPlaylist,
    MoveUp,
    MoveDown,
    AddToPlaylist,
    CreatePlaylist,
    RenamePlaylist,
    DeletePlaylist,
    /// 直接把播放模式设为指定值（右键「模式」菜单）
    SetMode(PlayMode),
}

impl MenuAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Play => "播放",
            Self::PlayNext => "下一首播放",
            Self::Enqueue => "加入队列",
            Self::RemoveFromPlaylist => "从歌单删除",
            Self::MoveUp => "上移一位",
            Self::MoveDown => "下移一位",
            Self::AddToPlaylist => "加入歌单…",
            Self::CreatePlaylist => "新建歌单",
            Self::RenamePlaylist => "重命名歌单",
            Self::DeletePlaylist => "删除歌单",
            Self::SetMode(m) => m.label(),
        }
    }
}

/// 目标决定菜单内容：歌都能播放/排队，歌单里的还能删能调序，搜索结果能入单，标签只管整单，
/// 「模式」标签列出全部播放模式（PlayMode 有运行期值，所以返回 Vec）。
pub fn menu_actions(target: MenuTarget) -> Vec<MenuAction> {
    match target {
        MenuTarget::PlaylistSong => vec![
            MenuAction::Play,
            MenuAction::PlayNext,
            MenuAction::Enqueue,
            MenuAction::RemoveFromPlaylist,
            MenuAction::MoveUp,
            MenuAction::MoveDown,
        ],
        MenuTarget::SearchSong => vec![
            MenuAction::Play,
            MenuAction::PlayNext,
            MenuAction::Enqueue,
            MenuAction::AddToPlaylist,
        ],
        MenuTarget::PlaylistTab => vec![
            MenuAction::CreatePlaylist,
            MenuAction::RenamePlaylist,
            MenuAction::DeletePlaylist,
        ],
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
    /// 搜索源标签（音乐 / B站）：仅搜索态有，点击切源
    pub search_tabs: Vec<(Rect, SearchTab)>,
    /// 主列表行区（歌单歌曲 / 搜索结果）：单击选中、双击播放、滚轮
    pub song_rows: Option<RowZone>,
    /// 底栏右端的「? 帮助」入口：点击打开快捷键浮层（窄窗下也始终保留）
    pub help_hint: Option<Rect>,
    /// 打开中的浮层，按绘制顺序（后者在上）。命中测试从最顶层往回找
    pub overlays: Vec<OverlayZone>,
}

/// 后台任务回传给事件循环的消息。网络请求一律不在输入循环里等：任务完成后经
/// [`App::bg_tx`] 送回，循环每轮开头统一回收，并用各自的代际 / 请求号丢弃过期回复。
pub enum BgMsg {
    /// 某个平台的搜索结果
    Search(SearchReply),
    /// B 站分 P 列表
    Parts {
        request: u64,
        result: Result<VideoParts, String>,
    },
    /// 专辑封面
    Cover(CoverReply),
    /// 当前曲目的歌词与元数据
    Meta(SongMeta),
    /// 从分享链接取回的在线歌单
    Imported(Result<OnlinePlaylist, String>),
    /// 编码好的 sixel 封面
    Sixel(SixelReply),
}

/// 进行中的分 P 列表请求。
pub struct PartsPending {
    pub request: u64,
    /// 发起时选中的那首歌：回复到达时选中项若已不是它，就不再弹面板
    pub key: (Platform, String),
    pub task: Option<tokio::task::JoinHandle<()>>,
}

/// 歌词换行过渡。
#[derive(Debug, Clone, Copy)]
pub struct LyricAnim {
    pub at: Instant,
    /// true = 正常播放推进到下一行（上滑一格 + 变色）；false = 跳转（只变色）
    pub slide: bool,
}

pub struct App {
    pub playlists: Vec<Playlist>,
    /// 上次读取歌单时的磁盘版本，对不上说明别的进程改过
    pub playlists_revision: Option<(std::time::SystemTime, u64)>,
    pub playlist_cursor: usize,
    pub song_cursor: usize,
    pub search_results: SearchResults,
    /// 搜索态下当前查看的源标签（音乐 / B站）
    pub search_tab: SearchTab,
    pub search_cursor: usize,
    /// 本次搜索的分平台进度；`search_results` 由它重建
    pub search: SearchSession,
    /// 本次搜索各平台的后台任务（发起新搜索 / 取消 / 离开搜索视图时 abort）
    pub search_tasks: Vec<tokio::task::JoinHandle<()>>,
    /// 用户是否在本次搜索结果里手动移动过光标（是：后到的结果插进来时光标跟着歌走）
    pub search_cursor_manual: bool,
    /// 用户是否手动切过源标签（是：后到的结果不再自动换标签）
    pub search_tab_manual: bool,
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
    /// x 删歌单的二次确认：第一次按记下 (歌单 id, 时刻)，3 秒内再按才真正删除
    pub confirm_delete_playlist: Option<(String, Instant)>,
    /// u 切换：播放队列浮层（方案 C 把常驻队列列换成了按需浮层）
    pub show_queue: bool,
    /// i 切换：登录状态浮层（打开时后台汇总三平台凭证，不阻塞界面）
    pub show_login: bool,
    /// 最近一次按 i 拉到的登录信息；空表示还没拉到过
    pub login_infos: Vec<PlatformLoginInfo>,
    /// 进行中的登录状态拉取任务（B站实时校验走网络，不能卡在事件循环里）
    pub login_task: Option<tokio::task::JoinHandle<Vec<PlatformLoginInfo>>>,
    /// 后台任务回传通道（搜索 / 分 P / 封面），发送端克隆给各任务
    pub bg_tx: mpsc::UnboundedSender<BgMsg>,
    pub bg_rx: mpsc::UnboundedReceiver<BgMsg>,
    /// 进行中的切歌加载任务（只等播放链接，不阻塞界面）
    pub load_task: Option<tokio::task::JoinHandle<LoadOutcome>>,
    /// 进行中的歌词 / 元数据请求，和取链接互不等待
    pub meta_task: Option<tokio::task::JoinHandle<()>>,
    /// 已到但歌还没放出来的歌词 / 元数据
    pub pending_meta: Option<SongMeta>,
    /// 下一首的预取
    pub prefetch: Prefetcher,
    /// 队列是从上次退出时恢复的、还没加载：记着该从哪一秒接着放
    pub resume_at: Option<f64>,
    /// 恢复出来的那首歌的总时长（上次播放时 mpv 报的）
    pub resume_duration: f64,
    /// 正在加载的歌要从第几秒开始放
    pub load_start: f64,
    /// 队列与进度的落盘节奏
    pub saver: ResumeSaver,
    /// 切歌世代计数：每次发起新加载 +1；任务完成时代号若已过期（用户又切了别的歌）就丢弃结果
    pub load_generation: u64,
    /// s 切换：设置浮层
    pub show_settings: bool,
    /// 设置浮层里选中的项
    pub settings_cursor: usize,
    /// 响度均衡是否开着
    pub normalize: bool,
    /// 是否显示歌词翻译
    pub show_translation: bool,
    /// 进行中的在线歌单导入
    pub import_task: Option<tokio::task::JoinHandle<()>>,
    /// 运行中的搜索优先平台（设置页可改，并写回配置文件）
    pub prefer: Platform,
    /// ? 切换：快捷键浮层
    pub show_help: bool,
    /// 快捷键浮层的滚动行（窄窗单列版内容放不下时可滚；渲染时夹到合法范围）
    pub help_scroll: usize,
    /// p 切换：B站分 P 面板（选中歌曲是 B 站视频时拉取全部分 P）。
    /// `Some` 即面板打开中——面板内容就是开关本身，不再另设 bool
    pub parts: Option<VideoParts>,
    pub parts_cursor: usize,
    /// 分 P 面板是否持有焦点。面板打开时默认持焦点（弹出来就是为了马上操作），
    /// Tab 才切回主列表
    pub parts_focused: bool,
    /// 分 P 请求号：每次发起 / 取消都 +1，回复带的号对不上就丢弃
    pub parts_request: u64,
    /// 进行中的分 P 列表请求（面板还没打开）
    pub parts_pending: Option<PartsPending>,
    /// a 切换：「选择歌单」浮层的光标。搜索命中 / 分 P 面板按 a 时弹出，
    /// 打开即持焦点：j/k 选歌单，Enter 确认，Esc 取消
    pub add_picker_cursor: usize,
    /// 待加入歌单的歌曲（确认前暂存）。非空即浮层打开中
    pub pending_add: Vec<Song>,
    /// 顶栏展示用
    pub quality: Quality,
    pub login_netease: bool,
    pub login_qq: bool,
    pub login_bilibili: bool,
    /// 卡顿看门狗：上次观测到 time_pos 前进时的位置与时刻。
    pub last_progress_pos: f64,
    pub last_progress_at: Instant,
    /// 进入 TUI 的时刻：转圈等循环动效的时间原点
    pub started: Instant,
    /// 本帧的单调时钟读数（每轮循环开头刷新；渲染只读它，测试可以拨表）
    pub now: Instant,
    /// 最近一次收到输入事件的时刻（决定空闲时是否降帧）
    pub last_input: Instant,
    /// 终端窗口是否持有焦点（失焦时不启动动效并降帧）
    pub focused: bool,
    /// 减少动态效果（配置 `ui.reduce_motion`）
    pub reduce_motion: bool,
    /// 进行中的歌词换行过渡
    pub lyric_anim: Option<LyricAnim>,
    /// 上一帧的当前歌词行，用来发现换行
    pub lyric_seen: Option<usize>,
    /// 切曲过渡的起点（曲目信息扫入）
    pub song_anim: Option<Instant>,
    /// 浮层打开过渡：哪个浮层、从何时起
    pub overlay_anim: Option<(OverlayKind, Instant)>,
    /// 专辑封面的下载 / 缓存 / 出图状态
    pub cover: CoverState,
}

impl App {
    /// 初始状态。登录圆点、代理标记、封面模式等运行期信息由调用方随后填入。
    pub fn new(playlists: Vec<Playlist>, prefer: Platform, quality: Quality) -> Self {
        let (bg_tx, bg_rx) = mpsc::unbounded_channel();
        let now = Instant::now();
        Self {
            playlists,
            playlists_revision: None,
            playlist_cursor: 0,
            song_cursor: 0,
            search_results: SearchResults::default(),
            search_tab: SearchTab::Music,
            search_cursor: 0,
            search: SearchSession::default(),
            search_tasks: Vec::new(),
            search_cursor_manual: false,
            search_tab_manual: false,
            focus: FocusPane::Songs,
            input_mode: InputMode::Normal,
            input_buffer: String::new(),
            queue: PlayQueue::default(),
            snap: PlaybackSnapshot::default(),
            lyrics: LyricsState::default(),
            status_message: "就绪".into(),
            proxy_active: false,
            error: None,
            view: ViewMode::List,
            hits: HitZones::default(),
            last_click: None,
            drag_seek: None,
            marquee_epoch: now,
            mouse: None,
            name_hovered: false,
            context_menu: None,
            confirm_delete_playlist: None,
            show_queue: false,
            show_login: false,
            login_infos: Vec::new(),
            login_task: None,
            bg_tx,
            bg_rx,
            load_task: None,
            meta_task: None,
            pending_meta: None,
            prefetch: Prefetcher::default(),
            resume_at: None,
            resume_duration: 0.0,
            load_start: 0.0,
            saver: ResumeSaver::default(),
            load_generation: 0,
            show_settings: false,
            settings_cursor: 0,
            normalize: false,
            show_translation: true,
            import_task: None,
            prefer,
            show_help: false,
            help_scroll: 0,
            parts: None,
            parts_cursor: 0,
            parts_focused: false,
            parts_request: 0,
            parts_pending: None,
            add_picker_cursor: 0,
            pending_add: Vec::new(),
            quality,
            login_netease: false,
            login_qq: false,
            login_bilibili: false,
            last_progress_pos: 0.0,
            last_progress_at: now,
            started: now,
            now,
            last_input: now,
            focused: true,
            reduce_motion: false,
            lyric_anim: None,
            lyric_seen: None,
            song_anim: None,
            overlay_anim: None,
            cover: CoverState::new(CoverMode::Off),
        }
    }

    /// 当前搜索源标签的结果列表（光标 search_cursor 始终作用在这个列表上）
    pub fn search_active(&self) -> &[Song] {
        self.search_results.active(self.search_tab)
    }

    /// 是否处于搜索态。零结果也保留搜索态，确保界面与键盘焦点一致。
    pub fn searching(&self) -> bool {
        self.focus == FocusPane::Search
    }

    /// 有没有后台请求在等（顶栏转圈的依据）。
    pub fn busy(&self) -> bool {
        self.load_task.is_some()
            || self.search.pending() > 0
            || self.parts_pending.is_some()
            || self.login_task.is_some()
            || self.import_task.is_some()
    }

    /// 动效是否可以启动：没开「减少动态效果」且窗口在前台。
    pub fn motion_enabled(&self) -> bool {
        !self.reduce_motion && self.focused
    }

    /// 歌词换行过渡的进度；没有进行中的过渡返回 `None`。
    pub fn lyric_progress(&self) -> Option<(f32, bool)> {
        let anim = self.lyric_anim?;
        motion::progress(Some(anim.at), self.now, motion::LYRIC_ANIM).map(|p| (p, anim.slide))
    }

    /// 切曲过渡的进度。
    pub fn song_progress(&self) -> Option<f32> {
        motion::progress(self.song_anim, self.now, motion::SONG_ANIM)
    }

    /// 浮层打开过渡的进度，以及是哪个浮层。
    pub fn overlay_progress(&self) -> Option<(OverlayKind, f32)> {
        let (kind, at) = self.overlay_anim?;
        motion::progress(Some(at), self.now, motion::OVERLAY_ANIM).map(|p| (kind, p))
    }

    /// 此刻是否有短动效在跑（决定要不要临时提高帧率）。
    pub fn animating(&self) -> bool {
        self.lyric_progress().is_some()
            || self.song_progress().is_some()
            || self.overlay_progress().is_some()
    }

    /// 渲染层画完浮层后调用：和上一帧相比有新打开的浮层，就从最上面那个开始一次过渡。
    pub fn note_overlays(&mut self, drawn: &[OverlayZone]) {
        let opened = drawn
            .iter()
            .rev()
            .map(|z| z.kind)
            .find(|kind| self.hits.overlays.iter().all(|z| z.kind != *kind));
        if let Some(kind) = opened {
            self.overlay_anim = self.motion_enabled().then_some((kind, self.now));
        }
    }

    /// 当前主列表选中的歌（搜索结果或歌单条目）。
    pub fn selected_song(&self) -> Option<&Song> {
        match self.focus {
            FocusPane::Songs => self
                .playlists
                .get(self.playlist_cursor)
                .and_then(|pl| pl.songs.get(self.song_cursor)),
            FocusPane::Search => self.search_active().get(self.search_cursor),
        }
    }
}

/// 快照使用 mpv 常连通道。动画额外绘制的帧复用最近一次快照。
const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(200);

const CREATE_PLAYLIST_HINT: &str = "输入新歌单名称，或粘贴网易云 / QQ 歌单链接直接导入";

/// 每个平台每页取多少条搜索结果
const SEARCH_PAGE_SIZE: u64 = 15;

/// 单个平台搜索的等待上限：超过就标记失败，不让状态栏一直转。
const SEARCH_TIMEOUT: Duration = Duration::from_secs(20);

/// 距上次快照是否已经过了节流间隔（`None` = 从未快照过，立即执行）。
fn should_snapshot(last: Option<Instant>, now: Instant, interval: Duration) -> bool {
    match last {
        None => true,
        Some(t) => now.saturating_duration_since(t) >= interval,
    }
}

/// 这一帧画完后最多等多久再画下一帧（有输入事件会提前醒）。
///
/// 只有那几百毫秒的短动效期间才用高帧率；有请求在转圈时 10 帧；播放中 5 帧（刷新
/// 进度与歌词，和原来一致）；既没在播也没在加载、最近也没人操作时降到 2 帧。
///
/// 窗口失焦时不做任何提帧，但播放中 / 有请求在等仍保持常规间隔：这个循环同时负责
/// 发现一首歌播完并切下一首，放在后台听歌时不能因为降帧让曲间空白变长。
fn frame_interval(app: &App) -> Duration {
    if app.focused {
        if app.animating() {
            return motion::FRAME_ANIM;
        }
        if !app.reduce_motion && app.busy() {
            return motion::FRAME_BUSY;
        }
    }
    let playing = app.queue.current().is_some() && !app.snap.paused;
    let waiting = app.busy() || app.cover.loading();
    let recent_input = app.now.saturating_duration_since(app.last_input) < motion::INPUT_GRACE;
    // 悬停歌名时跑马灯在滚，也要常规帧率
    let marquee = app.name_hovered && !app.reduce_motion;
    let interacting = app.focused && (recent_input || app.drag_seek.is_some() || marquee);
    if playing || waiting || interacting {
        motion::FRAME_NORMAL
    } else {
        motion::FRAME_IDLE
    }
}

/// 发现当前歌词行变了就启动一次换行过渡；过期的过渡顺手清掉。
fn note_lyric_change(app: &mut App) {
    let current = app.lyrics.current_index;
    if current != app.lyric_seen {
        let slide = matches!((app.lyric_seen, current), (Some(a), Some(b)) if b == a + 1);
        app.lyric_anim =
            (app.motion_enabled() && current.is_some()).then_some(LyricAnim { at: app.now, slide });
        app.lyric_seen = current;
    }
    if app.lyric_progress().is_none() {
        app.lyric_anim = None;
    }
    if app.song_progress().is_none() {
        app.song_anim = None;
    }
    if app.overlay_progress().is_none() {
        app.overlay_anim = None;
    }
}

/// 恢复出来的队列还没交给 mpv：快照里没有它，用上次的进度顶上，显示为暂停。
fn show_resume_point(app: &mut App) {
    let (Some(position), Some(song)) = (app.resume_at, app.queue.current()) else {
        return;
    };
    app.snap.time_pos = position;
    app.snap.duration = song
        .duration_ms
        .map_or(app.resume_duration, |ms| ms as f64 / 1000.0);
    app.snap.paused = true;
    app.snap.eof = false;
}

/// 写进断点续播文件的 (进度, 总时长)。`snap` 在切歌途中还是上一首的，放完的歌则该从头开始。
fn position_to_save(app: &App) -> (f64, f64) {
    if app.load_task.is_some() {
        (app.load_start, 0.0)
    } else if app.snap.eof {
        (0.0, app.snap.duration)
    } else {
        (app.snap.time_pos, app.snap.duration)
    }
}

/// 恢复上次退出时的队列，停在原处等用户按空格。
fn restore_queue(app: &mut App, path: &Path) {
    let Some(state) = resume::load(path) else {
        return;
    };
    app.saver = ResumeSaver::restored(state.clone(), app.now);
    app.resume_duration = state.duration_secs;
    let (queue, position) = state.into_queue();
    app.queue = queue;
    app.resume_at = Some(position);
    if let Some(song) = app.queue.current() {
        app.status_message = format!(
            "空格继续播放「{}」（{}）",
            song.name,
            ui::fmt_time(position)
        );
    }
}

pub struct TuiDeps {
    pub api: Arc<ApiClient>,
    pub store: PlaylistStore,
    pub relay: AudioRelay,
    pub player: Arc<Mutex<MpvPlayer>>,
    /// 下载音频用的 HTTP 客户端（预取下一首）
    pub http: reqwest::Client,
    /// 断点续播状态文件
    pub queue_state: PathBuf,
    pub proxy: ProxyDecision,
    /// 双平台搜索时优先的平台
    pub prefer: Platform,
    /// 顶栏展示的音质档位（来自 config）
    pub quality: Quality,
    /// 观感配置：减少动态效果、封面出图方式
    pub ui: UiConfig,
    /// 播放器启动时是否已开响度均衡
    pub normalize: bool,
}

pub async fn run_tui(deps: TuiDeps) -> Result<()> {
    let paths = AppPaths::discover()?;
    let mut session = Session::open(SessionConfig::from_paths(&paths), SessionSource::Tui).await?;
    run_tui_in_session(deps, &mut session).await
}

pub async fn run_tui_in_session(deps: TuiDeps, session: &mut Session) -> Result<()> {
    let mut control = session
        .take_control()
        .context("TUI control receiver unavailable")?;
    // raw 模式 / 备用屏 / 鼠标 / 粘贴 / 焦点上报；guard 保证任何退出路径都还原终端
    let mut guard = TerminalGuard::enter()?;
    // 进 TUI 默认英文输入法（Windows IME 状态是按控制台继承的，与 TUI 无关）；
    // 搜索时用户仍可按 Shift 手动切中文。guard 在 run_tui 返回时 drop 还原。
    let _ime = super::ime::ImeGuard::enter();
    let backend = CrosstermBackend::new(std::io::stdout());
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(Vec::new(), deps.prefer, deps.quality);
    restore_queue(&mut app, &deps.queue_state);
    reload_playlists(&mut app, &deps.store);
    if let Some(err) = app.error.take() {
        app.status_message = err;
    }
    app.proxy_active = deps.proxy.as_url().is_some();
    app.login_netease = deps.api.is_logged_in(Platform::Netease);
    app.login_qq = deps.api.is_logged_in(Platform::Qq);
    app.login_bilibili = deps.api.is_logged_in(Platform::Bilibili);
    app.reduce_motion = deps.ui.reduce_motion;
    app.show_translation = deps.ui.lyric_translation;
    app.normalize = deps.normalize;
    // 要读标准输入等终端应答，必须赶在 run_loop 开始读事件之前
    app.cover = cover::detect(
        &deps.ui.cover,
        |k| std::env::var(k).ok(),
        cover::query_terminal,
    );

    let result = run_loop(&mut terminal, &mut app, &deps, session, &mut control).await;

    let position = position_to_save(&app);
    let (now, state) = (Instant::now(), &deps.queue_state);
    if let Err(e) = app.saver.save(state, &app.queue, position, now) {
        warn!(error = %format!("{e:#}"), "播放队列没有保存");
    }

    // 在途的后台请求不再需要；终端上若放着图形协议的封面也一并撤掉
    abort_search_tasks(&mut app);
    cancel_parts_request(&mut app);
    if let Some(task) = app.import_task.take() {
        task.abort();
    }
    app.cover.cancel_pending();
    let _ = app.cover.clear_graphics(terminal.backend_mut());
    guard.restore()?;
    result
}

/// 事件处理后的去向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Quit,
}

async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    deps: &TuiDeps,
    session: &Session,
    control: &mut tokio::sync::mpsc::Receiver<ControlRequest>,
) -> Result<()> {
    let mut eof_latched = false;
    // 队列游标会在异步加载完成前移动。已交给 mpv 的曲目才用于状态栏。
    let mut playing_song: Option<Song> = None;
    // mpv 快照节流：None = 还没快照过，立即执行一次。
    let mut last_snapshot: Option<Instant> = None;
    let cover_client = cover::build_client(&deps.proxy)
        .inspect_err(|_| warn!("封面代理或 HTTP 客户端配置无效，使用内置封面"))
        .ok();
    let mut input_reader = InputReader::default();
    loop {
        app.now = Instant::now();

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

        // 搜索 / 分 P / 封面的后台回复：到一个收一个，过期的在各自的 apply 里丢弃。
        while let Ok(msg) = app.bg_rx.try_recv() {
            match msg {
                // 要落盘，得拿到歌单存储
                BgMsg::Imported(result) => apply_import(app, &deps.store, result),
                msg => apply_bg(app, msg),
            }
        }

        // 切歌加载在后台跑，拿到播放链接后写回播放状态。
        if let Some(task) = app.load_task.take() {
            if task.is_finished() {
                if let Ok(outcome) = task.await {
                    if outcome.generation == app.load_generation {
                        if let Some(song) = apply_load_outcome(app, deps, outcome).await {
                            playing_song = Some(song);
                            eof_latched = false;
                            last_snapshot = None;
                        }
                    } // 世代已过期（用户又切了别的歌）：丢弃
                }
            } else {
                app.load_task = Some(task);
            }
        }

        // 歌词 / 元数据晚于播放链接到达时，歌已经在响了
        if let Some(song) = apply_pending_meta(app, deps) {
            playing_song = Some(song);
        }

        if let Ok(request) = control.try_recv() {
            let current = playing_song
                .as_ref()
                .filter(|_| app.load_task.is_none() && !app.snap.eof);
            let skip = {
                let player = deps.player.lock().await;
                request.apply(&player, &mut app.queue, current).await
            };
            if skip {
                load_current(app, deps);
            }
            last_snapshot = None;
        }

        // Snapshot under lock, but NEVER call load_current while holding the player mutex
        // (load_current re-locks the same non-reentrant tokio Mutex → deadlock on EOF).
        let mut should_load_next = false;
        let mut stalled = false;
        if should_snapshot(last_snapshot, Instant::now(), SNAPSHOT_INTERVAL) {
            last_snapshot = Some(Instant::now());
            sync_playlists(app, &deps.store);
            let mut player = deps.player.lock().await;
            if let Err(e) = player.ensure_alive().await {
                app.error = Some(format!("mpv: {e}"));
            }
            if let Ok(snap) = player.snapshot().await {
                app.snap = snap;
                show_resume_point(app);
                app.lyrics.update_index(app.snap.time_pos);
                if playing_song.is_some() {
                    tick_prefetch(app, deps).await;
                }
                if app.snap.eof {
                    if !eof_latched {
                        session.clear();
                    }
                } else if let Some(song) = &playing_song {
                    if let Err(e) = session.publish_track(song, &app.snap, &app.lyrics) {
                        warn!(error = %e, "发布 TUI 播放状态失败");
                    }
                }
                let advanced = if app.snap.eof && !eof_latched && app.load_task.is_none() {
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
            load_after_eof(app, deps);
        } else if stalled {
            recover_stalled_playback(app, deps);
        }

        let position = position_to_save(app);
        if let Err(e) =
            app.saver
                .save_if_due(&deps.queue_state, &app.queue, position, Instant::now())
        {
            warn!(error = %format!("{e:#}"), "播放队列没有保存");
        }

        if let Some(client) = &cover_client {
            sync_cover(app, client);
        }
        // 上面几步可能等过网络 / mpv，画之前把时钟对准
        app.now = Instant::now();
        note_lyric_change(app);

        if app.cover.take_full_redraw() {
            // 不用 Terminal::clear：它会先向终端查询光标位置，和输入循环抢标准输入
            let size = terminal.size()?;
            terminal.resize(size.into())?;
        }
        terminal.draw(|f| ui::draw(f, app))?;
        app.cover.flush_graphics(terminal.backend_mut())?;
        encode_cover(app);

        let inputs = input_reader.poll(frame_interval(app))?;
        if !inputs.is_empty() {
            app.last_input = Instant::now();
        }
        for input in inputs {
            if handle_event(app, deps, input).await == Flow::Quit {
                return Ok(());
            }
        }
    }
}

/// 往输入框里放一段粘贴内容：多行并成一行，超长截断。
fn paste_into_input(app: &mut App, text: &str) {
    let line = paste_to_single_line(text);
    if line.is_empty() {
        return;
    }
    if push_input(&mut app.input_buffer, &line) {
        app.status_message = format!("粘贴内容过长，只保留前 {INPUT_MAX_CHARS} 个字符");
    }
}

/// 处理一项输入。按键在这里才按「此刻」的输入模式映射成事件。
async fn handle_event(app: &mut App, deps: &TuiDeps, input: Input) -> Flow {
    let ev = input.resolve(app.input_mode != InputMode::Normal);

    // 与输入模式 / 浮层无关的终端级事件
    match ev {
        AppEvent::FocusGained => {
            app.focused = true;
            return Flow::Continue;
        }
        AppEvent::FocusLost => {
            app.focused = false;
            // 悬浮与拖拽态都依赖持续的鼠标事件，失焦后收不到，直接清掉
            app.mouse = None;
            app.drag_seek = None;
            // 过渡做到一半失焦：直接到位，不在后台接着放
            app.song_anim = None;
            app.overlay_anim = None;
            return Flow::Continue;
        }
        AppEvent::Resize => {
            // 布局下一帧自动按新尺寸重排；命中区是旧尺寸的，拖拽先停
            app.drag_seek = None;
            app.cover.invalidate_graphics();
            return Flow::Continue;
        }
        AppEvent::Tick => return Flow::Continue,
        // 能收到按键 / 鼠标就说明窗口在前台：个别终端不上报「重获焦点」，靠这里兜底
        _ => app.focused = true,
    }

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
                    start_search(app, deps, &kw);
                }
            }
            AppEvent::Backspace => {
                app.input_buffer.pop();
            }
            AppEvent::Char(c) => {
                push_input(&mut app.input_buffer, c.encode_utf8(&mut [0; 4]));
            }
            AppEvent::Paste(text) => paste_into_input(app, &text),
            // While searching, j/k etc. become literal chars if Char; map_key sends dedicated events.
            // Treat unhandled navigation as ignore.
            _ => {}
        }
        return Flow::Continue;
    }

    // 歌单名称输入模式（c 新建 / r 重命名）：与搜索共用字符输入键位，Esc 取消。
    if matches!(
        app.input_mode,
        InputMode::CreatePlaylist | InputMode::RenamePlaylist
    ) {
        match ev {
            AppEvent::Quit => {
                app.input_mode = InputMode::Normal;
                app.input_buffer.clear();
                app.status_message = "已取消".into();
            }
            AppEvent::Enter => {
                let name = app.input_buffer.trim().to_string();
                let mode = app.input_mode;
                if name.is_empty() {
                    app.input_mode = InputMode::Normal;
                    app.input_buffer.clear();
                    app.status_message = "歌单名称不能为空".into();
                } else {
                    app.input_mode = InputMode::Normal;
                    app.input_buffer.clear();
                    match mode {
                        InputMode::CreatePlaylist if looks_like_playlist_link(&name) => {
                            start_import(app, deps, name);
                        }
                        InputMode::CreatePlaylist => create_playlist(app, deps, &name),
                        InputMode::RenamePlaylist => rename_current_playlist(app, deps, &name),
                        _ => unreachable!(),
                    }
                }
            }
            AppEvent::Backspace => {
                app.input_buffer.pop();
            }
            AppEvent::Char(c) => {
                push_input(&mut app.input_buffer, c.encode_utf8(&mut [0; 4]));
            }
            AppEvent::Paste(text) => paste_into_input(app, &text),
            _ => {}
        }
        if let Some(err) = app.error.take() {
            app.status_message = err;
        }
        return Flow::Continue;
    }

    // 普通模式下的粘贴：整段忽略。逐字符当快捷键执行的话，一段文字里的 q / d / x
    // 就是「退出 / 删歌 / 删歌单」。
    if let AppEvent::Paste(text) = &ev {
        if !text.trim().is_empty() {
            app.status_message = "已忽略粘贴内容：先按 / 进入搜索再粘贴".into();
        }
        return Flow::Continue;
    }

    // 鼠标事件跟浮层开关无关，统一在这里按命中区分发；下面的浮层守卫只管键盘。
    if handle_mouse(app, deps, &ev).await {
        if let Some(err) = app.error.take() {
            app.status_message = err;
        }
        return Flow::Continue;
    }

    // 右键菜单打开即持焦点：j/k 选择，Enter 执行，Esc 关闭。
    if app.context_menu.is_some() {
        let menu_len = menu_actions_len(app);
        match ev {
            AppEvent::Quit => return Flow::Quit,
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
            _ => {}
        }
        if let Some(err) = app.error.take() {
            app.status_message = err;
        }
        return Flow::Continue;
    }

    // 帮助浮层打开时只留滚动、关闭与退出（窄窗单列版内容放不下，j/k 滚动）。
    if app.show_help {
        match ev {
            AppEvent::Quit => return Flow::Quit,
            AppEvent::Escape | AppEvent::ToggleHelp => close_help(app),
            AppEvent::Up => app.help_scroll = app.help_scroll.saturating_sub(1),
            // 上限在渲染时按实际可视高度夹住
            AppEvent::Down => app.help_scroll = app.help_scroll.saturating_add(1),
            _ => {}
        }
        return Flow::Continue;
    }

    // 「选择歌单」浮层打开即持焦点：j/k 选歌单，Enter 确认，Esc/a 取消。
    if !app.pending_add.is_empty() {
        match ev {
            AppEvent::Quit => return Flow::Quit,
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
        return Flow::Continue;
    }

    // 设置浮层打开即持焦点：j/k 选择，Enter 切换，Esc / s 关闭。
    if app.show_settings {
        match ev {
            AppEvent::Quit => return Flow::Quit,
            AppEvent::Escape => app.show_settings = false,
            AppEvent::ToggleSettings => app.show_settings = false,
            AppEvent::Up => app.settings_cursor = app.settings_cursor.saturating_sub(1),
            AppEvent::Down => {
                app.settings_cursor = (app.settings_cursor + 1).min(SettingItem::ALL.len() - 1);
            }
            AppEvent::Enter => settings::change_selected(app, deps).await,
            _ => {}
        }
        if let Some(err) = app.error.take() {
            app.status_message = err;
        }
        return Flow::Continue;
    }

    // 登录浮层打开时吞掉导航键，只留关闭与退出。
    if app.show_login {
        match ev {
            AppEvent::Quit => return Flow::Quit,
            AppEvent::Escape | AppEvent::ToggleLogin => app.show_login = false,
            _ => {}
        }
        return Flow::Continue;
    }

    match ev {
        AppEvent::Quit => return Flow::Quit,
        // Esc 先关分 P 面板（或取消还在拉的分 P 请求），再退出搜索结果视图，最后才退出程序
        AppEvent::Escape => {
            if app.parts.is_some() {
                close_parts(app);
                app.status_message = "已关闭分 P 面板".into();
            } else if app.parts_pending.is_some() {
                cancel_parts_request(app);
                app.status_message = "已取消拉取分 P 列表".into();
            } else if app.focus != FocusPane::Search {
                return Flow::Quit;
            } else {
                leave_search(app);
                app.status_message = "已返回歌单".into();
            }
        }
        AppEvent::ToggleHelp => {
            app.show_help = true;
            app.help_scroll = 0;
        }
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
        AppEvent::ToggleSettings => {
            app.show_settings = true;
        }
        AppEvent::ToggleView => {
            app.view = app.view.toggled();
        }
        AppEvent::NextPlaylist => {
            if app.parts.is_some() {
                app.parts_focused = !app.parts_focused;
                app.status_message = if app.parts_focused {
                    "焦点：分 P 面板（j/k 选 P，Enter 播放，a 加此 P，Ctrl+a 加全部）".into()
                } else {
                    "焦点：主列表".into()
                };
            } else if app.searching() {
                // 搜索态：Tab 在两个结果源（音乐 / B站）之间切换
                switch_search_tab(app, app.search_tab.toggled());
            } else {
                shift_playlist(app, 1);
            }
        }
        AppEvent::PrevPlaylist => {
            if app.parts.is_some() {
                app.parts_focused = !app.parts_focused;
            } else if app.searching() {
                switch_search_tab(app, app.search_tab.toggled());
            } else {
                shift_playlist(app, -1);
            }
        }
        AppEvent::Up => {
            if app.parts_focused {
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
                        app.search_cursor_manual = true;
                        if app.search_cursor > 0 {
                            app.search_cursor -= 1;
                        }
                    }
                }
            }
        }
        AppEvent::Down => {
            if app.parts_focused {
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
                        app.search_cursor_manual = true;
                        if app.search_cursor + 1 < app.search_active().len() {
                            app.search_cursor += 1;
                        } else {
                            load_more_results(app, deps);
                        }
                    }
                }
            }
        }
        AppEvent::Enter => {
            if app.parts_focused {
                play_selected_part(app, deps).await;
            } else {
                play_selected(app, deps);
            }
        }
        AppEvent::Space => {
            toggle_play(app, deps).await;
        }
        AppEvent::Next => {
            if app.queue.next_manual() {
                load_current(app, deps);
            }
        }
        AppEvent::Prev => {
            if app.queue.prev_manual() {
                load_current(app, deps);
            }
        }
        AppEvent::Search => {
            // 重新输入关键词：还没回来的平台不等了，已经到的结果先留在屏幕上
            if cancel_search(app) {
                refresh_search_results(app);
            }
            app.input_mode = InputMode::Search;
            app.input_buffer.clear();
            app.status_message = "输入关键词后按 Enter 搜索，Esc 取消".into();
        }
        AppEvent::Add => {
            if app.parts_focused {
                // 分 P 面板：单 P 弹出歌单选择
                if let Some(v) = app.parts.clone() {
                    if let Some(part) = v.parts.get(app.parts_cursor) {
                        open_add_picker(app, vec![bilibili_part_song(&v, part)]);
                    }
                }
            } else if app.focus == FocusPane::Search {
                if let Some(song) = app.search_active().get(app.search_cursor).cloned() {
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
            if let Some(v) = app.parts.clone() {
                let songs: Vec<Song> = v.parts.iter().map(|p| bilibili_part_song(&v, p)).collect();
                open_add_picker(app, songs);
            } else {
                app.status_message = "先按 p 打开 B 站视频的分 P 面板".into();
            }
        }
        AppEvent::ToggleParts => toggle_parts(app, deps),
        AppEvent::PlayNext => queue_selected(app, deps, true),
        AppEvent::Enqueue => queue_selected(app, deps, false),
        AppEvent::ToggleTranslation => settings::toggle_translation(app),
        AppEvent::VolumeUp => nudge_volume(app, deps, 5.0).await,
        AppEvent::VolumeDown => nudge_volume(app, deps, -5.0).await,
        AppEvent::SeekForward => nudge_seek(app, deps, 5.0).await,
        AppEvent::SeekBack => nudge_seek(app, deps, -5.0).await,
        AppEvent::CycleMode => {
            app.queue.cycle_mode();
            app.status_message = format!("模式: {}", app.queue.mode.label());
        }
        AppEvent::DeleteSong => delete_selected_song(app, deps),
        AppEvent::DeletePlaylist => delete_current_playlist(app, deps),
        AppEvent::CreatePlaylist => {
            app.input_mode = InputMode::CreatePlaylist;
            app.input_buffer.clear();
            app.status_message = CREATE_PLAYLIST_HINT.into();
        }
        AppEvent::RenamePlaylist => {
            if let Some(pl) = app.playlists.get(app.playlist_cursor) {
                app.input_mode = InputMode::RenamePlaylist;
                app.input_buffer = pl.name.clone();
                app.status_message = "重命名歌单，Enter 确认，Esc 取消".into();
            } else {
                app.status_message = "没有可重命名的歌单".into();
            }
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
        // 鼠标事件在上面的 handle_mouse 里已经消化掉了
        AppEvent::MouseMove { .. }
        | AppEvent::MouseDown { .. }
        | AppEvent::MouseRightDown { .. }
        | AppEvent::MouseDrag { .. }
        | AppEvent::MouseUp { .. }
        | AppEvent::MouseWheel { .. } => {}
        // 终端级事件与粘贴在函数开头已经处理
        AppEvent::Char(_)
        | AppEvent::Backspace
        | AppEvent::Tick
        | AppEvent::Paste(_)
        | AppEvent::FocusGained
        | AppEvent::FocusLost
        | AppEvent::Resize => {}
    }

    if let Some(err) = app.error.take() {
        app.status_message = err;
    }
    Flow::Continue
}

// ── 后台回复 ────────────────────────────────────────────────────────────

/// 回收一条后台消息。过期的回复（旧搜索 / 已取消的分 P / 上一首的封面）在各自分支里丢弃。
fn apply_bg(app: &mut App, msg: BgMsg) {
    match msg {
        BgMsg::Search(reply) => apply_search_reply(app, reply),
        BgMsg::Parts { request, result } => apply_parts_reply(app, request, result),
        BgMsg::Cover(reply) => {
            app.cover.accept(reply);
        }
        BgMsg::Meta(meta) => receive_meta(app, meta),
        BgMsg::Imported(_) => unreachable!("事件循环里已处理"),
        BgMsg::Sixel(reply) => app.cover.accept_sixel(reply),
    }
}

// ── 搜索 ────────────────────────────────────────────────────────────────

fn abort_search_tasks(app: &mut App) {
    for task in app.search_tasks.drain(..) {
        task.abort();
    }
}

/// 取消在途的搜索请求（已到的结果保留）。返回是否真的取消了什么。
fn cancel_search(app: &mut App) -> bool {
    abort_search_tasks(app);
    app.search.cancel()
}

/// 离开搜索视图：作废在途请求、清空结果、焦点回到歌单。
fn leave_search(app: &mut App) {
    abort_search_tasks(app);
    app.search.reset();
    app.search_results.clear();
    app.search_cursor = 0;
    app.search_cursor_manual = false;
    app.search_tab = SearchTab::Music;
    app.search_tab_manual = false;
    app.focus = FocusPane::Songs;
}

/// 手动切换搜索源标签（Tab / 点击标签）。
fn switch_search_tab(app: &mut App, tab: SearchTab) {
    app.search_tab_manual = true;
    if app.search_tab != tab {
        app.search_tab = tab;
        app.search_cursor = 0;
        app.search_cursor_manual = false;
    }
}

/// 发起搜索：立刻进入搜索视图，三个平台各起一个后台请求，谁先回来谁先上屏。
fn start_search(app: &mut App, deps: &TuiDeps, keyword: &str) {
    abort_search_tasks(app);
    let (generation, launch) = app.search.begin(
        keyword,
        app.prefer,
        deps.api.is_logged_in(Platform::Bilibili),
    );
    app.search_results.clear();
    app.search_cursor = 0;
    app.search_cursor_manual = false;
    app.search_tab = SearchTab::Music;
    app.search_tab_manual = false;
    app.focus = FocusPane::Search;
    app.view = ViewMode::List;
    app.status_message = format!("搜索「{keyword}」中…");
    let first_page = launch.into_iter().map(|platform| (platform, 1)).collect();
    spawn_searches(app, deps, generation, first_page);
}

/// 光标已经在搜索结果末尾还往下走：取下一页接在后面。
fn load_more_results(app: &mut App, deps: &TuiDeps) {
    if app.search.keyword.is_empty() || app.search_active().is_empty() {
        return;
    }
    let (generation, launch) = app.search.begin_more(app.search_tab);
    if launch.is_empty() {
        if !app.search.tab_pending(app.search_tab) {
            app.status_message = "没有更多结果了".into();
        }
        return;
    }
    app.status_message = format!("正在加载「{}」的更多结果…", app.search.keyword);
    spawn_searches(app, deps, generation, launch);
}

/// 每个平台各起一个后台请求，结果经 `bg_tx` 送回。
fn spawn_searches(app: &mut App, deps: &TuiDeps, generation: u64, requests: Vec<(Platform, u64)>) {
    for (platform, page) in requests {
        let api = Arc::clone(&deps.api);
        let tx = app.bg_tx.clone();
        let kw = app.search.keyword.clone();
        app.search_tasks.push(tokio::spawn(async move {
            let request = api.search_page(platform, &kw, SEARCH_PAGE_SIZE, page);
            let result = match tokio::time::timeout(SEARCH_TIMEOUT, request).await {
                Ok(Ok(songs)) => Ok(songs),
                Ok(Err(e)) => {
                    warn!(%platform, error = %e, "search platform failed");
                    Err(e.to_string())
                }
                Err(_) => {
                    warn!(%platform, "search platform timed out");
                    Err("超时".to_string())
                }
            };
            let _ = tx.send(BgMsg::Search(SearchReply {
                generation,
                platform,
                result,
            }));
        }));
    }
}

/// 按会话状态重建两个标签页的列表，并把标签与光标安置好：
/// 用户没碰过就跟随默认规则（音乐优先、首行），碰过就原地不动、光标跟着歌走。
fn refresh_search_results(app: &mut App) {
    let new = app.search.results();
    if !app.search_tab_manual && !app.search_cursor_manual {
        app.search_tab = default_tab(&new);
    }
    app.search_cursor = relocate_cursor(
        app.search_results.active(app.search_tab),
        app.search_cursor,
        new.active(app.search_tab),
        app.search_cursor_manual,
    );
    app.search_results = new;
}

/// 一个平台的搜索结果到了。旧搜索的迟到回复、被取消的请求在 `accept` 处被拒收。
fn apply_search_reply(app: &mut App, reply: SearchReply) {
    if !app.search.accept(reply) {
        return;
    }
    refresh_search_results(app);
    let total = app.search_results.total();
    let (done, asked) = app.search.progress();
    app.status_message = if done < asked {
        format!(
            "搜索「{}」中… 已返回 {done}/{asked} 个平台，{total} 首",
            app.search.keyword
        )
    } else {
        app.search_tasks.clear();
        let mut msg = format!(
            "找到 {total} 首（音乐 {} · B站 {}）",
            app.search_results.music.len(),
            app.search_results.bilibili.len()
        );
        let failed: Vec<&str> = app
            .search
            .failed()
            .into_iter()
            .map(Platform::label_zh)
            .collect();
        if !failed.is_empty() {
            msg.push_str(&format!(" · {} 失败", failed.join("/")));
        }
        msg
    };
}

// ── 专辑封面 ────────────────────────────────────────────────────────────

/// 让封面状态跟上当前曲目。只在播放页才下载（列表页不显示封面，不浪费流量）；
/// 下载跑在后台任务里，换歌会作废上一张，回复按代际 + 地址核对后才入缓存。
fn sync_cover(app: &mut App, client: &reqwest::Client) {
    if app.view != ViewMode::Play {
        return;
    }
    let url = app.queue.current().and_then(|s| s.cover_url.clone());
    if let Some((generation, url)) = app.cover.want(url.as_deref()) {
        let tx = app.bg_tx.clone();
        let client = client.clone();
        let task = tokio::spawn(async move {
            let image = cover::fetch(&client, &url).await;
            let _ = tx.send(BgMsg::Cover(CoverReply {
                generation,
                url,
                image,
            }));
        });
        app.cover.set_pending_task(task);
    }
}

/// 刚画的这一帧缺编码好的 sixel 就在后台编一张，编好之前画面上是字符格。
fn encode_cover(app: &mut App) {
    if let Some(job) = app.cover.next_sixel_job() {
        let tx = app.bg_tx.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send(BgMsg::Sixel(job.run()));
        });
    }
}

fn close_help(app: &mut App) {
    app.show_help = false;
    app.help_scroll = 0;
}

/// Tab / [ ] 切歌单。切走时丢掉搜索结果，回到该歌单的歌曲列表。
fn shift_playlist(app: &mut App, delta: i32) {
    let n = app.playlists.len();
    if n == 0 {
        app.status_message = "还没有歌单".into();
        return;
    }
    let cur = app.playlist_cursor as i32;
    app.playlist_cursor = (cur + delta).rem_euclid(n as i32) as usize;
    app.song_cursor = 0;
    leave_search(app);
    app.view = ViewMode::List;
}

fn close_parts(app: &mut App) {
    app.parts = None;
    app.parts_cursor = 0;
    app.parts_focused = false;
}

/// 作废进行中的分 P 请求（关闭、换歌、重新发起时）。请求号前进后，
/// 它的回复即使已经在通道里也会被 [`apply_parts_reply`] 丢弃。
pub(super) fn cancel_parts_request(app: &mut App) {
    app.parts_request += 1;
    if let Some(pending) = app.parts_pending.take() {
        if let Some(task) = pending.task {
            task.abort();
        }
    }
}

/// p：开/关 B站分 P 面板。打开时按选中歌曲（搜索结果或歌单条目）在后台拉取全部分 P，
/// 不占输入循环——拉取期间照常能移动、播放、取消（再按 p 或 Esc）。
fn toggle_parts(app: &mut App, deps: &TuiDeps) {
    if app.parts.is_some() {
        close_parts(app);
        return;
    }
    if app.parts_pending.is_some() {
        cancel_parts_request(app);
        app.status_message = "已取消拉取分 P 列表".into();
        return;
    }
    let Some(song) = app.selected_song().cloned() else {
        app.status_message = "没有选中的歌曲".into();
        return;
    };
    if song.platform != Platform::Bilibili {
        app.status_message = "仅 B 站视频支持分 P".into();
        return;
    }
    app.status_message = "拉取分 P 列表…（再按 p 取消）".into();
    app.parts_request += 1;
    let request = app.parts_request;
    let api = Arc::clone(&deps.api);
    let tx = app.bg_tx.clone();
    let id = song.id.clone();
    let task = tokio::spawn(async move {
        let result = api.bilibili_parts(&id).await.map_err(|e| e.to_string());
        let _ = tx.send(BgMsg::Parts { request, result });
    });
    app.parts_pending = Some(PartsPending {
        request,
        key: (song.platform, song.id),
        task: Some(task),
    });
}

/// 分 P 列表回来了。只有「请求号对得上」且「选中的还是发起时那首歌」才弹面板：
/// 关闭 / 取消 / 换歌 / 重新打开之后到达的旧回复一律不回填。
fn apply_parts_reply(app: &mut App, request: u64, result: Result<VideoParts, String>) {
    if app.parts_pending.as_ref().map(|p| p.request) != Some(request) {
        return;
    }
    let Some(pending) = app.parts_pending.take() else {
        return;
    };
    let selected = app.selected_song().map(|s| (s.platform, s.id.clone()));
    if selected.as_ref() != Some(&pending.key) {
        app.status_message = "选中项已变化，分 P 列表未打开".into();
        return;
    }
    match result {
        Ok(v) if v.parts.len() > 1 => {
            let n = v.parts.len();
            app.parts = Some(v);
            app.parts_cursor = 0;
            // 面板打开即持焦点：弹出来就是为了马上选 P，不该再按一次 Tab
            app.parts_focused = true;
            app.status_message = format!("共 {n} P，j/k 选择，Enter 播放，Tab 返回主列表");
        }
        Ok(_) => app.status_message = "该视频只有一个分 P".into(),
        Err(e) => app.status_message = format!("分 P 拉取失败: {e}"),
    }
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

/// 落点在进度条上的横向比例 [0,1]。只看 x —— 拖拽时 y 可能已经离开条所在行。
fn seek_ratio(bar: Rect, x: u16) -> f64 {
    if bar.width == 0 {
        return 0.0;
    }
    (x.saturating_sub(bar.x) as f64 / bar.width as f64).clamp(0.0, 1.0)
}

/// 命中则返回落点比例 [0,1]；条外返回 None。
fn click_seek_ratio(bar: Rect, x: u16, y: u16) -> Option<f64> {
    bar.contains(Position::new(x, y))
        .then(|| seek_ratio(bar, x))
}

/// 命中音量格则返回目标音量（0-100）：点到第 i 格视为「填满到第 i 格」。
fn click_volume(cells: Rect, x: u16, y: u16) -> Option<f64> {
    if !cells.contains(Position::new(x, y)) {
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
/// 鼠标事件统一分发（浮层信息已经在命中区里，跟浮层开关状态无关）。
/// 返回 true 表示这是个鼠标事件、已经处理完，调用方直接进入下一轮。
async fn handle_mouse(app: &mut App, deps: &TuiDeps, ev: &AppEvent) -> bool {
    let (x, y) = match *ev {
        AppEvent::MouseMove { x, y }
        | AppEvent::MouseDown { x, y }
        | AppEvent::MouseRightDown { x, y }
        | AppEvent::MouseDrag { x, y }
        | AppEvent::MouseUp { x, y }
        | AppEvent::MouseWheel { x, y, .. } => (x, y),
        _ => return false,
    };
    app.mouse = Some((x, y));
    match *ev {
        // 只记位置：悬浮判定在渲染时做（命中区是渲染产物）
        AppEvent::MouseMove { .. } => {}
        AppEvent::MouseDown { .. } => handle_mouse_down(app, deps, x, y).await,
        AppEvent::MouseRightDown { .. } => handle_right_down(app, x, y),
        AppEvent::MouseWheel { lines, .. } => {
            let before = app.search_cursor;
            let over_list = !app
                .hits
                .overlays
                .iter()
                .any(|z| z.rect.contains(Position::new(x, y)));
            handle_wheel(app, x, y, lines);
            // 已经在最后一条还往下滚：取下一页
            if lines > 0 && over_list && app.searching() && app.search_cursor == before {
                load_more_results(app, deps);
            }
        }
        // 按住进度条拖动：节流 seek（y 可能拖出条所在行，照常跟手）
        AppEvent::MouseDrag { .. } => {
            if let Some(last) = app.drag_seek {
                if last.elapsed() >= DRAG_SEEK_INTERVAL {
                    app.drag_seek = Some(Instant::now());
                    drag_seek_to(app, deps, x).await;
                }
            }
        }
        // 松手落锤：补一次精确 seek 并退出拖拽态
        AppEvent::MouseUp { .. } => {
            let dragging = app.drag_seek.take().is_some();
            if dragging {
                drag_seek_to(app, deps, x).await;
            }
        }
        _ => {}
    }
    true
}

/// 鼠标右键：有浮层时当「关闭最顶层浮层」用；否则按落点弹上下文菜单
///（歌单标签 → 删歌单；歌曲行 → 播放/删除/调序，搜索行 → 播放/加入歌单）。
/// 右键落在歌曲行上同时把光标带过去，菜单操作的就是看到的那一行。
fn handle_right_down(app: &mut App, x: u16, y: u16) {
    if let Some(top) = app.hits.overlays.last().copied() {
        close_overlay(app, top.kind);
        return;
    }
    if let Some(r) = app.hits.mode_label {
        if r.contains(Position::new(x, y)) {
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
        .find(|(rect, _)| rect.contains(Position::new(x, y)));
    if let Some((_, idx)) = tab {
        select_playlist(app, idx);
        app.context_menu = Some(ContextMenu {
            target: MenuTarget::PlaylistTab,
            anchor: (x, y),
            cursor: 0,
        });
        return;
    }
    if let Some(zone) = app.hits.song_rows {
        if let Some(idx) = zone.index_at(x, y) {
            let searching = app.searching();
            let target = if searching {
                app.search_cursor = idx;
                app.search_cursor_manual = true;
                MenuTarget::SearchSong
            } else {
                // 搜索无结果时列表显示的仍是歌单，焦点也一并归位，菜单动作才落在同一行
                app.focus = FocusPane::Songs;
                app.song_cursor = idx;
                MenuTarget::PlaylistSong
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
    // 目标行/歌单在菜单弹出时就已经选中了，这里只管动作。
    match action {
        MenuAction::Play => play_selected(app, deps),
        MenuAction::PlayNext => queue_selected(app, deps, true),
        MenuAction::Enqueue => queue_selected(app, deps, false),
        MenuAction::RemoveFromPlaylist => delete_selected_song(app, deps),
        MenuAction::MoveUp | MenuAction::MoveDown => {
            let delta = if action == MenuAction::MoveUp { -1 } else { 1 };
            if let Err(e) = move_selected_song(app, deps, delta) {
                app.error = Some(e.to_string());
            }
        }
        MenuAction::AddToPlaylist => {
            if let Some(song) = app.search_active().get(app.search_cursor).cloned() {
                open_add_picker(app, vec![song]);
            }
        }
        MenuAction::CreatePlaylist => {
            app.input_mode = InputMode::CreatePlaylist;
            app.input_buffer.clear();
            app.status_message = CREATE_PLAYLIST_HINT.into();
        }
        MenuAction::RenamePlaylist => {
            if let Some(pl) = app.playlists.get(app.playlist_cursor) {
                app.input_mode = InputMode::RenamePlaylist;
                app.input_buffer = pl.name.clone();
                app.status_message = "重命名歌单，Enter 确认，Esc 取消".into();
            } else {
                app.status_message = "没有可重命名的歌单".into();
            }
        }
        // 和 x 键同一套二次确认：菜单选一次只是 arm，再按 x 确认
        MenuAction::DeletePlaylist => delete_current_playlist(app, deps),
        MenuAction::SetMode(m) => {
            app.queue.set_mode(m);
            app.status_message = format!("模式: {}", m.label());
        }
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
            .find(|z| z.rect.contains(Position::new(x, y)))
            .copied();
        match hit {
            Some(zone) => handle_overlay_click(app, deps, zone, x, y, double).await,
            None => close_overlay(app, top.kind),
        }
        return;
    }

    if let Some(btn) = app.hits.pause_button {
        if btn.contains(Position::new(x, y)) {
            toggle_play(app, deps).await;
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
        if r.contains(Position::new(x, y)) {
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
    let tab = app
        .hits
        .playlist_tabs
        .iter()
        .copied()
        .find(|(rect, _)| rect.contains(Position::new(x, y)));
    if let Some((_, idx)) = tab {
        select_playlist(app, idx);
        return;
    }
    // 搜索态的源标签（音乐 / B站）：点击切源，等价于 Tab
    let search_tab = app
        .hits
        .search_tabs
        .iter()
        .copied()
        .find(|(rect, _)| rect.contains(Position::new(x, y)));
    if let Some((_, tab)) = search_tab {
        switch_search_tab(app, tab);
        return;
    }
    // 底栏的「? 帮助」入口：窄窗里别的提示都挤掉了，它还在，点一下等价于按 ?
    if let Some(r) = app.hits.help_hint {
        if r.contains(Position::new(x, y)) {
            app.show_help = true;
            app.help_scroll = 0;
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
        // 队列/帮助/登录/设置浮层没有可点行
        OverlayKind::Queue | OverlayKind::Help | OverlayKind::Login | OverlayKind::Settings => {}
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
        OverlayKind::Help => close_help(app),
        OverlayKind::Login => app.show_login = false,
        OverlayKind::Settings => app.show_settings = false,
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
        .find(|z| z.rect.contains(Position::new(x, y)))
        .copied();
    if let Some(zone) = hit {
        match zone.kind {
            OverlayKind::Parts => {
                app.parts_focused = true;
                let len = zone.rows.map(|r| r.len).unwrap_or(0);
                app.parts_cursor = clamp_move(app.parts_cursor, lines, len);
            }
            OverlayKind::AddPicker => {
                app.add_picker_cursor =
                    clamp_move(app.add_picker_cursor, lines, app.playlists.len());
            }
            OverlayKind::ContextMenu => {
                let len = menu_actions_len(app);
                if let Some(m) = app.context_menu.as_mut() {
                    m.cursor = clamp_move(m.cursor, lines, len);
                }
            }
            // 上限在渲染时按实际可视高度夹住
            OverlayKind::Help => {
                app.help_scroll = (app.help_scroll as i32 + lines).max(0) as usize;
            }
            OverlayKind::Queue | OverlayKind::Login | OverlayKind::Settings => {}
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
            app.search_cursor_manual = true;
            app.search_cursor = clamp_move(app.search_cursor, lines, app.search_active().len());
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
    leave_search(app);
    app.view = ViewMode::List;
}

/// 单击主列表行：光标就位；双击：播放（等价 Enter）。
async fn click_song_row(app: &mut App, deps: &TuiDeps, idx: usize, double: bool) {
    let searching = app.searching();
    if searching {
        app.search_cursor = idx;
        app.search_cursor_manual = true;
    } else {
        app.song_cursor = idx;
    }
    if double {
        play_selected(app, deps);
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
    load_current(app, deps);
}

/// 播放主列表当前选中（Enter 与双击共用）：歌单整单排队 / 搜索结果单曲（多 P 展开）。
///
/// 歌单里播放是「从这首开始放整张歌单」；搜索结果只是临时想听一首，插进现有队列、
/// 放完接着放原来的，不把队列冲掉。
fn play_selected(app: &mut App, deps: &TuiDeps) {
    match app.focus {
        FocusPane::Songs => {
            let Some(playlist) = app.playlists.get(app.playlist_cursor) else {
                return;
            };
            if app.song_cursor >= playlist.songs.len() {
                return;
            }
            // 模式是播放器的状态，不随队列内容重置
            let mode = app.queue.mode;
            app.queue = PlayQueue::from_songs(playlist.songs.clone());
            app.queue.jump(app.song_cursor);
            app.queue.set_mode(mode);
        }
        FocusPane::Search => {
            let Some(song) = app.search_active().get(app.search_cursor) else {
                return;
            };
            let song = song.clone();
            play_within_queue(&mut app.queue, song);
        }
    }
    cancel_parts_request(app);
    start_load(app, deps, LoadOptions::picked());
}

/// 把这首歌放进队列并切过去；正好就是当前曲时不重复插入（等于从头再放）。
fn play_within_queue(queue: &mut PlayQueue, song: Song) {
    let current = queue
        .current()
        .is_some_and(|s| s.platform == song.platform && s.id == song.id);
    if current {
        return;
    }
    let was_empty = queue.is_empty();
    queue.insert_next(vec![song]);
    if !was_empty {
        queue.jump(queue.index + 1);
    }
}

/// o / e：选中的歌（或分 P 面板里选中的 P）插到当前曲之后 / 排到队尾。
/// 队列本来是空的就直接开始放。
fn queue_selected(app: &mut App, deps: &TuiDeps, next: bool) {
    let song = if app.parts_focused {
        app.parts.as_ref().and_then(|v| {
            v.parts
                .get(app.parts_cursor)
                .map(|p| bilibili_part_song(v, p))
        })
    } else {
        app.selected_song().cloned()
    };
    let Some(song) = song else {
        app.status_message = "没有选中的歌".into();
        return;
    };
    let name = song.name.clone();
    let was_empty = app.queue.is_empty();
    if next {
        app.queue.insert_next(vec![song]);
    } else {
        app.queue.push(vec![song]);
    }
    if was_empty {
        start_load(app, deps, LoadOptions::picked());
        return;
    }
    app.status_message = if next {
        format!("下一首播放「{name}」")
    } else {
        format!("「{name}」已加入队列（共 {} 首）", app.queue.len())
    };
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
    seek_absolute_to(app, deps, seek_ratio(bar, x) * dur).await;
}

/// h / l：前后跳几秒。
async fn nudge_seek(app: &mut App, deps: &TuiDeps, delta: f64) {
    if let Some(position) = app.resume_at {
        let end = app.snap.duration.max(position);
        seek_absolute_to(app, deps, (position + delta).clamp(0.0, end)).await;
        return;
    }
    let player = deps.player.lock().await;
    let _ = player.seek_relative(delta).await;
}

/// seek 到绝对位置并把快照/歌词/卡顿看门狗立刻对齐到落点，不等下一轮 200ms 轮询。
async fn seek_absolute_to(app: &mut App, deps: &TuiDeps, target: f64) {
    if app.resume_at.is_some() {
        // 还没加载：只挪起播位置
        app.resume_at = Some(target);
        show_resume_point(app);
        app.status_message = format!("空格从 {} 开始播放", ui::fmt_time(target));
        return;
    }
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
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_snapshot_throttles_by_interval() {
        let interval = Duration::from_millis(200);
        let t0 = Instant::now();
        // 从未快照过：立即执行
        assert!(should_snapshot(None, t0, interval));
        // 间隔内：跳过
        assert!(!should_snapshot(
            Some(t0),
            t0 + Duration::from_millis(100),
            interval
        ));
        // 恰好/超过间隔：再次执行
        assert!(should_snapshot(
            Some(t0),
            t0 + Duration::from_millis(200),
            interval
        ));
        assert!(should_snapshot(
            Some(t0),
            t0 + Duration::from_millis(500),
            interval
        ));
    }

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

    fn song_of(platform: Platform, id: &str) -> Song {
        Song {
            platform,
            id: id.into(),
            name: id.into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            cover_url: None,
        }
    }

    fn bare_app() -> App {
        App::new(Vec::new(), Platform::Qq, Quality::Exhigh)
    }

    fn search_reply(generation: u64, platform: Platform, ids: &[&str]) -> SearchReply {
        SearchReply {
            generation,
            platform,
            result: Ok(ids.iter().map(|id| song_of(platform, id)).collect()),
        }
    }

    /// 快源先到即可选可播；用户手动选中后，更优先的平台后到并插在前面，
    /// 光标跟着那首歌走（platform + id），标签页也不被后到的结果拉走。
    #[test]
    fn search_replies_stream_in_and_keep_manual_selection() {
        let mut app = bare_app();
        let (generation, _) = app.search.begin("晴天", Platform::Qq, true);
        app.focus = FocusPane::Search;

        apply_search_reply(
            &mut app,
            search_reply(generation, Platform::Netease, &["n1", "n2"]),
        );
        assert_eq!(app.search_active().len(), 2, "快源的结果立即可用");
        assert_eq!(app.search_cursor, 0);
        assert!(app.status_message.contains("1/3"), "{}", app.status_message);
        assert!(app.busy(), "还有平台没回来");

        // 用户手动选中 n2
        app.search_cursor = 1;
        app.search_cursor_manual = true;

        apply_search_reply(
            &mut app,
            search_reply(generation, Platform::Qq, &["q1", "q2", "q3"]),
        );
        let ids: Vec<&str> = app.search_active().iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["q1", "q2", "q3", "n1", "n2"], "优先平台仍排在前");
        assert_eq!(app.search_cursor, 4);
        assert_eq!(app.search_active()[app.search_cursor].id, "n2");

        apply_search_reply(
            &mut app,
            search_reply(generation, Platform::Bilibili, &["BV1"]),
        );
        assert_eq!(app.search_tab, SearchTab::Music);
        assert_eq!(app.search_active()[app.search_cursor].id, "n2");
        assert_eq!(app.status_message, "找到 6 首（音乐 5 · B站 1）");
        assert!(!app.busy());
    }

    /// 用户没碰过时沿用原来的落点规则：音乐优先、首行；只有 B 站有结果才落 B 站。
    #[test]
    fn untouched_search_follows_default_tab_and_top_row() {
        let mut app = bare_app();
        let (generation, _) = app.search.begin("晴天", Platform::Qq, true);
        app.focus = FocusPane::Search;

        apply_search_reply(
            &mut app,
            search_reply(generation, Platform::Bilibili, &["BV1", "BV2"]),
        );
        assert_eq!(app.search_tab, SearchTab::Bilibili, "只有 B 站有结果");
        apply_search_reply(
            &mut app,
            search_reply(generation, Platform::Netease, &["n1"]),
        );
        assert_eq!(app.search_tab, SearchTab::Music, "音乐一到就回到音乐标签");
        assert_eq!(app.search_cursor, 0);

        // 手动切到 B 站后，再到的音乐结果不能把标签拉回去
        switch_search_tab(&mut app, SearchTab::Bilibili);
        apply_search_reply(&mut app, search_reply(generation, Platform::Qq, &["q1"]));
        assert_eq!(app.search_tab, SearchTab::Bilibili);
        assert_eq!(app.search_results.music.len(), 2);
    }

    /// 迟到 / 取消 / 换搜索 / 离开搜索视图：旧回复都不能出现在列表里。
    #[test]
    fn stale_search_replies_do_not_leak() {
        let mut app = bare_app();
        let (first, _) = app.search.begin("晴天", Platform::Qq, true);
        app.focus = FocusPane::Search;

        // 换搜索
        let (second, _) = app.search.begin("夜曲", Platform::Qq, true);
        apply_search_reply(&mut app, search_reply(first, Platform::Qq, &["旧"]));
        assert!(app.search_results.music.is_empty());

        // 取消（按 / 重新输入）：已到的留着，没到的不再收
        apply_search_reply(&mut app, search_reply(second, Platform::Qq, &["q1"]));
        assert!(cancel_search(&mut app));
        apply_search_reply(&mut app, search_reply(second, Platform::Netease, &["迟到"]));
        let ids: Vec<&str> = app
            .search_results
            .music
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(ids, ["q1"]);
        assert!(!app.busy());

        // 离开搜索视图（Esc / 切歌单）：清空，回复照样拒收
        leave_search(&mut app);
        assert_eq!(app.focus, FocusPane::Songs);
        apply_search_reply(&mut app, search_reply(second, Platform::Bilibili, &["BV1"]));
        assert!(!app.search_results.has_any());
    }

    fn video_parts(n: u32) -> VideoParts {
        VideoParts {
            bvid: "BV1xx411c7mD".into(),
            title: "示例合集".into(),
            author: "UP".into(),
            tname: None,
            pic: None,
            parts: (1..=n)
                .map(|i| crate::api::VideoPart {
                    page: i,
                    cid: i as u64,
                    part: format!("第 {i} 讲"),
                    duration_ms: None,
                })
                .collect(),
        }
    }

    /// 模拟「按了 p、请求已发出」：返回请求号。
    fn begin_parts(app: &mut App) -> u64 {
        let song = app.selected_song().cloned().expect("要有选中项");
        app.parts_request += 1;
        app.parts_pending = Some(PartsPending {
            request: app.parts_request,
            key: (song.platform, song.id),
            task: None,
        });
        app.parts_request
    }

    /// 分 P 请求在后台跑；关闭、换歌、重新打开之后，旧回复不能把面板回填出来。
    #[test]
    fn stale_parts_reply_is_not_backfilled() {
        let mut app = bare_app();
        app.focus = FocusPane::Search;
        app.search_tab = SearchTab::Bilibili;
        app.search_results.bilibili = vec![
            song_of(Platform::Bilibili, "BV1"),
            song_of(Platform::Bilibili, "BV2"),
        ];

        // 关闭 / 取消（再按 p 或 Esc）后回复才到
        let first = begin_parts(&mut app);
        cancel_parts_request(&mut app);
        apply_parts_reply(&mut app, first, Ok(video_parts(3)));
        assert!(app.parts.is_none(), "取消后的回复不回填");
        assert!(!app.busy());

        // 重新打开：旧请求的回复不能冒充新请求
        let second = begin_parts(&mut app);
        assert_ne!(first, second);
        apply_parts_reply(&mut app, first, Ok(video_parts(3)));
        assert!(app.parts.is_none());
        assert!(app.parts_pending.is_some(), "新请求仍在等待");

        // 换歌（选中项变了）：回复到达也不弹面板
        app.search_cursor = 1;
        apply_parts_reply(&mut app, second, Ok(video_parts(3)));
        assert!(app.parts.is_none());
        assert!(app.parts_pending.is_none());

        // 正常路径：请求号对、选中项没变 → 打开并持焦点
        let third = begin_parts(&mut app);
        apply_parts_reply(&mut app, third, Ok(video_parts(3)));
        assert_eq!(app.parts.as_ref().map(|v| v.parts.len()), Some(3));
        assert!(app.parts_focused);

        // 单 P 视频：不开面板，只提示
        close_parts(&mut app);
        let fourth = begin_parts(&mut app);
        apply_parts_reply(&mut app, fourth, Ok(video_parts(1)));
        assert!(app.parts.is_none());
        assert_eq!(app.status_message, "该视频只有一个分 P");
    }

    fn with_lyrics(app: &mut App, current: usize) {
        app.lyrics = LyricsState {
            lines: (0..6).map(|i| (i as f64, format!("第{i}行"))).collect(),
            current_index: Some(current),
            ..Default::default()
        };
    }

    /// 高帧率只出现在几百毫秒的短动效期间；空闲时降到最低。
    #[test]
    fn frame_rate_is_high_only_during_short_animations() {
        let mut app = bare_app();
        // 刚有过输入：常规帧率，操作反馈不拖沓
        assert_eq!(frame_interval(&app), motion::FRAME_NORMAL);
        // 没在播、没在加载、也没人操作：空闲
        app.now = app.started + Duration::from_secs(5);
        assert_eq!(frame_interval(&app), motion::FRAME_IDLE);

        // 播放中：常规帧率（刷新进度/歌词）；暂停后回到空闲
        app.queue = PlayQueue::from_songs(vec![song_of(Platform::Qq, "a")]);
        app.snap.paused = false;
        assert_eq!(frame_interval(&app), motion::FRAME_NORMAL);
        app.snap.paused = true;
        assert_eq!(frame_interval(&app), motion::FRAME_IDLE);

        // 歌词换行：过渡期间高帧率，时长一过立刻降回
        with_lyrics(&mut app, 2);
        note_lyric_change(&mut app);
        assert!(app.lyric_anim.is_some());
        assert_eq!(frame_interval(&app), motion::FRAME_ANIM);
        app.now += motion::LYRIC_ANIM;
        note_lyric_change(&mut app);
        assert!(app.lyric_anim.is_none(), "过渡结束即清除");
        assert_eq!(frame_interval(&app), motion::FRAME_IDLE);

        // 正常推进到下一行才带上滑；跳转只变色
        app.lyrics.current_index = Some(3);
        note_lyric_change(&mut app);
        assert!(app.lyric_anim.is_some_and(|a| a.slide));
        app.lyrics.current_index = Some(0);
        note_lyric_change(&mut app);
        assert!(app.lyric_anim.is_some_and(|a| !a.slide));
        app.now += motion::LYRIC_ANIM;
        note_lyric_change(&mut app);

        // 有请求在等：转圈用的中等帧率
        app.search.begin("x", Platform::Qq, true);
        assert_eq!(frame_interval(&app), motion::FRAME_BUSY);

        // 失焦：不再为转圈提帧，但请求在等 / 播放中仍按常规间隔轮询（切歌不能变慢）
        app.focused = false;
        assert_eq!(frame_interval(&app), motion::FRAME_NORMAL);
        app.search.reset();
        assert_eq!(frame_interval(&app), motion::FRAME_IDLE);
        app.snap.paused = false;
        assert_eq!(frame_interval(&app), motion::FRAME_NORMAL);
        // 失焦期间换行不启动过渡
        app.lyrics.current_index = Some(1);
        note_lyric_change(&mut app);
        assert!(app.lyric_anim.is_none());
    }

    /// 浮层打开：只在新出现的那一刻启动一次，期间高帧率，结束立刻回落；关闭不启动。
    #[test]
    fn overlay_transition_runs_once_and_frame_rate_falls_back() {
        let zone = |kind| OverlayZone {
            kind,
            rect: Rect::new(2, 2, 20, 6),
            rows: None,
        };
        let mut app = bare_app();
        app.now = app.started + Duration::from_secs(5);
        assert_eq!(frame_interval(&app), motion::FRAME_IDLE);

        let help = vec![zone(OverlayKind::Help)];
        app.note_overlays(&help);
        app.hits.overlays = help.clone();
        assert_eq!(app.overlay_progress(), Some((OverlayKind::Help, 0.0)));
        assert_eq!(frame_interval(&app), motion::FRAME_ANIM);

        // 一直开着不会重放
        app.now += motion::OVERLAY_ANIM;
        app.note_overlays(&help);
        note_lyric_change(&mut app);
        assert!(app.overlay_anim.is_none(), "过渡结束即清除");
        assert_eq!(frame_interval(&app), motion::FRAME_IDLE);

        // 上面再叠一个：只有新的那个做过渡；随后关掉它不触发
        let both = vec![zone(OverlayKind::Help), zone(OverlayKind::ContextMenu)];
        app.note_overlays(&both);
        app.hits.overlays = both;
        assert_eq!(
            app.overlay_anim.map(|a| a.0),
            Some(OverlayKind::ContextMenu)
        );
        app.overlay_anim = None;
        app.note_overlays(&help);
        app.hits.overlays = help;
        assert!(app.overlay_anim.is_none());

        // 减少动态效果 / 失焦：不启动
        for (reduce, focused) in [(true, true), (false, false)] {
            app.reduce_motion = reduce;
            app.focused = focused;
            app.note_overlays(&[zone(OverlayKind::Settings)]);
            assert!(app.overlay_anim.is_none());
            assert_eq!(frame_interval(&app), motion::FRAME_IDLE);
        }
    }

    /// 减少动态效果：不启动任何过渡，也不为转圈提帧。
    #[test]
    fn reduce_motion_never_starts_animations() {
        let mut app = bare_app();
        app.reduce_motion = true;
        app.now = app.started + Duration::from_secs(5);
        app.queue = PlayQueue::from_songs(vec![song_of(Platform::Qq, "a")]);
        app.snap.paused = false;

        with_lyrics(&mut app, 2);
        note_lyric_change(&mut app);
        app.lyrics.current_index = Some(3);
        note_lyric_change(&mut app);
        assert!(app.lyric_anim.is_none());
        assert_eq!(app.lyric_seen, Some(3), "仍然跟踪当前行");
        assert!(!app.motion_enabled());
        assert!(!app.animating());
        assert_eq!(frame_interval(&app), motion::FRAME_NORMAL);

        app.search.begin("x", Platform::Qq, true);
        assert_eq!(
            frame_interval(&app),
            motion::FRAME_NORMAL,
            "转圈是静态符号，不需要提帧"
        );
    }

    /// 断点续播：恢复后是暂停在原处的样子，不算在播放（不提帧、不判卡顿）。
    #[test]
    fn restored_queue_shows_as_paused_at_the_saved_position() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.json");
        let mut app = bare_app();
        restore_queue(&mut app, &path);
        assert!(app.queue.is_empty() && app.resume_at.is_none());

        let mut song = song_of(Platform::Qq, "a");
        song.duration_ms = None;
        let queue = PlayQueue::from_songs(vec![song]);
        ResumeSaver::default()
            .save(&path, &queue, (83.0, 200.0), app.now)
            .unwrap();
        restore_queue(&mut app, &path);
        assert!(app.status_message.contains("空格继续播放"));
        app.snap = PlaybackSnapshot::default();
        show_resume_point(&mut app);
        assert_eq!((app.snap.time_pos, app.snap.duration), (83.0, 200.0));
        assert!(app.snap.paused);
        app.now += Duration::from_secs(5);
        assert_eq!(frame_interval(&app), motion::FRAME_IDLE);
        assert!(!note_progress_and_check_stall(&mut app));
        assert_eq!(position_to_save(&app), (83.0, 200.0));
        // 放完的歌下次从头开始
        app.snap.eof = true;
        assert_eq!(position_to_save(&app).0, 0.0);
    }

    /// 输入框粘贴：多行并成一行，长度封顶。
    #[test]
    fn paste_into_input_is_single_line_and_bounded() {
        let mut app = bare_app();
        app.input_mode = InputMode::Search;
        paste_into_input(&mut app, "周杰伦\r\n晴天\n");
        assert_eq!(app.input_buffer, "周杰伦 晴天");
        paste_into_input(&mut app, "\n\n");
        assert_eq!(app.input_buffer, "周杰伦 晴天", "纯空白粘贴不改输入");

        app.input_buffer.clear();
        paste_into_input(&mut app, &"长".repeat(INPUT_MAX_CHARS + 50));
        assert_eq!(app.input_buffer.chars().count(), INPUT_MAX_CHARS);
        assert!(app.status_message.contains("过长"));
    }

    #[test]
    fn playing_a_search_hit_keeps_the_existing_queue() {
        let mut q = PlayQueue::default();
        play_within_queue(&mut q, song_of(Platform::Qq, "x"));
        assert_eq!((q.len(), q.index), (1, 0));

        let mut q = PlayQueue::from_songs(["a", "b"].map(|i| song_of(Platform::Qq, i)).to_vec());
        play_within_queue(&mut q, song_of(Platform::Netease, "x"));
        assert_eq!(q.current().unwrap().id, "x");
        assert!(q.advance(), "放完接着放原来的队列");
        assert_eq!(q.current().unwrap().id, "b");
        // 再点一次正在放的歌：从头放，不重复插入
        play_within_queue(&mut q, song_of(Platform::Qq, "b"));
        assert_eq!((q.len(), q.index), (3, 2));
    }

    #[test]
    fn view_mode_toggles() {
        assert_eq!(ViewMode::List.toggled(), ViewMode::Play);
        assert_eq!(ViewMode::Play.toggled(), ViewMode::List);
    }
}
