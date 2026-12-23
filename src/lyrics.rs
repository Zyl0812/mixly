//! Robust LRC parsing and current-line tracking.

use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::models::{LyricText, LyricsState};

/// 原文与翻译的时间戳允许的误差（秒）：两份歌词的小数位数可能不同。
const TRANSLATION_TOLERANCE: f64 = 0.05;
/// 本地歌词文件大小上限，防止误把别的大文件当歌词读进来
const MAX_LRC_BYTES: u64 = 1024 * 1024;

/// Parse LRC text into (timestamp_seconds, text) pairs, sorted by time.
///
/// Tolerates:
/// - blank lines
/// - malformed timestamps (skipped)
/// - multiple time tags on one line
/// - optional hours, fractional seconds of varying precision
pub fn parse_lrc(input: &str) -> Vec<(f64, String)> {
    let mut lines = Vec::new();
    for raw in input.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // metadata tags like [ar:...] [ti:...] — skip if not timestamps
        let mut rest = line;
        let mut tags: Vec<f64> = Vec::new();
        while rest.starts_with('[') {
            if let Some(end) = rest.find(']') {
                let inner = &rest[1..end];
                if let Some(ts) = parse_timestamp(inner) {
                    tags.push(ts);
                } else if tags.is_empty() && !inner.is_empty() {
                    // pure metadata line
                    break;
                }
                rest = &rest[end + 1..];
            } else {
                break;
            }
        }
        let text = rest.trim();
        if tags.is_empty() {
            continue;
        }
        // keep empty text (instrumental markers) if tagged
        for ts in tags {
            lines.push((ts, text.to_string()));
        }
    }
    lines.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    lines
}

/// Parse `mm:ss`, `mm:ss.xx`, `mm:ss.xxx`, or `h:mm:ss.xx`.
fn parse_timestamp(s: &str) -> Option<f64> {
    // Must look like time: contains ':' and starts with digit
    let s = s.trim();
    if s.is_empty() || !s.chars().next()?.is_ascii_digit() {
        return None;
    }
    // Reject pure metadata like `ar:Artist` (no second numeric part pattern)
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    // last part is ss.xx
    let sec_part = parts.last()?;
    if !sec_part.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    for p in &parts[..parts.len() - 1] {
        if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
    }

    let seconds: f64 = sec_part.parse().ok()?;
    if parts.len() == 2 {
        let minutes: f64 = parts[0].parse().ok()?;
        Some(minutes * 60.0 + seconds)
    } else {
        let hours: f64 = parts[0].parse().ok()?;
        let minutes: f64 = parts[1].parse().ok()?;
        Some(hours * 3600.0 + minutes * 60.0 + seconds)
    }
}

pub fn lyrics_state_from_lrc(input: &str) -> LyricsState {
    LyricsState {
        lines: parse_lrc(input),
        ..LyricsState::default()
    }
}

/// 解析原文并把翻译按时间戳对到每一行上。
pub fn lyrics_state(text: &LyricText) -> LyricsState {
    let mut state = lyrics_state_from_lrc(&text.original);
    let Some(translation) = text.translation.as_deref() else {
        return state;
    };
    let translated = parse_lrc(translation);
    let matched: Vec<Option<String>> = state
        .lines
        .iter()
        .map(|(ts, original)| {
            // 两份都按时间升序：从第一个不早于「ts - 误差」的开始看即可
            let start = translated.partition_point(|(t, _)| *t < ts - TRANSLATION_TOLERANCE);
            translated[start..]
                .iter()
                .take_while(|(t, _)| *t <= ts + TRANSLATION_TOLERANCE)
                .map(|(_, line)| line.as_str())
                // QQ 音乐用 "//" 占位表示这行没有翻译
                .find(|line| !line.is_empty() && *line != "//" && line != original)
                .map(str::to_owned)
        })
        .collect();
    if matched.iter().any(Option::is_some) {
        state.translations = matched;
    }
    state
}

/// 读取本地歌曲旁边的同名 `.lrc`。没有这个文件返回 `Ok(None)`。
pub fn read_sidecar_lrc(audio: &Path) -> Result<Option<String>> {
    let path = audio.with_extension("lrc");
    let Ok(meta) = std::fs::metadata(&path) else {
        return Ok(None);
    };
    if meta.len() > MAX_LRC_BYTES {
        bail!("歌词文件过大: {}", path.display());
    }
    let bytes = std::fs::read(&path).with_context(|| format!("读取歌词 {}", path.display()))?;
    Ok(Some(decode_lrc(&bytes)))
}

