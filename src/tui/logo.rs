//! 播放页封面：内嵌 logo PNG，按终端可用区域实时缩放渲染成盲文点阵字符画。
//!
//! 终端格宽高比约 1:2，一个盲文字符正好是 2×4 点阵，因此每格对应图像里
//! 2（宽）×4（高）个正方形像素块，按点位组合成 U+2800 起的盲文字符。
//! 相比半格块渲染，分辨率在两个方向上各提升一倍（合计 4 倍）。
//! `ascii=true` 时回退为等宽字体常见的半格块采样（`#` `"` `_` 空格），
//! 用于终端字体不含盲文字形的场景。

use std::sync::{Mutex, OnceLock};

static PNG: &[u8] = include_bytes!("logo.png");

/// 盲文点判定为「有墨」的最低覆盖率。线条断裂就调低，噪点多就调高。
const INK_COVERAGE: f64 = 0.20; // ponytail: 经验值旋钮，点比半格块小很多，阈值相应调低

/// ASCII 回退模式（半格采样）判定为「有墨」的最低覆盖率。
const ASCII_INK_COVERAGE: f64 = 0.30; // ponytail: 经验值旋钮，观感不对时微调

/// `render()` 结果缓存的一格：(参数, 渲染结果)。
type RenderCache = Option<((u16, u16, bool), Vec<String>)>;

/// 渲染出的字符画最大列数（再宽也没有更多细节，只会占掉歌词空间）。
const MAX_COLS: u16 = 44;

struct Mask {
    w: u32,
    h: u32,
    ink: Vec<bool>,
}

