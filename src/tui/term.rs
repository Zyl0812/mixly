//! 终端状态的进入与恢复：raw 模式、备用屏、鼠标捕获、括号粘贴、焦点上报。
//!
//! 恢复有三条路，保证怎么退出终端都能用：正常返回时显式 [`TerminalGuard::restore`]
//! （能把错误报出来）、提前 `?` 返回时靠 `Drop`、panic 时靠 panic hook
//! （release 配置是 `panic = "abort"`，不会展开栈，Drop 不会跑，只有 hook 来得及）。

use std::io::{self, Write};
use std::sync::Once;

use crossterm::cursor::Show;
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};

pub struct TerminalGuard {
    active: bool,
}

impl TerminalGuard {
    pub fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        // 从这里起任何一步失败，guard 的 Drop 都会把已经改掉的状态还原
        let guard = Self { active: true };
        install_panic_hook();
        let mut out = io::stdout();
        execute!(out, EnterAlternateScreen, EnableMouseCapture)?;
        enable_paste_and_focus(&mut out);
        Ok(guard)
    }

    /// 还原终端。可重复调用，只有第一次生效。
    pub fn restore(&mut self) -> io::Result<()> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        restore_terminal()
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// 优先使用终端明确标记的粘贴，保留旧控制台的原生键盘和焦点事件。
fn enable_paste_and_focus(out: &mut impl Write) {
    #[cfg(windows)]
    if !super::win_input::enable_vt_input() {
        return;
    }
    let _ = execute!(out, crossterm::event::EnableBracketedPaste);
    #[cfg(not(windows))]
    let _ = execute!(out, crossterm::event::EnableFocusChange);
}

fn disable_paste_and_focus(out: &mut impl Write) {
    let _ = execute!(out, crossterm::event::DisableBracketedPaste);
    #[cfg(not(windows))]
    let _ = execute!(out, crossterm::event::DisableFocusChange);
}

/// 把终端还原成进入前的样子。每一步都尽力执行，返回遇到的第一个错误。
fn restore_terminal() -> io::Result<()> {
    let mut out = io::stdout();
    disable_paste_and_focus(&mut out);
    let screen = execute!(out, LeaveAlternateScreen, DisableMouseCapture, Show);
    let raw = disable_raw_mode();
    screen.and(raw)
}

/// panic 时先还原终端再交给原来的 hook 打印信息，否则报错文字会糊在 raw 模式的
/// 备用屏上，退出后终端还留在鼠标捕获状态。
fn install_panic_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = restore_terminal();
            previous(info);
        }));
    });
}
