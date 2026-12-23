#[cfg(not(windows))]
use crossterm::event;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEvent {
    Quit,
    /// Esc：先关帮助 / 退出搜索，都没有时才退出程序
    Escape,
    Up,
    Down,
    Enter,
    Space,
    Next,
    Prev,
    Search,
    /// a：弹出歌单选择浮层（对搜索命中 / 分 P 面板选中的那一 P）
    Add,
    /// Ctrl+a：分 P 面板打开时把整个视频的全部 P 弹出歌单选择
    AddAll,
    /// p：B站分 P 面板（显示全部分 P，打开即持焦点，可选 P 播放/入歌单）
    ToggleParts,
    /// 当前歌单内：选中曲上移一位
    MoveSongUp,
    /// 当前歌单内：选中曲下移一位
    MoveSongDown,
    /// d：删除当前歌单里选中的歌（搜索态无效）
    DeleteSong,
    /// x：删除当前歌单（二次确认）
    DeletePlaylist,
    /// c：新建歌单（弹出名称输入框）
    CreatePlaylist,
    /// r：重命名当前歌单（输入框预填当前名称）
    RenamePlaylist,
    VolumeUp,
    VolumeDown,
    SeekForward,
    SeekBack,
    /// 鼠标左键按下（终端单元格坐标，0 起）。点击选中 / 双击播放 / 进度条 seek。
    /// 鼠标移动（无按键）。播放页歌名悬浮跑马灯靠它跟踪位置。
    MouseMove {
        x: u16,
        y: u16,
    },
    MouseDown {
        x: u16,
        y: u16,
    },
    /// 鼠标右键按下：按落点弹出上下文菜单（歌曲行/歌单标签）
    MouseRightDown {
        x: u16,
        y: u16,
    },
    /// 鼠标左键拖拽（按住移动）。用于进度条拖拽 seek。
    MouseDrag {
        x: u16,
        y: u16,
    },
    /// 鼠标左键释放。拖拽 seek 的落锤点。
    MouseUp {
        x: u16,
        y: u16,
    },
    /// 滚轮：lines > 0 向下滚，< 0 向上（一次滚动事件 = 3 行）
    MouseWheel {
        x: u16,
        y: u16,
        lines: i32,
    },
    CycleMode,
    /// Tab：切到下一个歌单（方案 C 里歌单是顶部标签行）
    NextPlaylist,
    /// [（⇧Tab 也保留）：切到上一个歌单
    PrevPlaylist,
    /// v：列表模式 ⇄ 播放页
    ToggleView,
    /// u：播放队列面板
    ToggleQueue,
    /// i：登录状态浮层（检查三平台凭证与有效性）
    ToggleLogin,
    /// ? / F1：快捷键浮层
    ToggleHelp,
    /// o：选中的歌插到当前曲之后
    PlayNext,
    /// e：选中的歌排到队尾
    Enqueue,
    /// t：显示 / 隐藏歌词翻译
    ToggleTranslation,
    /// s：设置浮层（优先平台 / 代理状态）
    ToggleSettings,
    Char(char),
    Backspace,
    /// 终端标记的整段粘贴。原文未清洗，
    /// 由输入框按单行规则处理；普通模式下直接忽略，不当快捷键执行
    Paste(String),
    /// 终端窗口重新获得焦点：恢复动效
    FocusGained,
    /// 终端窗口失去焦点：清悬浮/拖拽态，停动效
    FocusLost,
    /// 终端尺寸变化：下一帧按新尺寸重排（封面图形位置同时失效）
    Resize,
    Tick,
}

/// 一次最多归并的原始事件数：粘贴大段文本时也不会无限占住事件循环。
const MAX_BATCH: usize = 4096;
/// 输入框最多保留的字符数（粘贴整篇文章也只取开头；带一长串参数的分享文案放得下）。
pub const INPUT_MAX_CHARS: usize = 500;

#[derive(Default)]
pub struct InputReader {
    #[cfg(windows)]
    windows: super::win_input::WindowsInput,
}

impl InputReader {
    pub fn poll(&mut self, timeout: Duration) -> std::io::Result<Vec<Input>> {
        #[cfg(windows)]
        let raw = self.windows.read_batch(timeout, MAX_BATCH)?;
        #[cfg(not(windows))]
        let raw = {
            if !event::poll(timeout)? {
                return Ok(Vec::new());
            }
            let mut batch = vec![event::read()?];
            while batch.len() < MAX_BATCH && event::poll(Duration::ZERO)? {
                batch.push(event::read()?);
            }
            batch
        };
        Ok(coalesce(raw))
    }
}