/// 网上下载的中文 .lrc 常见 UTF-8（带或不带 BOM）、UTF-16 和 GBK。
fn decode_lrc(bytes: &[u8]) -> String {
    if let Some((encoding, _)) = encoding_rs::Encoding::for_bom(bytes) {
        return encoding.decode(bytes).0.into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => encoding_rs::GB18030.decode(bytes).0.into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_lrc() {
        let lrc = r#"
[ti:Test]
[00:01.00]Hello
[00:05.50]World
"#;
        let lines = parse_lrc(lrc);
        assert_eq!(lines.len(), 2);
        assert!((lines[0].0 - 1.0).abs() < 0.001);
        assert_eq!(lines[0].1, "Hello");
        assert!((lines[1].0 - 5.5).abs() < 0.001);
    }

    #[test]
    fn multi_tag_line() {
        let lrc = "[00:10.00][00:20.00]Twice";
        let lines = parse_lrc(lrc);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].1, "Twice");
        assert_eq!(lines[1].1, "Twice");
        assert!((lines[0].0 - 10.0).abs() < 0.001);
        assert!((lines[1].0 - 20.0).abs() < 0.001);
    }

    #[test]
    fn skips_malformed_and_blank() {
        let lrc = r#"
[bad]
[00:xx.00]nope

[01:02.03]ok
[99:99]also ok-ish
"#;
        let lines = parse_lrc(lrc);
        assert!(lines.iter().any(|(_, t)| t == "ok"));
        // 99:99 → 99*60+99 = 6039
        assert!(lines
            .iter()
            .any(|(t, text)| text == "also ok-ish" && *t > 6000.0));
    }

    #[test]
    fn current_line_tracking() {
        let mut state = lyrics_state_from_lrc("[00:00.00]a\n[00:10.00]b\n[00:20.00]c\n");
        state.update_index(0.0);
        assert_eq!(state.current_line(), Some("a"));
        state.update_index(10.5);
        assert_eq!(state.current_line(), Some("b"));
        state.update_index(100.0);
        assert_eq!(state.current_line(), Some("c"));
    }

    #[test]
    fn translation_is_matched_by_timestamp() {
        let text = LyricText {
            original: "[00:01.00]Hello\n[00:05.50]World\n[00:09.00]♪\n[00:12.00]Same".into(),
            translation: Some(
                "[by:x]\n[00:01.000]你好\n[00:05.49]世界\n[00:09.00]//\n[00:12.00]Same".into(),
            ),
        };
        let mut state = lyrics_state(&text);
        assert_eq!(
            state.translations,
            [Some("你好".to_string()), Some("世界".into()), None, None]
        );
        assert_eq!(state.current_translation(), None, "还没定位到任何一行");
        state.update_index(6.0);
        assert_eq!(state.current_translation(), Some("世界"));
        state.update_index(10.0);
        assert_eq!(state.current_translation(), None);
    }

    #[test]
    fn no_usable_translation_leaves_translations_empty() {
        let mut text = LyricText {
            original: "[00:01.00]a".into(),
            translation: None,
        };
        assert!(lyrics_state(&text).translations.is_empty());
        text.translation = Some("[00:01.00]//".into());
        assert!(lyrics_state(&text).translations.is_empty());
    }

    #[test]
    fn sidecar_lrc_handles_common_encodings() {
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("晴天.flac");
        assert_eq!(read_sidecar_lrc(&audio).unwrap(), None);
        let lrc = dir.path().join("晴天.lrc");
        let text = "[00:01.00]故事的小黄花";
        let (gbk, _, _) = encoding_rs::GBK.encode(text);
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let bom = [b"\xEF\xBB\xBF", text.as_bytes()].concat();
        for bytes in [text.as_bytes().to_vec(), gbk.into_owned(), utf16, bom] {
            std::fs::write(&lrc, bytes).unwrap();
            assert_eq!(read_sidecar_lrc(&audio).unwrap().as_deref(), Some(text));
        }
    }

    #[test]
    fn fractional_and_hours() {
        let lines = parse_lrc("[1:02:03.5]long");
        assert_eq!(lines.len(), 1);
        assert!((lines[0].0 - (3600.0 + 120.0 + 3.5)).abs() < 0.001);
    }
}
