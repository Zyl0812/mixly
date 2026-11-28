//! 播放状态快照与 Claude Code status line 渲染。
//!
//! CLI 和 TUI 播放会话将快照写入配置目录下的 `now-playing.json`；
//! `mixly status --claude` 读取并渲染音乐行，空间充足时加一行歌词。本模块不含任何网络或播放器初始化。

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// now-playing.json 协议版本。
pub const NOW_PLAYING_VERSION: u32 = 1;
/// 渲染时超过该毫秒数未更新视为过期，不显示旧歌曲。
pub const STALE_MS: u64 = 3000;
/// 轨道最长显示格数。
pub const TRACK_MAX: usize = 24;
const TRACK_MIN: usize = 8;
/// 旧版两行布局的阈值，保留给已有调用方。
#[deprecated(note = "the compact status line uses an 8-cell minimum track")]
pub const TRACK_MIN_TWO_LINE: usize = 12;

const CORAL: &str = "\x1b[38;2;217;119;87m";
const CORAL_256: &str = "\x1b[38;5;173m";
const DIM: &str = "\x1b[38;5;245m";
const TRACK: &str = "\x1b[38;5;240m";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NowPlaying {
    pub version: u32,
    pub pid: u32,
    pub updated_at_ms: u64,
    pub platform: String,
    pub song_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub paused: bool,
    pub lyric: Option<String>,
    /// 发布方：`cli` | `tui`。v1 追加的可选字段，旧读取方忽略即可。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl NowPlaying {
    pub fn stale(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.updated_at_ms) > STALE_MS
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 原子写入状态文件（临时文件 + rename，避免读取方看到半个文件）。
pub fn write_now_playing(path: &Path, np: &NowPlaying) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let data = serde_json::to_string(np)?;
    fs::write(&tmp, data).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("commit {}", path.display()))?;
    Ok(())
}

fn read_raw(path: &Path) -> Option<NowPlaying> {
    let data = fs::read_to_string(path).ok()?;
    serde_json::from_str(&data).ok()
}

/// 读取未过期的状态；缺失、损坏、正在写入或过期都返回 None（调用方按“无播放”处理）。
pub fn read_now_playing(path: &Path) -> Option<NowPlaying> {
    let np = read_raw(path)?;
    if np.stale(now_ms()) {
        return None;
    }
    Some(np)
}

/// 播放进程正常退出时清理：仅当状态文件的 pid 仍属于当前进程才删除，
/// 避免误删后来启动的播放器状态。
pub fn clear_now_playing(path: &Path, pid: u32) {
    if let Some(np) = read_raw(path) {
        if np.pid == pid {
            let _ = fs::remove_file(path);
        }
    }
}

/// 渲染 Claude Code 状态栏。宿主没有提供 LINES 时使用单行布局。
pub fn render_claude_status(np: &NowPlaying, columns: usize) -> String {
    let lines = std::env::var("LINES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let coral = if std::env::var_os("NO_COLOR").is_some() {
        None
    } else {
        let colorterm = std::env::var("COLORTERM").unwrap_or_default();
        let truecolor = colorterm.eq_ignore_ascii_case("truecolor")
            || colorterm.eq_ignore_ascii_case("24bit")
            || std::env::var_os("WT_SESSION").is_some();
        Some(if truecolor { CORAL } else { CORAL_256 })
    };
    render_status(np, columns, lines, coral)
}

