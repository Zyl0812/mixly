//! 轻量动效的时间与插值工具。全部基于单调时钟（`Instant`），不依赖播放进度：
//! 加载时 mpv 的 time_pos 不走，用它驱动转圈会卡住不动。
//!
//! 动效都是「短、局部」的：歌词换行约四分之一秒，切曲约三分之一秒，只改几格的
//! 颜色/位置。`reduce_motion` 打开时调用方根本不启动它们。

use std::time::{Duration, Instant};

use ratatui::style::Color;

/// 歌词换行过渡时长
pub const LYRIC_ANIM: Duration = Duration::from_millis(260);
/// 切曲后曲目信息扫入时长
pub const SONG_ANIM: Duration = Duration::from_millis(360);
/// 浮层打开时的淡入时长
pub const OVERLAY_ANIM: Duration = Duration::from_millis(260);

/// 动效进行中时的帧间隔（约 25 帧/秒，只在上面那几百毫秒里用）
pub const FRAME_ANIM: Duration = Duration::from_millis(40);
/// 有加载转圈时的帧间隔
pub const FRAME_BUSY: Duration = Duration::from_millis(100);
/// 常规帧间隔（播放中刷新进度 / 歌词）
pub const FRAME_NORMAL: Duration = Duration::from_millis(200);
/// 空闲帧间隔（没在播、没在加载、最近没有输入，或窗口失焦）
pub const FRAME_IDLE: Duration = Duration::from_millis(500);
/// 最近一次输入后的这段时间内保持常规帧率，操作反馈不拖沓
pub const INPUT_GRACE: Duration = Duration::from_millis(1000);

/// 加载转圈每帧停留时长
const SPINNER_FRAME: Duration = Duration::from_millis(100);
const SPINNER: [&str; 8] = ["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"];

/// 转圈当前帧。`slow` = 播放中的慢速转动（每帧 200ms，和原来的观感一致）。
pub fn spinner_frame(elapsed: Duration, slow: bool) -> &'static str {
    let step = if slow { 2 } else { 1 };
    let i = (elapsed.as_millis() / (SPINNER_FRAME.as_millis() * step)) as usize;
    SPINNER[i % SPINNER.len()]
}

/// 从 `start` 起、时长 `dur` 的动效在 `now` 的进度 [0,1)；没开始或已结束返回 `None`。
pub fn progress(start: Option<Instant>, now: Instant, dur: Duration) -> Option<f32> {
    let elapsed = now.saturating_duration_since(start?);
    (elapsed < dur).then(|| elapsed.as_secs_f32() / dur.as_secs_f32())
}

/// 先快后慢的缓出曲线。
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t)
}

/// 两个颜色之间线性插值。主题色都是 RGB；万一不是就在中点直接跳变。
pub fn lerp_color(from: Color, to: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    match (from, to) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
            Color::Rgb(mix(r1, r2), mix(g1, g2), mix(b1, b2))
        }
        _ if t < 0.5 => from,
        _ => to,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_runs_from_zero_to_end_then_stops() {
        let t0 = Instant::now();
        let dur = Duration::from_millis(200);
        assert_eq!(progress(None, t0, dur), None);
        assert_eq!(progress(Some(t0), t0, dur), Some(0.0));
        let mid = progress(Some(t0), t0 + Duration::from_millis(100), dur).unwrap();
        assert!((mid - 0.5).abs() < 1e-3);
        // 到点即结束（返回 None，调用方据此停掉高帧率）
        assert_eq!(progress(Some(t0), t0 + dur, dur), None);
        assert_eq!(progress(Some(t0), t0 + Duration::from_secs(9), dur), None);
        // 时钟读数早于起点（不该发生）按 0 处理而不是 panic
        assert_eq!(progress(Some(t0 + dur), t0, dur), Some(0.0));
    }

    /// 转圈只看单调时钟：时间走它就转，和播放进度无关。
    #[test]
    fn spinner_advances_with_the_clock() {
        let at = |ms| spinner_frame(Duration::from_millis(ms), false);
        assert_eq!(at(0), "⣾");
        assert_eq!(at(99), "⣾");
        assert_eq!(at(100), "⣽");
        assert_eq!(at(800), "⣾", "8 帧一圈");
        // 慢速：200ms 一帧
        assert_eq!(spinner_frame(Duration::from_millis(100), true), "⣾");
        assert_eq!(spinner_frame(Duration::from_millis(200), true), "⣽");
    }

    #[test]
    fn lerp_color_hits_both_ends() {
        let a = Color::Rgb(0, 100, 200);
        let b = Color::Rgb(100, 0, 100);
        assert_eq!(lerp_color(a, b, 0.0), a);
        assert_eq!(lerp_color(a, b, 1.0), b);
        assert_eq!(lerp_color(a, b, 0.5), Color::Rgb(50, 50, 150));
        assert_eq!(lerp_color(a, b, 7.0), b, "越界的 t 被夹住");
        // 非 RGB 色不插值，中点跳变
        assert_eq!(lerp_color(Color::Red, Color::Blue, 0.2), Color::Red);
        assert_eq!(lerp_color(Color::Red, Color::Blue, 0.8), Color::Blue);
    }

    #[test]
    fn ease_out_is_monotonic_and_bounded() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert!(ease_out(0.5) > 0.5, "缓出：前半段走得更多");
        assert_eq!(ease_out(-1.0), 0.0);
        assert_eq!(ease_out(2.0), 1.0);
    }
}
