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

/// 括号粘贴与焦点上报是可选能力：终端不认就算了，不影响进入 TUI。
///
/// Windows 上不发这两个开关：crossterm 在 Windows 读的是控制台输入记录而不是 VT
/// 输入流，不会产生 `Event::Paste`；开了括号粘贴反而有风险——粘贴内容两端的
/// `ESC[200~` 标记若被终端转成按键事件，其中的 Esc 在普通模式下就是「退出」。
/// 那边粘贴靠事件层的连发按键归并识别，焦点变化由控制台原生的焦点记录上报，
/// 都不需要开关。
#[cfg(not(windows))]
fn enable_paste_and_focus(out: &mut impl Write) {
    use crossterm::event::{EnableBracketedPaste, EnableFocusChange};
    let _ = execute!(out, EnableBracketedPaste);
    let _ = execute!(out, EnableFocusChange);
}

#[cfg(windows)]
fn enable_paste_and_focus(_out: &mut impl Write) {}

#[cfg(not(windows))]
fn disable_paste_and_focus(out: &mut impl Write) {
    use crossterm::event::{DisableBracketedPaste, DisableFocusChange};
    let _ = execute!(out, DisableBracketedPaste);
    let _ = execute!(out, DisableFocusChange);
}

#[cfg(windows)]
fn disable_paste_and_focus(_out: &mut impl Write) {}

/// 把终端还原成进入前的样子。每一步都尽力执行，返回遇到的第一个错误。
fn restore_terminal() -> io::Result<()> {
    let mut out = io::stdout();
    disable_paste_and_focus(&mut out);
    let raw = disable_raw_mode();
    let screen = execute!(out, LeaveAlternateScreen, DisableMouseCapture, Show);
    raw.and(screen)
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
