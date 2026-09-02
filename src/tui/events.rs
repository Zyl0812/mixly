use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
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
    /// s：设置浮层（优先平台 / 扫码登录 / 代理状态）
    ToggleSettings,
    Char(char),
    Backspace,
    Tick,
}

pub fn poll_event(timeout: Duration, search_mode: bool) -> std::io::Result<Option<AppEvent>> {
    if !event::poll(timeout)? {
        return Ok(None);
    }
    match event::read()? {
        Event::Key(key) => {
            if key.kind == KeyEventKind::Release {
                return Ok(Some(AppEvent::Tick));
            }
            Ok(Some(if search_mode {
                map_key_search(key)
            } else {
                map_key_normal(key)
            }))
        }
        // 纯移动要跟踪（歌名悬浮跑马灯），右键弹菜单；其余鼠标事件直接丢弃
        Event::Mouse(mouse) => {
            let (x, y) = (mouse.column, mouse.row);
            match mouse.kind {
                MouseEventKind::Moved => Ok(Some(AppEvent::MouseMove { x, y })),
                MouseEventKind::Down(MouseButton::Left) => Ok(Some(AppEvent::MouseDown { x, y })),
                MouseEventKind::Down(MouseButton::Right) => {
                    Ok(Some(AppEvent::MouseRightDown { x, y }))
                }
                MouseEventKind::Drag(MouseButton::Left) => Ok(Some(AppEvent::MouseDrag { x, y })),
                MouseEventKind::Up(MouseButton::Left) => Ok(Some(AppEvent::MouseUp { x, y })),
                MouseEventKind::ScrollDown => Ok(Some(AppEvent::MouseWheel { x, y, lines: 3 })),
                MouseEventKind::ScrollUp => Ok(Some(AppEvent::MouseWheel { x, y, lines: -3 })),
                _ => Ok(None),
            }
        }
        _ => Ok(None),
    }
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

    #[test]
    fn esc_is_escape_not_quit_in_normal_mode() {
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(map_key_normal(esc), AppEvent::Escape);
        assert_eq!(map_key_search(esc), AppEvent::Quit);
    }
}