fn render_status(np: &NowPlaying, columns: usize, lines: usize, coral: Option<&str>) -> String {
    let width = columns.saturating_sub(4); // Claude Code 的左右边距
    if width == 0 {
        return String::new();
    }
    let position = if np.position_secs.is_finite() {
        np.position_secs.max(0.0)
    } else {
        0.0
    };
    let elapsed = crate::models::fmt_hms(position as u64);
    if width < elapsed.len() + 2 {
        // 连状态符和已播时间都放不下时，优先留给时间。
        return format!("{}\n", trunc(&elapsed, width));
    }

    let mut title = single_line(&np.title);
    let mut artists = single_line(&np.artists.join("、"));
    if title.is_empty() {
        title = std::mem::take(&mut artists);
    }
    let duration = np.duration_secs;
    let known = duration.is_finite() && duration > 0.0;
    let mut total = if known {
        format!(" / {}", crate::models::fmt_hms(duration as u64))
    } else {
        String::new()
    };

    // 状态符加空格 2 格，曲目信息与时间间隔 2 格。先为两个时间预留位置。
    let label_space = width.saturating_sub(4 + elapsed.len());
    let mut label_budget = label_space.saturating_sub(total.len());
    if label_space < total.len() || label_budget < title.width().min(6) {
        total.clear();
        label_budget = label_space;
    }

    let artist_width = if artists.is_empty() {
        0
    } else {
        3 + artists.width()
    };
    let track_width = label_budget
        .saturating_sub(title.width() + artist_width + 2)
        .min(TRACK_MAX);
    let artist_budget = label_budget.saturating_sub(title.width() + 3);
    let title = trunc(&title, label_budget);

    let mut out = String::new();
    // 仅给有内容的段着色；NO_COLOR 连粗体、复位码也不输出。
    let mut segment = |text: &str, style: &str| {
        if coral.is_some() && !text.is_empty() && !style.is_empty() {
            out.push_str(style);
            out.push_str(text);
            out.push_str(RESET);
        } else {
            out.push_str(text);
        }
    };
    let accent = if np.paused { DIM } else { coral.unwrap_or("") };
    segment(if np.paused { "‖" } else { "♫" }, accent);
    segment(" ", "");
    segment(&title, if np.paused { "" } else { BOLD });
    if !artists.is_empty() && (artist_budget >= 4 || artists.width() <= artist_budget) {
        segment(&format!(" · {}", trunc(&artists, artist_budget)), DIM);
    }
    if known && !title.is_empty() && track_width >= TRACK_MIN {
        let halves =
            ((position / duration).clamp(0.0, 1.0) * (2 * track_width) as f64).round() as usize;
        let mut played = "━".repeat(halves / 2);
        if halves % 2 == 1 {
            played.push('╾');
        }
        segment("  ", "");
        segment(&played, accent);
        segment(&"─".repeat(track_width - halves.div_ceil(2)), TRACK);
    }
    if !title.is_empty() {
        segment("  ", "");
    }
    segment(&elapsed, "");
    segment(&total, DIM);
    segment("\n", "");
    if !np.paused && lines >= 24 && width >= 40 {
        if let Some(lyric) = np
            .lyric
            .as_deref()
            .map(single_line)
            .filter(|s| !s.is_empty())
        {
            segment("╰ ", TRACK);
            segment(&trunc(&lyric, width - 2), DIM);
            segment("\n", "");
        }
    }
    out
}

fn single_line(text: &str) -> String {
    text.trim().replace(char::is_control, " ")
}

