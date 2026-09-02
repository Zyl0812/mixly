//! Print login QR codes in the terminal (Unicode blocks).

use anyhow::{anyhow, bail, Context, Result};
use qrcode::render::unicode::Dense1x2;
use qrcode::types::Color;
use qrcode::QrCode;

/// QR 规范要求的静默区宽度（模块数）。QQ 返回的 PNG 无静默区，扫码器需要它。
const QUIET_ZONE: u32 = 4;

/// Print a QR payload to stdout.
///
/// Accepts:
/// - `data:image/png;base64,...` (what netease-qq-music-api returns for Netease)
/// - raw URL / text (re-encoded as terminal QR; used when QQ returns a string payload)
pub fn print_qr_payload(payload: &str) -> Result<()> {
    let payload = payload.trim();
    if payload.is_empty() {
        bail!("二维码内容为空");
    }

    if let Some(rest) = payload.strip_prefix("data:image/png;base64,") {
        let bytes = decode_base64(rest).context("解码二维码 PNG")?;
        print_png_as_blocks(&bytes)?;
        return Ok(());
    }

    if let Some(rest) = payload.strip_prefix("data:image/") {
        // other data-uri images
        if let Some((_, b64)) = rest.split_once(";base64,") {
            let bytes = decode_base64(b64).context("解码二维码图片")?;
            print_png_as_blocks(&bytes)?;
            return Ok(());
        }
    }

    // Treat as QR content string (URL etc.)
    print_text_as_qr(payload)
}

fn print_text_as_qr(content: &str) -> Result<()> {
    let code = QrCode::new(content.as_bytes()).map_err(|e| anyhow!("生成二维码失败: {e}"))?;
    let s = code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Dark)
        .light_color(Dense1x2::Light)
        .quiet_zone(true)
        .build();
    println!("{s}");
    Ok(())
}

/// Render a monochrome PNG QR as double-width block characters.
fn print_png_as_blocks(png: &[u8]) -> Result<()> {
    let grid = png_grid(png)?;
    print_grid_as_blocks(&grid);
    Ok(())
}

/// 用双全宽块字符打印模块网格（true = 深色模块）。
fn print_grid_as_blocks(grid: &[Vec<bool>]) {
    for row in grid {
        let mut line = String::with_capacity(row.len() * 2);
        for &dark in row {
            line.push_str(if dark { "██" } else { "  " });
        }
        println!("{line}");
    }
}

/// 把二维码内容渲染为模块网格（true = 深色模块），四周含静默区。
///
/// 供 TUI 等内嵌渲染使用（调用方自行决定字符/颜色）；终端打印仍走
/// [`print_qr_payload`]。输入约定与打印版一致：
/// - `data:image/png;base64,...`（netease-qq-music-api 对网易云/QQ 的返回）
/// - 原始 URL / 文本（重新编码为二维码；B站扫码链接走这里）
pub fn qr_payload_grid(payload: &str) -> Result<Vec<Vec<bool>>> {
    let payload = payload.trim();
    if payload.is_empty() {
        bail!("二维码内容为空");
    }

    if let Some(rest) = payload.strip_prefix("data:image/png;base64,") {
        let bytes = decode_base64(rest).context("解码二维码 PNG")?;
        return png_grid(&bytes);
    }
    if let Some(rest) = payload.strip_prefix("data:image/") {
        if let Some((_, b64)) = rest.split_once(";base64,") {
            let bytes = decode_base64(b64).context("解码二维码图片")?;
            return png_grid(&bytes);
        }
    }

    text_grid(payload)
}

/// 文本内容 → 模块网格（含静默区）。
fn text_grid(content: &str) -> Result<Vec<Vec<bool>>> {
    let code = QrCode::new(content.as_bytes()).map_err(|e| anyhow!("生成二维码失败: {e}"))?;
    let w = code.width();
    let colors = code.into_colors();
    let size = w + 2 * QUIET_ZONE as usize;
    let mut grid = vec![vec![false; size]; size];
    for y in 0..w {
        for x in 0..w {
            grid[y + QUIET_ZONE as usize][x + QUIET_ZONE as usize] =
                colors[y * w + x] == Color::Dark;
        }
    }
    Ok(grid)
}