/// 归并后的一项输入。按键保留原始事件、到处理时才映射：同一批里前一个键可能刚把
/// 输入模式切了（比如 `/` 之后紧跟着的字符），映射必须用处理那一刻的模式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Key(KeyEvent),
    Event(AppEvent),
}

impl Input {
    pub fn resolve(self, text_input: bool) -> AppEvent {
        match self {
            Self::Key(key) if text_input => map_key_search(key),
            Self::Key(key) => map_key_normal(key),
            Self::Event(ev) => ev,
        }
    }
}

/// 只合并连续的鼠标移动或窗口缩放。输入框是否激活由事件处理时决定。
fn coalesce(raw: Vec<Event>) -> Vec<Input> {
    let mut out: Vec<Input> = Vec::new();
    for event in raw {
        match &event {
            Event::Key(key) if key.kind == KeyEventKind::Release => {}
            Event::Key(key) => out.push(Input::Key(*key)),
            Event::Paste(text) => out.push(Input::Event(AppEvent::Paste(text.clone()))),
            Event::FocusGained => out.push(Input::Event(AppEvent::FocusGained)),
            Event::FocusLost => out.push(Input::Event(AppEvent::FocusLost)),
            Event::Resize(..) => {
                if out.last() != Some(&Input::Event(AppEvent::Resize)) {
                    out.push(Input::Event(AppEvent::Resize));
                }
            }
            // 纯移动要跟踪（歌名悬浮跑马灯），右键弹菜单；其余鼠标事件直接丢弃
            Event::Mouse(mouse) => {
                let (x, y) = (mouse.column, mouse.row);
                let ev = match mouse.kind {
                    MouseEventKind::Moved => Some(AppEvent::MouseMove { x, y }),
                    MouseEventKind::Down(MouseButton::Left) => Some(AppEvent::MouseDown { x, y }),
                    MouseEventKind::Down(MouseButton::Right) => {
                        Some(AppEvent::MouseRightDown { x, y })
                    }
                    MouseEventKind::Drag(MouseButton::Left) => Some(AppEvent::MouseDrag { x, y }),
                    MouseEventKind::Up(MouseButton::Left) => Some(AppEvent::MouseUp { x, y }),
                    MouseEventKind::ScrollDown => Some(AppEvent::MouseWheel { x, y, lines: 3 }),
                    MouseEventKind::ScrollUp => Some(AppEvent::MouseWheel { x, y, lines: -3 }),
                    _ => None,
                };
                if let Some(ev) = ev {
                    if matches!(ev, AppEvent::MouseMove { .. })
                        && matches!(out.last(), Some(Input::Event(AppEvent::MouseMove { .. })))
                    {
                        out.pop();
                    }
                    out.push(Input::Event(ev));
                }
            }
        }
    }
    out
}

/// 粘贴内容转成单行输入：连续的换行/制表折成一个空格，其余控制字符丢弃，首尾去空白。
pub fn paste_to_single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for c in text.chars() {
        if matches!(c, '\n' | '\r' | '\t') {
            pending_space = true;
        } else if !c.is_control() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// 把文本追加进输入框，总长不超过 [`INPUT_MAX_CHARS`] 个字符。返回是否有内容被截掉。
pub fn push_input(buffer: &mut String, text: &str) -> bool {
    let room = INPUT_MAX_CHARS.saturating_sub(buffer.chars().count());
    buffer.extend(text.chars().take(room));
    text.chars().count() > room
}

fn map_key_search(key: KeyEvent) -> AppEvent {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return AppEvent::Quit;
    }
    // 其余 Ctrl+字母是正常态的组合键（如 Ctrl+a 加整个视频），搜索态不应当字符插入
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return AppEvent::Tick;
    }
    match key.code {
        KeyCode::Esc => AppEvent::Quit,
        KeyCode::Enter => AppEvent::Enter,
        KeyCode::Backspace => AppEvent::Backspace,
        KeyCode::Char(c) => AppEvent::Char(c),
        _ => AppEvent::Tick,
    }
}

