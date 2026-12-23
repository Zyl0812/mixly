//! ConPTY 在 VT 输入模式下用虚拟键码为 0 的 UTF-16 记录转交括号粘贴。
//! Crossterm（0.29 仍然如此）会忽略这些记录中的 ESC 和换行。这里解析带边界的粘贴
//! 和 VT 键鼠报告，仍将原生键鼠及普通 IME 输入交给 Crossterm。
use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{
    GetConsoleMode, GetStdHandle, PeekConsoleInputW, ReadConsoleInputW, SetConsoleMode,
    ENABLE_VIRTUAL_TERMINAL_INPUT, INPUT_RECORD, KEY_EVENT, STD_INPUT_HANDLE,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use super::events::INPUT_MAX_CHARS;

pub fn enable_vt_input() -> bool {
    // 鼠标捕获已保存原输入模式，退出时 DisableMouseCapture 会恢复它。
    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0;
        GetConsoleMode(handle, &mut mode) != 0
            && SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_INPUT) != 0
    }
}

#[derive(Default)]
pub struct WindowsInput {
    escape: Vec<u8>,
    end_match: usize,
    paste: Option<Vec<u16>>,
    escape_at: Option<Instant>,
}

impl WindowsInput {
    pub fn read_batch(&mut self, timeout: Duration, limit: usize) -> io::Result<Vec<Event>> {
        let mut events = Vec::new();
        // 等待控制台输入句柄，不把事件从队列移走，便于先检查是否是粘贴边界。
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // 单独的 ESC 也可能用 Unicode 记录发送；给后续粘贴边界留一个短前缀窗口。
        let escape_wait = Duration::from_millis(40);
        let wait = self.escape_at.map_or(timeout, |at| {
            timeout.min(escape_wait.saturating_sub(at.elapsed()))
        });
        match unsafe { WaitForSingleObject(handle, wait.as_millis() as u32) } {
            WAIT_TIMEOUT => {
                if self.escape_at.is_some_and(|at| at.elapsed() >= escape_wait) {
                    self.escape_at = None;
                    if self.escape.len() == 1 {
                        events.push(Event::Key(KeyEvent::from(KeyCode::Esc)));
                    }
                    self.escape.clear();
                }
                return Ok(events);
            }
            WAIT_FAILED => return Err(io::Error::last_os_error()),
            _ => {}
        }
        for _ in 0..limit {
            let mut record = INPUT_RECORD::default();
            let mut count = 0;
            if unsafe { PeekConsoleInputW(handle, &mut record, 1, &mut count) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if count == 0 {
                break;
            }
            if record.EventType == KEY_EVENT as u16 {
                // EventType 确定联合体成员，UnicodeChar 是单个 UTF-16 码元。
                let key = unsafe { record.Event.KeyEvent };
                let unit = unsafe { key.uChar.UnicodeChar };
                let packet = key.wVirtualKeyCode == 0;
                if self.paste.is_some()
                    || (packet && (unit < 32 || unit == 127 || !self.escape.is_empty()))
                {
                    if unsafe { ReadConsoleInputW(handle, &mut record, 1, &mut count) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if key.bKeyDown != 0 && unit != 0 {
                        if let Some(ev) = self.push_unit(unit) {
                            events.push(ev);
                        }
                    }
                    continue;
                }
                if !packet && key.bKeyDown != 0 && !self.escape.is_empty() {
                    if self.escape.len() == 1 {
                        events.push(Event::Key(KeyEvent::from(KeyCode::Esc)));
                    }
                    self.escape.clear();
                    self.escape_at = None;
                }
            }
            // 零超时使 Crossterm 只检查队首记录。若它忽略修饰键或释放事件，
            // 下一轮仍能在 Crossterm 之前检查紧随其后的粘贴边界。
            if event::poll(Duration::ZERO)? {
                events.push(event::read()?);
            }
        }
        Ok(events)
    }

    fn push_unit(&mut self, unit: u16) -> Option<Event> {
        if let Some(body) = self.paste.as_mut() {
            const END: &[u8] = b"\x1b[201~";
            if unit == u16::from(END[self.end_match]) {
                self.end_match += 1;
                if self.end_match == END.len() {
                    self.end_match = 0;
                    return self
                        .paste
                        .take()
                        .map(|text| Event::Paste(String::from_utf16_lossy(&text)));
                }
            } else {
                // 多保留一个字符，让输入框可以提示截断，超出部分只扫描结束标记。
                let cap = 2 * (INPUT_MAX_CHARS + 1);
                body.extend(
                    END[..self.end_match]
                        .iter()
                        .copied()
                        .map(u16::from)
                        .take(cap - body.len()),
                );
                self.end_match = usize::from(unit == 27);
                if unit != 27 && body.len() < cap {
                    body.push(unit);
                }
            }
            return None;
        }

        if unit == 27 {
            let was_escape = self.escape.as_slice() == b"\x1b";
            self.escape.clear();
            self.escape.push(27);
            self.escape_at = Some(Instant::now());
            return was_escape.then(|| Event::Key(KeyEvent::from(KeyCode::Esc)));
        }
        if self.escape.is_empty() {
            let key = match unit {
                8 | 127 => KeyCode::Backspace,
                9 => KeyCode::Tab,
                10 | 13 => KeyCode::Enter,
                1..=26 => {
                    return Some(Event::Key(KeyEvent::new(
                        KeyCode::Char((b'a' + unit as u8 - 1) as char),
                        KeyModifiers::CONTROL,
                    )))
                }
                _ => return None,
            };
            return Some(Event::Key(KeyEvent::from(key)));
        }
        let byte = u8::try_from(unit)
            .ok()
            .filter(|u| (0x20..=0x7e).contains(u));
        let Some(byte) = byte else {
            self.escape.clear();
            self.escape_at = None;
            return None;
        };
        self.escape.push(byte);
        if self.escape.len() == 2 && matches!(byte, b'[' | b'O') {
            return None;
        }
        if self.escape.len() < 64 && self.escape.len() > 2 && !(0x40..=0x7e).contains(&byte) {
            return None;
        }
        let event = if self.escape == b"\x1b[200~" {
            self.paste = Some(Vec::new());
            None
        } else {
            vt_event(&self.escape)
        };
        self.escape.clear();
        self.escape_at = None;
        event
    }
}

/// ConPTY 有时转交 VT 字节而非 Windows 虚拟键（例如 SSH 客户端发送方向键）。
fn vt_event(sequence: &[u8]) -> Option<Event> {
    let (&last, prefix) = sequence.split_last()?;
    let args = prefix
        .strip_prefix(b"\x1b[")
        .or_else(|| prefix.strip_prefix(b"\x1bO"))?;
    let args = std::str::from_utf8(args).ok()?;
    if let Some(params) = args.strip_prefix('<') {
        let mut p = params.split(';');
        let button: u16 = p.next()?.parse().ok()?;
        let col = p.next()?.parse::<u16>().ok()?.checked_sub(1)?;
        let row = p.next()?.parse::<u16>().ok()?.checked_sub(1)?;
        let which = match button & 3 {
            0 => Some(MouseButton::Left),
            1 => Some(MouseButton::Middle),
            2 => Some(MouseButton::Right),
            _ => None,
        };
        let kind = match (last, button & 0x60) {
            (b'M', 64) if button & 3 == 0 => MouseEventKind::ScrollUp,
            (b'M', 64) if button & 3 == 1 => MouseEventKind::ScrollDown,
            (b'M', 32) => which.map_or(MouseEventKind::Moved, MouseEventKind::Drag),
            (b'M', 0) => MouseEventKind::Down(which?),
            (b'm', _) => MouseEventKind::Up(which?),
            _ => return None,
        };
        return Some(Event::Mouse(MouseEvent {
            kind,
            column: col,
            row,
            modifiers: vt_modifiers((button >> 2) & 7),
        }));
    }
    let mut p = args.split(';');
    let first = p.next().unwrap_or("");
    let modifiers = vt_modifiers(
        p.next()
            .and_then(|m| m.parse::<u16>().ok())
            .unwrap_or(1)
            .saturating_sub(1),
    );
    let code = match last {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'P' => KeyCode::F(1),
        b'~' if first == "11" => KeyCode::F(1),
        b'Z' => KeyCode::BackTab,
        b'I' if args.is_empty() => return Some(Event::FocusGained),
        b'O' if args.is_empty() => return Some(Event::FocusLost),
        _ => return None,
    };
    Some(Event::Key(KeyEvent::new(code, modifiers)))
}

fn vt_modifiers(bits: u16) -> KeyModifiers {
    let mut mods = KeyModifiers::NONE;
    mods.set(KeyModifiers::SHIFT, bits & 1 != 0);
    mods.set(KeyModifiers::ALT, bits & 2 != 0);
    mods.set(KeyModifiers::CONTROL, bits & 4 != 0);
    mods
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vt_navigation_and_mouse_reach_the_same_actions_as_native_events() {
        assert_eq!(
            vt_event(b"\x1bOP"),
            Some(Event::Key(KeyEvent::from(KeyCode::F(1))))
        );
        assert_eq!(
            vt_event(b"\x1b[1;5A"),
            Some(Event::Key(KeyEvent::new(
                KeyCode::Up,
                KeyModifiers::CONTROL
            )))
        );
        assert_eq!(
            vt_event(b"\x1b[<0;76;24M"),
            Some(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 75,
                row: 23,
                modifiers: KeyModifiers::NONE,
            }))
        );
    }

