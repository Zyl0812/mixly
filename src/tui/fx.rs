//! 切歌与浮层打开的过渡效果（tachyonfx）。
//!
//! 效果只在画完的格子上改颜色、不改字符，所以宽字符不会被拆开，也不会动布局和命中区。
//! 不保存效果对象：每帧按 [`super::motion`] 给出的进度重建一次再推进到那个时刻，
//! 时钟、「减少动态效果」和失焦的判断都仍然只在 `App` 里有一份。

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use tachyonfx::pattern::SweepPattern;
use tachyonfx::{fx, ColorSpace, Duration, Effect, Interpolation, Motion};

/// 效果内部的时间刻度。总时长由 `motion` 的常量决定，这里只需要足够细的进度。
const TICKS: u32 = 1000;
/// 切歌扫入时渐变边缘的宽度（格）
const SWEEP_EDGE: u16 = 12;

/// 切歌：曲目信息从左到右由底色 `bg` 显出来。`area` 只应包含文字，不能含封面。
pub fn track_change(progress: f32, area: Rect, bg: Color, buf: &mut Buffer) {
    let timer = (TICKS, Interpolation::QuadOut);
    let effect = fx::sweep_in(Motion::LeftToRight, SWEEP_EDGE, 0, bg, timer);
    apply(effect, progress, area, buf);
}

/// 浮层打开：浮层从背景色 `bg` 自上而下淡入。
pub fn overlay_open(progress: f32, area: Rect, bg: Color, buf: &mut Buffer) {
    // 渐变带本身就很宽，再叠缓出曲线会让后半程看不出变化，用匀速
    let effect = fx::fade_from(bg, bg, (TICKS, Interpolation::Linear))
        // 图案描述的是「盖住的那层」往哪边退：向下退，内容就自上而下露出来
        .with_pattern(SweepPattern::down_to_up(area.height));
    apply(effect, progress, area, buf);
}

fn apply(effect: Effect, progress: f32, area: Rect, buf: &mut Buffer) {
    let elapsed = Duration::from_millis((progress.clamp(0.0, 1.0) * TICKS as f32) as u32);
    effect
        .with_color_space(ColorSpace::Rgb)
        .process(elapsed, buf, area.intersection(buf.area));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;

    const BG: Color = Color::Rgb(240, 230, 210);
    const FG: Color = Color::Rgb(30, 30, 30);

    fn sample() -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 6));
        buf.set_style(buf.area, Style::new().fg(FG).bg(BG));
        for y in 0..6 {
            buf.set_string(
                0,
                y,
                "夜空中最亮的星 — 逃跑计划 abc",
                Style::new().fg(FG).bg(BG),
            );
        }
        buf
    }

    /// 两种效果都只改颜色、只动给定区域，起点看不见字、终点与原画面完全一致。
    #[test]
    fn effects_only_recolor_their_own_area() {
        let area = Rect::new(4, 1, 30, 4);
        for run in [track_change, overlay_open] {
            let original = sample();
            for progress in [0.0, 0.3, 0.7, 1.0] {
                let mut buf = original.clone();
                run(progress, area, BG, &mut buf);
                for pos in buf.area.positions() {
                    assert_eq!(buf[pos].symbol(), original[pos].symbol());
                    if !area.contains(pos) {
                        assert_eq!(buf[pos], original[pos], "{pos} 不在区域内");
                    }
                }
                // 用 diff 比较：宽字符的续格不会输出到终端，颜色是什么都无所谓
                let changed = original.diff(&buf);
                match progress {
                    0.0 => assert!(
                        !changed.is_empty() && changed.iter().all(|(_, _, c)| c.fg == BG),
                        "起点全隐去"
                    ),
                    1.0 => assert!(changed.is_empty(), "终点还原"),
                    _ => assert!(!changed.is_empty(), "{progress} 应在过渡中"),
                }
            }
            // 越界和空区域不 panic
            run(0.5, Rect::new(30, 4, 50, 50), BG, &mut sample());
            run(0.5, Rect::new(3, 3, 0, 0), BG, &mut sample());
        }
    }
}