fn build_mask() -> Option<Mask> {
    let img = image::load_from_memory(PNG).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    // 墨 = 不透明且偏暗（黑色线稿；透明/白底都不算）
    let ink: Vec<bool> = img
        .pixels()
        .map(|p| p.0[3] >= 128 && (p.0[0] as u32 + p.0[1] as u32 + p.0[2] as u32) / 3 < 128)
        .collect();

    // 裁掉四周空白，让可用面积全部留给图形本体
    let mut x0 = w;
    let mut y0 = h;
    let mut x1 = 0u32;
    let mut y1 = 0u32;
    for y in 0..h {
        for x in 0..w {
            if ink[(y * w + x) as usize] {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if x1 < x0 {
        return None; // 全空图
    }
    let (cw, ch) = (x1 - x0 + 1, y1 - y0 + 1);
    let mut cropped = Vec::with_capacity((cw * ch) as usize);
    for y in y0..=y1 {
        for x in x0..=x1 {
            cropped.push(ink[(y * w + x) as usize]);
        }
    }
    Some(Mask {
        w: cw,
        h: ch,
        ink: cropped,
    })
}

fn mask() -> Option<&'static Mask> {
    static CELL: OnceLock<Option<Mask>> = OnceLock::new();
    CELL.get_or_init(build_mask).as_ref()
}

/// 在 `max_w` 列 × `max_h` 行内渲染 logo；区域太小返回空。
/// `ascii` 为 true 时用纯 ASCII 半格采样（字体不含盲文字形时的回退）。
pub fn render(max_w: u16, max_h: u16, ascii: bool) -> Vec<String> {
    let Some(m) = mask() else {
        return Vec::new();
    };
    if max_w < 16 || max_h < 8 {
        return Vec::new();
    }

    // 参数不变时（每 200ms 重绘 + 每次鼠标事件都会调用）直接复用上次结果。
    static CACHE: Mutex<RenderCache> = Mutex::new(None);
    let key = (max_w, max_h, ascii);
    let mut cache = CACHE.lock().unwrap();
    if let Some((cached_key, art)) = cache.as_ref() {
        if *cached_key == key {
            return art.clone();
        }
    }

    let out = if ascii {
        render_ascii(m, max_w, max_h)
    } else {
        render_braille(m, max_w, max_h)
    };
    *cache = Some((key, out.clone()));
    out
}

/// Unicode 模式：每格对应 2×4 个点阵像素块，编码成一个盲文字符（U+2800 起）。
fn render_braille(m: &Mask, max_w: u16, max_h: u16) -> Vec<String> {
    let max_w = max_w.min(MAX_COLS) as f64;
    let max_h = max_h as f64;
    // s = 每个点对应的图像像素数（点为正方形）；每格宽 2 点、高 4 点。
    let s = (m.w as f64 / (2.0 * max_w))
        .max(m.h as f64 / (4.0 * max_h))
        .max(1.0);
    let cols = ((m.w as f64 / (2.0 * s)) as u32).max(1);
    let rows = ((m.h as f64 / (4.0 * s)).ceil() as u32).max(1);

    // 点位 (col, row) -> 盲文 bit，按 Unicode 盲文编码顺序排布。
    const DOT_BITS: [[u32; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];

    let mut out = Vec::with_capacity(rows as usize);
    for row in 0..rows {
        let mut line = String::with_capacity(cols as usize * 3);
        for col in 0..cols {
            let mut bits = 0u32;
            for (dc, col_bits) in DOT_BITS.iter().enumerate() {
                for (dr, &bit) in col_bits.iter().enumerate() {
                    let xa = (col * 2 + dc as u32) as f64 * s;
                    let ya = (row * 4 + dr as u32) as f64 * s;
                    if coverage(m, xa, xa + s, ya, ya + s) >= INK_COVERAGE {
                        bits |= bit;
                    }
                }
            }
            line.push(char::from_u32(0x2800 + bits).expect("盲文码点固定合法"));
        }
        out.push(line);
    }
    out
}

/// ASCII 回退模式：每格对应 1×2 的像素块，上下半格分别用 `#` `"` `_` 空格表示。
fn render_ascii(m: &Mask, max_w: u16, max_h: u16) -> Vec<String> {
    let max_w = max_w.min(MAX_COLS) as f64;
    let max_h = max_h as f64;
    // s = 每列对应的图像像素数；每行对应 2s（格子 1:2）
    let s = (m.w as f64 / max_w)
        .max(m.h as f64 / (2.0 * max_h))
        .max(1.0);
    let cols = ((m.w as f64 / s) as u32).max(1);
    let rows = ((m.h as f64 / (2.0 * s)).ceil() as u32).max(1);

    let mut out = Vec::with_capacity(rows as usize);
    for row in 0..rows {
        let mut line = String::with_capacity(cols as usize);
        for col in 0..cols {
            let xa = col as f64 * s;
            let xb = xa + s;
            let ya = row as f64 * 2.0 * s;
            let top = coverage(m, xa, xb, ya, ya + s) >= ASCII_INK_COVERAGE;
            let bot = coverage(m, xa, xb, ya + s, ya + 2.0 * s) >= ASCII_INK_COVERAGE;
            line.push(match (top, bot) {
                (true, true) => '#',
                (true, false) => '"',
                (false, true) => '_',
                (false, false) => ' ',
            });
        }
        out.push(line);
    }
    out
}

/// 像素块内的墨覆盖率（越界部分按图像边缘截断）。
fn coverage(m: &Mask, x0: f64, x1: f64, y0: f64, y1: f64) -> f64 {
    let xa = x0 as u32;
    let xb = (x1.ceil() as u32).min(m.w);
    let ya = y0 as u32;
    let yb = (y1.ceil() as u32).min(m.h);
    if xa >= xb || ya >= yb {
        return 0.0;
    }
    let mut hit = 0u32;
    let mut total = 0u32;
    for y in ya..yb {
        for x in xa..xb {
            total += 1;
            if m.ink[(y * m.w + x) as usize] {
                hit += 1;
            }
        }
    }
    hit as f64 / total as f64
}

/// 字符画实际宽度（列数），用于布局分配。
pub fn art_width(art: &[String]) -> u16 {
    art.iter().map(|l| l.chars().count()).max().unwrap_or(0) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_fits_and_uses_braille() {
        let art = render(60, 30, false);
        assert!(!art.is_empty());
        for row in &art {
            assert!(row.chars().count() <= 60, "row too wide: {}", row.len());
            assert!(
                row.chars().all(|c| ('\u{2800}'..='\u{28FF}').contains(&c)),
                "非盲文字符: {row}"
            );
        }
        // 至少要画出点东西（不能全是空白盲文 U+2800）
        assert!(art.iter().any(|r| r.chars().any(|c| c != '\u{2800}')));
    }

    #[test]
    fn ascii_mode_is_pure_ascii() {
        let art = render(60, 30, true);
        assert!(!art.is_empty());
        for row in &art {
            assert!(row.is_ascii(), "非 ASCII 行: {row}");
        }
    }

    #[test]
    fn tiny_area_renders_nothing() {
        assert!(render(10, 5, false).is_empty());
        assert!(render(0, 0, true).is_empty());
    }

    #[test]
    fn render_caches_by_params() {
        let a1 = render(60, 30, false);
        let a2 = render(60, 30, false);
        assert_eq!(a1, a2, "同参数应命中缓存返回相同结果");
        let a3 = render(40, 20, false);
        assert_ne!(a1.len(), a3.len(), "换参数应重算出不同尺寸");
    }

    #[test]
    fn aspect_roughly_preserved() {
        // 原图接近方形 → 格子 1:2，列数 ≈ 2 × 行数（与半格块时代一致）
        let art = render(60, 30, false);
        let w = art_width(&art) as f64;
        let h = art.len() as f64;
        assert!((w / (2.0 * h) - 1.0).abs() < 0.4, "w={w} h={h}");
    }

    #[test]
    #[ignore]
    fn dump_braille() {
        for line in render(44, 20, false) {
            println!("{line}");
        }
    }
}