    /// 启动时问终端能力的应答若超时后才到，会走到这里：必须整段丢弃，不能变成按键。
    #[test]
    fn late_terminal_replies_never_become_keys() {
        let mut reader = WindowsInput::default();
        // Windows Terminal 1.25 的实际应答：DA1、字符格像素尺寸、设备状态
        for reply in [
            "\x1b[?61;4;6;7;14;21;22;23;24;28;32;42;52c",
            "\x1b[6;20;10t",
            "\x1b[0n",
        ] {
            for unit in reply.encode_utf16() {
                assert_eq!(reader.push_unit(unit), None, "{reply:?}");
            }
            assert!(reader.escape.is_empty(), "整段收完，不影响后面的按键");
        }
    }

    #[test]
    fn framed_paste_crosses_input_batches_without_executing_payload_keys() {
        let mut reader = WindowsInput::default();
        for chunk in ["\x1b[2", "00~qd测\r\n🎵", "\x1b[20"] {
            assert!(chunk
                .encode_utf16()
                .all(|unit| reader.push_unit(unit).is_none()));
        }
        let pasted: Vec<_> = "1~"
            .encode_utf16()
            .filter_map(|unit| reader.push_unit(unit))
            .collect();
        assert_eq!(pasted, [Event::Paste("qd测\r\n🎵".into())]);
        assert!(reader.paste.is_none());
    }
}