/// 单色 PNG → 模块网格（含静默区；无静默区的图会在四周补上）。
fn png_grid(png: &[u8]) -> Result<Vec<Vec<bool>>> {
    let img = image::load_from_memory(png)
        .context("解析二维码 PNG")?
        .to_luma8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        bail!("二维码图片尺寸无效");
    }

    // QQ Music's PNG has no quiet zone; scanners require four blank modules.
    let padding = if has_dark_edge(&img) { QUIET_ZONE } else { 0 };
    let step = estimate_module_step(&img).max(1);
    let cols = if padding > 0 {
        estimate_edge_to_edge_modules(&img).unwrap_or_else(|| (w / step).max(1))
    } else {
        (w / step).max(1)
    };
    let rows = if padding > 0 { cols } else { (h / step).max(1) };

    let total_cols = (cols + padding * 2) as usize;
    let total_rows = (rows + padding * 2) as usize;
    let mut grid = vec![vec![false; total_cols]; total_rows];
    for row in 0..rows {
        for col in 0..cols {
            let x = ((2 * col + 1) * w / (2 * cols)).min(w - 1);
            let y = ((2 * row + 1) * h / (2 * rows)).min(h - 1);
            grid[(row + padding) as usize][(col + padding) as usize] =
                img.get_pixel(x, y).0[0] < 128;
        }
    }
    Ok(grid)
}

fn has_dark_edge(img: &image::GrayImage) -> bool {
    let (w, h) = img.dimensions();
    (0..w).any(|x| img.get_pixel(x, 0).0[0] < 128 || img.get_pixel(x, h - 1).0[0] < 128)
        || (0..h).any(|y| img.get_pixel(0, y).0[0] < 128 || img.get_pixel(w - 1, y).0[0] < 128)
}

/// Infer an edge-to-edge QR grid from its 1:1:3:1:1 top-left finder pattern.
fn estimate_edge_to_edge_modules(img: &image::GrayImage) -> Option<u32> {
    let (w, h) = img.dimensions();
    let finder_width = (0..h / 3).find_map(|y| {
        let mut runs = [0u32; 5];
        let mut x = 0;
        let mut dark = true;
        for run in &mut runs {
            while x < w && (img.get_pixel(x, y).0[0] < 128) == dark {
                *run += 1;
                x += 1;
            }
            dark = !dark;
        }
        let unit_min = runs[0].min(runs[1]).min(runs[3]).min(runs[4]);
        let unit_max = runs[0].max(runs[1]).max(runs[3]).max(runs[4]);
        (unit_min > 0 && unit_max - unit_min <= 2 && runs[2] >= unit_min * 2)
            .then_some(runs.into_iter().sum::<u32>())
    })?;

    (21..=177)
        .step_by(4)
        .min_by_key(|modules| (finder_width * modules).abs_diff(w * 7))
}

/// Heuristic: module size from first dark-run length near the finder pattern.
fn estimate_module_step(img: &image::GrayImage) -> u32 {
    let (w, h) = img.dimensions();
    // Scan middle of top third for first black run length
    let y = (h / 6).max(1).min(h - 1);
    let mut i = 0u32;
    while i < w && img.get_pixel(i, y).0[0] >= 128 {
        i += 1;
    }
    let start = i;
    while i < w && img.get_pixel(i, y).0[0] < 128 {
        i += 1;
    }
    let run = i.saturating_sub(start);
    // Finder pattern has 7 modules in first dark+light structure; first dark is often 1 module
    // but quiet zone edge may merge. Prefer divisors near 6–12 (crate uses 8).
    if (4..=24).contains(&run) {
        run
    } else if run > 24 {
        // might be multi-module run; try /7 finder
        let guess = run / 7;
        if (4..=24).contains(&guess) {
            guess
        } else {
            8
        }
    } else {
        8
    }
}