fn map_key_normal(key: KeyEvent) -> AppEvent {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return AppEvent::Quit;
    }
    // Ctrl+↑/↓：歌单内调序；Ctrl+a：分 P 面板里把整个视频加入歌单
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Up => return AppEvent::MoveSongUp,
            KeyCode::Down => return AppEvent::MoveSongDown,
            KeyCode::Char('a') => return AppEvent::AddAll,
            _ => {}
        }
    }
    match key.code {
        KeyCode::Char('q') => AppEvent::Quit,
        KeyCode::Esc => AppEvent::Escape,
        KeyCode::Char('j') | KeyCode::Down => AppEvent::Down,
        KeyCode::Char('k') | KeyCode::Up => AppEvent::Up,
        KeyCode::Char('d') => AppEvent::DeleteSong,
        KeyCode::Char('x') => AppEvent::DeletePlaylist,
        KeyCode::Char('c') => AppEvent::CreatePlaylist,
        KeyCode::Char('r') => AppEvent::RenamePlaylist,
        KeyCode::Enter => AppEvent::Enter,
        KeyCode::Char(' ') => AppEvent::Space,
        KeyCode::Char('n') => AppEvent::Next,
        KeyCode::Char('b') => AppEvent::Prev,
        KeyCode::Char('/') => AppEvent::Search,
        KeyCode::Char('a') => AppEvent::Add,
        KeyCode::Char('p') => AppEvent::ToggleParts,
        KeyCode::Char('o') => AppEvent::PlayNext,
        KeyCode::Char('e') => AppEvent::Enqueue,
        KeyCode::Char('t') => AppEvent::ToggleTranslation,
        KeyCode::Char('+') | KeyCode::Char('=') => AppEvent::VolumeUp,
        KeyCode::Char('-') => AppEvent::VolumeDown,
        KeyCode::Right | KeyCode::Char('l') => AppEvent::SeekForward,
        KeyCode::Left | KeyCode::Char('h') => AppEvent::SeekBack,
        KeyCode::Char('m') => AppEvent::CycleMode,
        KeyCode::Char('v') => AppEvent::ToggleView,
        KeyCode::Char('u') => AppEvent::ToggleQueue,
        KeyCode::Char('i') => AppEvent::ToggleLogin,
        KeyCode::Char('?') | KeyCode::F(1) => AppEvent::ToggleHelp,
        KeyCode::Char('s') => AppEvent::ToggleSettings,
        KeyCode::Tab | KeyCode::Char(']') => AppEvent::NextPlaylist,
        KeyCode::BackTab | KeyCode::Char('[') => AppEvent::PrevPlaylist,
        KeyCode::Backspace => AppEvent::Backspace,
        KeyCode::Char(c) => AppEvent::Char(c),
        _ => AppEvent::Tick,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    #[test]
    fn new_keys_are_mapped() {
        assert_eq!(map_key_normal(key('v')), AppEvent::ToggleView);
        assert_eq!(map_key_normal(key('u')), AppEvent::ToggleQueue);
        assert_eq!(map_key_normal(key('i')), AppEvent::ToggleLogin);
        assert_eq!(map_key_normal(key('?')), AppEvent::ToggleHelp);
        let f1 = KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE);
        assert_eq!(map_key_normal(f1), AppEvent::ToggleHelp);
        assert_eq!(map_key_normal(key('q')), AppEvent::Quit);
        assert_eq!(map_key_normal(key('p')), AppEvent::ToggleParts);
        assert_eq!(map_key_normal(key('b')), AppEvent::Prev);
        let ctrl_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(map_key_normal(ctrl_a), AppEvent::AddAll);
        assert_eq!(map_key_normal(key('d')), AppEvent::DeleteSong);
        assert_eq!(map_key_normal(key('x')), AppEvent::DeletePlaylist);
        assert_eq!(map_key_normal(key('c')), AppEvent::CreatePlaylist);
        assert_eq!(map_key_normal(key('r')), AppEvent::RenamePlaylist);
        assert_eq!(map_key_normal(key('s')), AppEvent::ToggleSettings);
        assert_eq!(map_key_normal(key('o')), AppEvent::PlayNext);
        assert_eq!(map_key_normal(key('e')), AppEvent::Enqueue);
    }

    /// 全程不按 Shift：大写键不再绑定任何功能，调序只走 Ctrl+↑/↓。
    #[test]
    fn uppercase_keys_are_unbound() {
        for c in ['J', 'K', 'D', 'N', 'A', 'Q', 'L'] {
            assert_eq!(map_key_normal(key(c)), AppEvent::Char(c));
        }
        let ctrl_up = KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL);
        let ctrl_down = KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL);
        assert_eq!(map_key_normal(ctrl_up), AppEvent::MoveSongUp);
        assert_eq!(map_key_normal(ctrl_down), AppEvent::MoveSongDown);
    }

    /// 搜索态下 Ctrl+字母是组合键不是文本：Ctrl+a 不能往输入框里插 'a'。
    #[test]
    fn search_mode_swallows_ctrl_letters() {
        let ctrl_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(map_key_search(ctrl_a), AppEvent::Tick);
    }

    /// 方案 C：Tab 从「切焦点」改成「切歌单」，[/] 反向/正向，⇧Tab 保留作别名。
    /// 歌单切换不能用 ← / →（那是 seek）也不能用 n（那是下一首）。
    #[test]
    fn tab_switches_playlists_without_stealing_seek_or_next() {
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        let back_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE);
        assert_eq!(map_key_normal(tab), AppEvent::NextPlaylist);
        assert_eq!(map_key_normal(back_tab), AppEvent::PrevPlaylist);
        assert_eq!(map_key_normal(key(']')), AppEvent::NextPlaylist);
        assert_eq!(map_key_normal(key('[')), AppEvent::PrevPlaylist);

        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        let left = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(map_key_normal(right), AppEvent::SeekForward);
        assert_eq!(map_key_normal(left), AppEvent::SeekBack);
        assert_eq!(map_key_normal(key('n')), AppEvent::Next);
    }

    fn press(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// 归并后按给定输入模式映射成应用事件（测试里整批用同一个模式）。
    fn merged(raw: Vec<Event>, text_input: bool) -> Vec<AppEvent> {
        coalesce(raw)
            .into_iter()
            .map(|i| i.resolve(text_input))
            .collect()
    }

    /// 同一批里 `/` 把模式切成搜索后，后面的键要按搜索模式映射（不能提前定死）。
    #[test]
    fn keys_resolve_with_the_mode_at_handling_time() {
        let batch = coalesce(typed("/a"));
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].clone().resolve(false), AppEvent::Search);
        assert_eq!(batch[1].clone().resolve(true), AppEvent::Char('a'));
        assert_eq!(batch[1].clone().resolve(false), AppEvent::Add);
    }

    fn typed(text: &str) -> Vec<Event> {
        text.chars()
            .map(|c| match c {
                '\n' => press(KeyCode::Enter),
                c => press(KeyCode::Char(c)),
            })
            .collect()
    }

    #[test]
    fn simultaneous_keyboard_shortcuts_keep_their_individual_actions() {
        assert_eq!(
            merged(typed("jkjk"), false),
            vec![AppEvent::Down, AppEvent::Up, AppEvent::Down, AppEvent::Up]
        );
        assert_eq!(
            merged(typed("三首歌\n"), true).last(),
            Some(&AppEvent::Enter)
        );
        assert_eq!(
            merged(vec![Event::Paste("qdx".into())], false),
            vec![AppEvent::Paste("qdx".into())]
        );
    }

    #[test]
    fn coalesce_maps_paste_focus_resize_and_collapses_floods() {
        use crossterm::event::MouseEvent;
        let mv = |x| {
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column: x,
                row: 1,
                modifiers: KeyModifiers::NONE,
            })
        };
        let raw = vec![
            Event::Paste("a\nb".into()),
            Event::FocusLost,
            Event::FocusGained,
            Event::Resize(80, 24),
            Event::Resize(81, 24),
            mv(1),
            mv(2),
            mv(3),
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('q'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )),
        ];
        assert_eq!(
            merged(raw, false),
            vec![
                AppEvent::Paste("a\nb".into()),
                AppEvent::FocusLost,
                AppEvent::FocusGained,
                AppEvent::Resize,
                AppEvent::MouseMove { x: 3, y: 1 },
            ]
        );
    }

    #[test]
    fn paste_becomes_single_line() {
        assert_eq!(paste_to_single_line("周杰伦\r\n晴天\n"), "周杰伦 晴天");
        assert_eq!(paste_to_single_line("  a\t\tb\n\n\nc  "), "a b c");
        assert_eq!(paste_to_single_line("a\u{1b}[31mb\u{7}"), "a[31mb");
        assert_eq!(paste_to_single_line("\n\n"), "");
    }

    #[test]
    fn push_input_caps_length() {
        let mut buf = "晴".repeat(INPUT_MAX_CHARS - 2);
        assert!(push_input(&mut buf, "abcd"));
        assert_eq!(buf.chars().count(), INPUT_MAX_CHARS);
        assert!(buf.ends_with("ab"));
        let mut buf = String::new();
        assert!(!push_input(&mut buf, "晴天"));
        assert_eq!(buf, "晴天");
    }

    #[test]
    fn esc_is_escape_not_quit_in_normal_mode() {
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(map_key_normal(esc), AppEvent::Escape);
        assert_eq!(map_key_search(esc), AppEvent::Quit);
    }
}
