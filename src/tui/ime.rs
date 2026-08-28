//! 进入 TUI 时把输入法切成英文，退出时还原。
//!
//! 背景：Windows 的 IME 开/关（中文/英文）状态是按输入上下文继承的——启动 TUI 时
//! 控制台停留在 shell 里上次用过的模式，跟 TUI 代码无关。这里用 IMM32 把控制台输入
//! 上下文的打开状态关掉（= 英文模式），drop 时还原。用户仍可按 Shift 手动切回中文，
//! 搜索中文歌名不受影响。非 Windows 平台是空操作。

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::Console::GetConsoleWindow;
    use windows_sys::Win32::UI::Input::Ime::{
        ImmGetContext, ImmGetOpenStatus, ImmReleaseContext, ImmSetOpenStatus,
    };

    /// 进入 TUI 时创建，drop 时还原 IME 打开状态。
    pub struct ImeGuard {
        hwnd: windows_sys::Win32::Foundation::HWND,
        himc: windows_sys::Win32::UI::Input::Ime::HIMC,
        was_open: bool,
    }

    impl ImeGuard {
        /// 关闭控制台 IME（英文模式）。返回 None = 没有输入上下文（未装 IME 等），无需还原。
        pub fn enter() -> Option<Self> {
            unsafe {
                let hwnd = GetConsoleWindow();
                if hwnd.is_null() {
                    return None;
                }
                let himc = ImmGetContext(hwnd);
                if himc.is_null() {
                    return None;
                }
                let was_open = ImmGetOpenStatus(himc) != 0;
                if was_open {
                    ImmSetOpenStatus(himc, 0);
                }
                Some(Self {
                    hwnd,
                    himc,
                    was_open,
                })
            }
        }
    }

    impl Drop for ImeGuard {
        fn drop(&mut self) {
            unsafe {
                if self.was_open {
                    ImmSetOpenStatus(self.himc, 1);
                }
                ImmReleaseContext(self.hwnd, self.himc);
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    /// 非 Windows 平台没有 IME 概念，enter 恒为 None。
    pub struct ImeGuard;

    impl ImeGuard {
        pub fn enter() -> Option<Self> {
            None
        }
    }
}

pub use imp::ImeGuard;