fn trunc(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text.width() <= max {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        used += grapheme.width();
        if used >= max {
            break;
        }
        out.push_str(grapheme);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn np() -> NowPlaying {
        NowPlaying {
            version: NOW_PLAYING_VERSION,
            pid: 42,
            updated_at_ms: now_ms(),
            platform: "qq".into(),
            song_id: "x".into(),
            title: "晴天".into(),
            artists: vec!["周杰伦".into()],
            position_secs: 134.0,
            duration_secs: 269.0,
            paused: false,
            lyric: Some("从前从前，有个人爱你很久……".into()),
            source: None,
        }
    }

    #[test]
    fn compact_layout_matches_approved_design() {
        let p = np();
        let wide = strip_ansi(&render_claude_status(&p, 100));
        assert_eq!(
            wide.lines().next().unwrap(),
            format!(
                "♫ 晴天 · 周杰伦  {}{}  02:14 / 04:29",
                "━".repeat(12),
                "─".repeat(12)
            )
        );
        let narrow = strip_ansi(&render_claude_status(&p, 30));
        assert_eq!(narrow, "♫ 晴天  02:14 / 04:29\n");
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut it = s.chars().peekable();
        while let Some(c) = it.next() {
            if c == '\x1b' {
                // 跳过 ESC [ ... m
                while let Some(&n) = it.peek() {
                    it.next();
                    if n == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn following_status_command_starts_on_its_own_line() {
        for columns in [30, 120] {
            let combined = render_claude_status(&np(), columns) + "ccstatusline";
            assert_eq!(combined.lines().last(), Some("ccstatusline"));
        }
    }

    #[test]
    fn lyrics_need_width_height_playback_and_text() {
        let mut p = np();
        for (cols, lines, n) in [(44, 24, 2), (43, 24, 1), (80, 23, 1), (80, 0, 1)] {
            assert_eq!(render_status(&p, cols, lines, None).lines().count(), n);
        }
        assert!(render_status(&p, 80, 24, None)
            .lines()
            .nth(1)
            .unwrap()
            .starts_with("╰ 从前"));
        p.lyric = Some("  ".into());
        assert_eq!(render_status(&p, 100, 40, None).lines().count(), 1);
        p.lyric = Some("歌词".into());
        p.paused = true;
        let paused = render_status(&p, 100, 40, Some(CORAL));
        assert_eq!(paused.lines().count(), 1);
        assert!(strip_ansi(&paused).starts_with("‖ "));
        assert!(!paused.contains(CORAL) && !paused.contains(BOLD));
    }

    #[test]
    fn narrowing_the_window_releases_segments_in_design_order() {
        let mut p = np();
        p.title = "晚风经过便利店".into();
        p.artists = vec!["林屿".into(), "慢车乐队".into()];
        for (cols, expected) in [
            (
                64,
                "♫ 晚风经过便利店 · 林屿、慢车乐队  ━━━━━─────  02:14 / 04:29",
            ),
            (56, "♫ 晚风经过便利店 · 林屿、慢车乐队  02:14 / 04:29"),
            (48, "♫ 晚风经过便利店 · 林屿、慢…  02:14 / 04:29"),
            (40, "♫ 晚风经过便利店  02:14 / 04:29"),
            (34, "♫ 晚风经过便利…  02:14 / 04:29"),
            (26, "♫ 晚风经过便利…  02:14"),
        ] {
            assert_eq!(render_status(&p, cols, 16, None).trim_end(), expected);
        }
    }

    #[test]
    fn half_cells_and_unknown_durations() {
        let mut p = np();
        p.position_secs = 0.5;
        p.duration_secs = 24.0;
        assert!(render_status(&p, 100, 0, None).contains(&format!("╾{}", "─".repeat(23))));
        p.position_secs = 27.0;
        assert!(render_status(&p, 100, 0, None).contains(&"━".repeat(24)));
        for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            p.duration_secs = invalid;
            assert_eq!(render_status(&p, 100, 0, None), "♫ 晴天 · 周杰伦  00:27\n");
        }
        p.position_secs = f64::NAN;
        assert!(render_status(&p, 100, 0, None).ends_with("00:00\n"));
    }

    #[test]
    fn narrow_cells_and_plain_text_match_colored_layout() {
        let mut p = np();
        p.title = "晚风经过便利店👩‍💻（现场版）".into();
        p.artists = vec!["林屿".into(), "慢车乐队".into()];
        p.lyric = Some("这行有换行\r\n和制表符\t".into());
        for cols in 0usize..=160 {
            let plain = render_status(&p, cols, 30, None);
            assert!(plain
                .lines()
                .all(|line| line.width() <= cols.saturating_sub(4)));
            assert!(!plain.contains('\x1b'));
            if cols >= 11 {
                assert!(plain.contains("02:14"));
            }
            for color in [CORAL, CORAL_256] {
                assert_eq!(strip_ansi(&render_status(&p, cols, 30, Some(color))), plain);
            }
        }
        assert_eq!(trunc("程👩‍💻序员", 5), "程👩‍💻…");
    }

    #[test]
    fn stale_file_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("now-playing.json");
        let mut p = np();
        p.updated_at_ms = now_ms().saturating_sub(STALE_MS + 1000);
        write_now_playing(&path, &p).unwrap();
        assert!(read_now_playing(&path).is_none());
    }

    #[test]
    fn clear_only_removes_own_pid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("now-playing.json");
        write_now_playing(&path, &np()).unwrap();
        clear_now_playing(&path, 999); // 别的进程
        assert!(path.exists());
        clear_now_playing(&path, 42); // 本进程
        assert!(!path.exists());
    }

    #[test]
    fn corrupt_file_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("now-playing.json");
        std::fs::write(&path, "not json{").unwrap();
        assert!(read_now_playing(&path).is_none());
    }
}