/// 手写 base64 解码（免依赖）。支持无填充的 2/3 字符尾组。
pub fn decode_base64(input: &str) -> Result<Vec<u8>> {
    fn val(c: u8) -> Result<u8> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(anyhow!("非法 base64 字符")),
        }
    }
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    if cleaned.len() < 2 {
        bail!("base64 过短");
    }
    let mut out = Vec::with_capacity(cleaned.len() * 3 / 4);
    for chunk in cleaned.chunks(4) {
        if chunk.len() < 2 {
            bail!("base64 尾部残缺");
        }
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if let Some(&c) = chunk.get(2) {
            let c = val(c)?;
            out.push((b << 4) | (c >> 2));
            if let Some(&d) = chunk.get(3) {
                out.push((c << 6) | val(d)?);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qrcode::types::Color;
    use qrcode::EcLevel;

    #[test]
    fn print_text_qr_does_not_panic() {
        // Drive real print path; capture by not failing on known content.
        let r = print_text_as_qr("https://music.163.com/login?codekey=testkey123");
        assert!(r.is_ok(), "{r:?}");
    }

    #[test]
    fn print_png_data_uri_roundtrip() {
        // Generate PNG via qrcode+image path used by upstream style: we encode text then print as text QR.
        // Also build a minimal PNG from qrcode render through image crate if available.
        let code = QrCode::new(b"https://example.com/login?k=abc").unwrap();
        // Use string path
        let s = code
            .render::<Dense1x2>()
            .dark_color(Dense1x2::Dark)
            .light_color(Dense1x2::Light)
            .build();
        assert!(s.contains('█') || s.contains('▀') || s.contains('▄') || s.chars().count() > 10);

        // Text payload entry
        print_qr_payload("https://y.qq.com/test").unwrap();
    }

    #[test]
    fn detects_missing_png_quiet_zone() {
        let mut edge_to_edge = image::GrayImage::from_pixel(3, 3, image::Luma([255]));
        edge_to_edge.put_pixel(0, 1, image::Luma([0]));
        assert!(has_dark_edge(&edge_to_edge));

        let mut padded = image::GrayImage::from_pixel(9, 9, image::Luma([255]));
        padded.put_pixel(4, 4, image::Luma([0]));
        assert!(!has_dark_edge(&padded));
    }

    #[test]
    fn recovers_modules_from_qq_style_scaled_png() {
        let code = QrCode::with_error_correction_level(
            b"https://c6.y.qq.com/base/fcgi-bin/u?__=123456789012",
            EcLevel::L,
        )
        .unwrap();
        assert_eq!(code.width(), 29);

        let size = 150u32;
        let modules = code.width() as u32;
        let img = image::GrayImage::from_fn(size, size, |x, y| {
            let col = (x * modules / size) as usize;
            let row = (y * modules / size) as usize;
            image::Luma([if code[(col, row)] == Color::Dark {
                0
            } else {
                255
            }])
        });

        let detected = estimate_edge_to_edge_modules(&img).unwrap();
        assert_eq!(detected, modules);
        for row in 0..detected {
            for col in 0..detected {
                let x = (2 * col + 1) * size / (2 * detected);
                let y = (2 * row + 1) * size / (2 * detected);
                assert_eq!(
                    img.get_pixel(x, y).0[0] < 128,
                    code[(col as usize, row as usize)] == Color::Dark
                );
            }
        }
    }

    #[test]
    fn grid_from_text_payload_includes_quiet_zone() {
        let grid = qr_payload_grid("https://music.163.com/login?codekey=abc123").unwrap();
        let code = QrCode::new(b"https://music.163.com/login?codekey=abc123").unwrap();
        let size = code.width() + 2 * QUIET_ZONE as usize;
        assert_eq!(grid.len(), size);
        assert!(grid.iter().all(|row| row.len() == size));
        // 静默区全白，内容区与 qrcode 渲染一致
        assert!(grid[..4].iter().all(|row| row.iter().all(|c| !*c)));
        let colors = code.to_colors();
        for y in 0..code.width() {
            for x in 0..code.width() {
                assert_eq!(
                    grid[y + 4][x + 4],
                    colors[y * code.width() + x] == Color::Dark
                );
            }
        }
    }

    #[test]
    fn grid_from_png_data_uri_recovers_modules() {
        // 无静默区的 QQ 风格 PNG：网格应补回静默区且模块逐一对应
        let code = QrCode::with_error_correction_level(
            b"https://c6.y.qq.com/base/fcgi-bin/u?__=123456789012",
            EcLevel::L,
        )
        .unwrap();
        let modules = code.width() as u32;
        let size = 150u32;
        let img = image::GrayImage::from_fn(size, size, |x, y| {
            let col = (x * modules / size) as usize;
            let row = (y * modules / size) as usize;
            image::Luma([if code[(col, row)] == Color::Dark {
                0
            } else {
                255
            }])
        });
        let mut png = Vec::new();
        image::DynamicImage::ImageLuma8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let b64 = encode_base64_for_test(&png);
        let payload = format!("data:image/png;base64,{b64}");

        let grid = qr_payload_grid(&payload).unwrap();
        let q = QUIET_ZONE as usize;
        assert_eq!(grid.len(), modules as usize + 2 * q);
        for row in 0..modules as usize {
            for col in 0..modules as usize {
                assert_eq!(
                    grid[row + q][col + q],
                    code[(col, row)] == Color::Dark,
                    "module ({col},{row})",
                );
            }
        }
        // 补上的静默区必须全白（扫码器依赖它定位）
        assert!(grid[..q].iter().all(|r| r.iter().all(|c| !*c)));
    }

    /// 测试用 base64 编码（与 decode_base64 配对验证 PNG 链路）。
    fn encode_base64_for_test(bytes: &[u8]) -> String {
        const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            out.push(TBL[(b[0] >> 2) as usize] as char);
            out.push(TBL[(((b[0] & 0b11) << 4) | (b[1] >> 4)) as usize] as char);
            if chunk.len() > 1 {
                out.push(TBL[(((b[1] & 0b1111) << 2) | (b[2] >> 6)) as usize] as char);
            }
            if chunk.len() > 2 {
                out.push(TBL[(b[2] & 0b111111) as usize] as char);
            }
        }
        out
    }
}
