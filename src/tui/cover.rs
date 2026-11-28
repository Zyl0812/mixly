//! 播放页专辑封面：按 `Song.cover_url` 后台下载、解码、缓存，再渲染进 ratatui。
//!
//! 两种出图方式（ratatui 0.29 没有内建图片部件，都是在它之上自己做的）：
//! - **字符格**（默认）：每格一个 `▀`，前景色 = 上半像素、背景色 = 下半像素，
//!   任何支持真彩色的终端都能用，走 ratatui 正常的缓冲区 diff；
//! - **kitty 图形协议**：对应格子留空，帧画完后把原图直接发给终端（见
//!   [`CoverState::flush_graphics`]），只在检测到 kitty / ghostty 或配置强制时启用。
//!
//! 拿不到图（无 `cover_url`、下载/解码失败、区域太小、配置关闭）一律返回 `None`，
//! 调用方回落到内置 Logo。下载有大小与时间上限，全程不在输入循环里等。

use std::collections::VecDeque;
use std::io::{Cursor, Write};
use std::sync::Arc;
use std::time::Duration;

use image::imageops::FilterType;
use image::RgbImage;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use tokio::task::JoinHandle;
use tracing::debug;

use crate::config::ProxyDecision;

/// 封面响应体上限。三平台的缩略图都在几十到几百 KB，超过这个数的直接放弃。
const MAX_BYTES: usize = 4 * 1024 * 1024;
/// 整个请求（连接 + 读完响应体）的时间上限
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// 解码前允许的原图边长与内存上限，防止畸形/超大图把内存吃光
const MAX_SOURCE_DIM: u32 = 4096;
const MAX_DECODE_ALLOC: u64 = 64 * 1024 * 1024;
/// 缓存里每张图缩到这个边长以内（≤ 320×320×3 ≈ 300 KB）
const THUMB_DIM: u32 = 320;
/// 最多缓存多少张封面（先进先出，命中会续期）
const CACHE_CAP: usize = 8;
/// 记住多少个失败的地址，避免同一首歌反复重试
const FAILED_CAP: usize = 32;
/// 封面最多占多少列（与 Logo 一致：再宽只会挤掉歌词）
const MAX_COLS: u16 = 44;
/// 小于这个尺寸就不画封面，交回 Logo / 纯文本
const MIN_COLS: u16 = 16;
const MIN_ROWS: u16 = 6;
/// kitty 协议里本程序使用的图片编号（固定一张，换图先删后发）
const KITTY_IMAGE_ID: u32 = 0x6d78;
/// kitty 协议单个转义序列的负载上限（base64 字符数）
const KITTY_CHUNK: usize = 4096;

/// 封面出图方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverMode {
    /// 不下载、不显示封面，始终用内置 Logo
    Off,
    /// 半块字符格
    Blocks,
    /// kitty 图形协议（浮层盖在封面上时临时退回字符格）
    Kitty,
}

/// 按配置值与环境变量决定出图方式。`auto`（及任何未识别的值）只在确认是
/// kitty / ghostty 且不在 tmux / screen 里时用图形协议，其余一律字符格。
pub fn resolve_mode(setting: &str, env: impl Fn(&str) -> Option<String>) -> CoverMode {
    match setting.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "logo" | "false" => CoverMode::Off,
        "blocks" | "block" | "halfblocks" => CoverMode::Blocks,
        "kitty" => CoverMode::Kitty,
        _ => {
            if kitty_capable(env) {
                CoverMode::Kitty
            } else {
                CoverMode::Blocks
            }
        }
    }
}

fn kitty_capable(env: impl Fn(&str) -> Option<String>) -> bool {
    let has = |key: &str| env(key).is_some_and(|v| !v.is_empty());
    // 复用器会吞掉或错位图形序列
    if has("TMUX") || has("STY") {
        return false;
    }
    let term = env("TERM").unwrap_or_default().to_ascii_lowercase();
    let program = env("TERM_PROGRAM").unwrap_or_default().to_ascii_lowercase();
    has("KITTY_WINDOW_ID")
        || term.contains("kitty")
        || term.contains("ghostty")
        || program == "ghostty"
}

/// 封面下载用的 HTTP 客户端：与其余请求走同一个已解析的代理，另加更紧的超时。
pub fn build_client(proxy: &ProxyDecision) -> reqwest::Client {
    let builder = || {
        reqwest::Client::builder()
            .timeout(FETCH_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
    };
    let explicit = proxy
        .as_url()
        .and_then(|url| reqwest::Proxy::all(url).ok())
        .and_then(|p| builder().proxy(p).build().ok());
    // 直连，或代理地址不被 reqwest 接受：退回默认构造（仍会读启动时注入的 ALL_PROXY）
    explicit
        .or_else(|| builder().build().ok())
        .unwrap_or_default()
}

/// 给已知图床加缩略图参数，少下几百 KB。只接受 http/https，其它一律拒绝。
/// 已经带参数（`?` 或文件名里有 `@`）的地址原样返回。
pub fn thumb_url(url: &str) -> Option<String> {
    let url = url.trim();
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    let host = host.split(':').next().unwrap_or(host);
    if host.is_empty() {
        return None;
    }
    let file = url.rsplit('/').next().unwrap_or("");
    if url.contains('?') || file.contains('@') {
        return Some(url.to_string());
    }
    Some(if host.ends_with(".music.126.net") {
        format!("{url}?param={THUMB_DIM}y{THUMB_DIM}")
    } else if host.ends_with(".hdslb.com") {
        format!("{url}@480w_300h_1c.jpg")
    } else {
        url.to_string()
    })
}

/// 下载并解码一张封面，缩到 [`THUMB_DIM`] 以内。缩略图地址失败时用原地址再试一次。
pub async fn fetch(client: &reqwest::Client, url: &str) -> Result<RgbImage, String> {
    let thumb = thumb_url(url).ok_or_else(|| "不支持的封面地址".to_string())?;
    let bytes = match download(client, &thumb).await {
        Ok(b) => b,
        Err(e) if thumb != url.trim() => {
            debug!(error = %e, "cover thumbnail failed; retry original url");
            download(client, url.trim()).await?
        }
        Err(e) => return Err(e),
    };
    // 解码 + 缩放是 CPU 活，挪到阻塞线程池，不占异步运行时（音频中转也跑在上面）
    tokio::task::spawn_blocking(move || decode(&bytes))
        .await
        .map_err(|e| format!("解码任务失败: {e}"))?
}

async fn download(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("请求失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    if resp.content_length().is_some_and(|n| n > MAX_BYTES as u64) {
        return Err("封面文件过大".into());
    }
    // 不信任 Content-Length：边读边数，超限立刻停
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("读取失败: {e}"))? {
        if body.len() + chunk.len() > MAX_BYTES {
            return Err("封面文件过大".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// 解码（png / jpeg / webp）并缩到缓存尺寸。带尺寸与内存上限。
pub fn decode(bytes: &[u8]) -> Result<RgbImage, String> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("识别格式失败: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_DIM);
    limits.max_image_height = Some(MAX_SOURCE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| format!("解码失败: {e}"))?;
    if img.width() == 0 || img.height() == 0 {
        return Err("空图片".into());
    }
    let img = if img.width() > THUMB_DIM || img.height() > THUMB_DIM {
        img.thumbnail(THUMB_DIM, THUMB_DIM)
    } else {
        img
    };
    Ok(img.to_rgb8())
}

/// 图片在终端里占多少格（列, 行）。终端格宽高约 1:2，所以一格 = 宽 1 × 高 2 个
/// 正方形像素；按比例缩进 `max_w × max_h` 格内。放不下像样的尺寸返回 `None`。
pub fn fit_cells(img_w: u32, img_h: u32, max_w: u16, max_h: u16) -> Option<(u16, u16)> {
    let max_w = max_w.min(MAX_COLS);
    if img_w == 0 || img_h == 0 || max_w < MIN_COLS || max_h < MIN_ROWS {
        return None;
    }
    let scale = (max_w as f64 / img_w as f64).min(2.0 * max_h as f64 / img_h as f64);
    let cols = ((img_w as f64 * scale).round() as u16).min(max_w);
    let rows = ((img_h as f64 * scale / 2.0).round() as u16).min(max_h);
    (cols >= MIN_COLS && rows >= MIN_ROWS).then_some((cols, rows))
}

/// 半块字符格：`cols × rows` 格，每格上下两个像素。
fn block_lines(img: &RgbImage, cols: u16, rows: u16) -> Vec<Line<'static>> {
    let small = image::imageops::resize(img, cols as u32, rows as u32 * 2, FilterType::Triangle);
    let rgb = |x: u32, y: u32| {
        let p = small.get_pixel(x, y).0;
        Color::Rgb(p[0], p[1], p[2])
    };
    (0..rows as u32)
        .map(|r| {
            Line::from(
                (0..cols as u32)
                    .map(|c| {
                        Span::styled(
                            "▀",
                            Style::default().fg(rgb(c, r * 2)).bg(rgb(c, r * 2 + 1)),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

/// 后台下载任务的回传。
pub struct CoverReply {
    pub generation: u64,
    pub url: String,
    pub image: Result<RgbImage, String>,
}

/// 一帧里可直接渲染的封面。
#[derive(Clone)]
pub struct CoverArt {
    pub lines: Vec<Line<'static>>,
    pub width: u16,
    /// true = 这些行只是占位空白，真正的图由图形协议画（调用方要登记 [`CoverState::set_slot`]）
    pub graphics: bool,
}

struct Pending {
    generation: u64,
    url: String,
    task: Option<JoinHandle<()>>,
}

/// 渲染缓存的键：(地址, 可用列, 可用行, 是否图形协议)
type ArtKey = (String, u16, u16, bool);

pub struct CoverState {
    pub mode: CoverMode,
    generation: u64,
    /// 当前想显示的封面地址（当前曲目的 cover_url）
    wanted: Option<String>,
    pending: Option<Pending>,
    cache: VecDeque<(String, Arc<RgbImage>)>,
    failed: VecDeque<String>,
    art: Option<(ArtKey, CoverArt)>,
    /// 本帧希望由图形协议出图的位置（渲染时登记，帧后 flush 取走）
    slot: Option<(String, Rect)>,
    /// 终端上实际已经放着的图
    placed: Option<(String, Rect)>,
}

impl CoverState {
    pub fn new(mode: CoverMode) -> Self {
        Self {
            mode,
            generation: 0,
            wanted: None,
            pending: None,
            cache: VecDeque::new(),
            failed: VecDeque::new(),
            art: None,
            slot: None,
            placed: None,
        }
    }

    /// 告知当前曲目的封面地址。需要发起下载时返回 `(代际, 地址)`，调用方起任务后用
    /// [`Self::set_pending_task`] 登记句柄。换了地址会作废上一张还没下完的图。
    pub fn want(&mut self, url: Option<&str>) -> Option<(u64, String)> {
        if self.mode == CoverMode::Off || self.wanted.as_deref() == url {
            return None;
        }
        self.wanted = url.map(str::to_string);
        self.cancel_pending();
        let url = url?;
        if let Some(pos) = self.cache.iter().position(|(u, _)| u == url) {
            // 命中缓存：续期（挪到队尾，最后被淘汰）
            if let Some(hit) = self.cache.remove(pos) {
                self.cache.push_back(hit);
            }
            return None;
        }
        if self.failed.iter().any(|u| u == url) {
            return None;
        }
        self.generation += 1;
        self.pending = Some(Pending {
            generation: self.generation,
            url: url.to_string(),
            task: None,
        });
        Some((self.generation, url.to_string()))
    }

    pub fn set_pending_task(&mut self, task: JoinHandle<()>) {
        match self.pending.as_mut() {
            Some(p) => p.task = Some(task),
            None => task.abort(),
        }
    }

    /// 作废进行中的下载（换歌 / 退出时）。之后它的回复即使到达也会被 [`Self::accept`] 丢弃。
    pub fn cancel_pending(&mut self) {
        if let Some(p) = self.pending.take() {
            if let Some(task) = p.task {
                task.abort();
            }
        }
    }

    pub fn loading(&self) -> bool {
        self.pending.is_some()
    }

    /// 回收下载结果。代际或地址对不上（迟到的旧回复）返回 false 并丢弃。
    pub fn accept(&mut self, reply: CoverReply) -> bool {
        match &self.pending {
            Some(p) if p.generation == reply.generation && p.url == reply.url => {}
            _ => return false,
        }
        self.pending = None;
        match reply.image {
            Ok(img) => {
                self.cache.push_back((reply.url, Arc::new(img)));
                while self.cache.len() > CACHE_CAP {
                    self.cache.pop_front();
                }
            }
            Err(e) => {
                debug!(error = %e, "cover fetch failed; fall back to logo");
                self.failed.push_back(reply.url);
                while self.failed.len() > FAILED_CAP {
                    self.failed.pop_front();
                }
            }
        }
        true
    }

    fn image(&self, url: &str) -> Option<&Arc<RgbImage>> {
        self.cache.iter().find(|(u, _)| u == url).map(|(_, i)| i)
    }

    pub fn cached_len(&self) -> usize {
        self.cache.len()
    }

    /// 取 `url` 这张封面在 `max_w × max_h` 格内的渲染结果。图是按地址查的，
    /// 所以别的歌的图永远不会被画到这首歌上。没有图 / 放不下返回 `None`。
    pub fn art(
        &mut self,
        url: Option<&str>,
        max_w: u16,
        max_h: u16,
        allow_graphics: bool,
    ) -> Option<CoverArt> {
        if self.mode == CoverMode::Off {
            return None;
        }
        let url = url?;
        let graphics = self.mode == CoverMode::Kitty && allow_graphics;
        let key: ArtKey = (url.to_string(), max_w, max_h, graphics);
        if let Some((k, art)) = &self.art {
            if *k == key {
                return Some(art.clone());
            }
        }
        let img = self.image(url)?;
        let (cols, rows) = fit_cells(img.width(), img.height(), max_w, max_h)?;
        let lines = if graphics {
            (0..rows)
                .map(|_| Line::raw(" ".repeat(cols as usize)))
                .collect()
        } else {
            block_lines(img, cols, rows)
        };
        let art = CoverArt {
            lines,
            width: cols,
            graphics,
        };
        self.art = Some((key, art.clone()));
        Some(art)
    }

    /// 每帧开始：清掉上一帧登记的图形位置。
    pub fn begin_frame(&mut self) {
        self.slot = None;
    }

    /// 渲染层登记：本帧 `rect` 这块格子要由图形协议画 `url` 的图。
    pub fn set_slot(&mut self, url: &str, rect: Rect) {
        self.slot = Some((url.to_string(), rect));
    }

    /// 终端被整屏清过（resize / 重获焦点后的重绘）：之前放的图已经没了，下一帧重发。
    pub fn invalidate_graphics(&mut self) {
        self.placed = None;
    }

    /// 帧画完后调用：把图形协议的图同步到本帧登记的位置。位置和图都没变就什么也不发，
    /// 所以稳定画面下每帧零额外输出。
    pub fn flush_graphics(&mut self, out: &mut impl Write) -> std::io::Result<()> {
        let want = self.slot.take();
        if want == self.placed {
            return Ok(());
        }
        if self.placed.is_some() {
            out.write_all(kitty_delete().as_bytes())?;
        }
        let mut placed = None;
        if let Some((url, rect)) = want {
            if let Some(img) = self.image(&url) {
                // 存/取光标包住，不干扰 ratatui 自己的光标定位
                write!(out, "\x1b7\x1b[{};{}H", rect.y + 1, rect.x + 1)?;
                out.write_all(kitty_transmit(img, rect.width, rect.height).as_bytes())?;
                out.write_all(b"\x1b8")?;
                placed = Some((url, rect));
            }
        }
        self.placed = placed;
        out.flush()
    }

    /// 退出 TUI 前：删掉终端上的图。
    pub fn clear_graphics(&mut self, out: &mut impl Write) -> std::io::Result<()> {
        self.slot = None;
        if self.placed.take().is_some() {
            out.write_all(kitty_delete().as_bytes())?;
            out.flush()?;
        }
        Ok(())
    }
}

fn kitty_delete() -> String {
    format!("\x1b_Ga=d,d=I,i={KITTY_IMAGE_ID},q=2\x1b\\")
}

/// kitty 图形协议：传输 RGB 原始像素并立即显示在光标处，缩放进 `cols × rows` 格。
/// `q=2` 不要终端回应答（应答会混进键盘输入），`C=1` 不移动光标。
fn kitty_transmit(img: &RgbImage, cols: u16, rows: u16) -> String {
    let data = base64(img.as_raw());
    let mut out = String::with_capacity(data.len() + data.len() / KITTY_CHUNK * 16 + 96);
    let total = data.len().div_ceil(KITTY_CHUNK).max(1);
    for (i, chunk) in data.as_bytes().chunks(KITTY_CHUNK).enumerate() {
        let more = u8::from(i + 1 < total);
        if i == 0 {
            out.push_str(&format!(
                "\x1b_Ga=T,f=24,s={},v={},c={cols},r={rows},i={KITTY_IMAGE_ID},q=2,C=1,m={more};",
                img.width(),
                img.height(),
            ));
        } else {
            out.push_str(&format!("\x1b_Gm={more};"));
        }
        // base64 输出全是 ASCII，按字节切块不会切坏字符
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push_str("\x1b\\");
    }
    out
}

/// 标准 base64（带 `=` 填充）。只有 kitty 传图用，不值得为它引一个依赖。
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, rgb: [u8; 3]) -> RgbImage {
        RgbImage::from_pixel(w, h, image::Rgb(rgb))
    }

    fn png_bytes(img: &RgbImage) -> Vec<u8> {
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img.clone())
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    /// 走完整流程把一张图放进缓存。
    fn load(state: &mut CoverState, url: &str, img: RgbImage) {
        let (generation, u) = state.want(Some(url)).expect("应发起下载");
        assert!(state.accept(CoverReply {
            generation,
            url: u,
            image: Ok(img),
        }));
    }

    #[test]
    fn mode_follows_setting_then_environment() {
        assert_eq!(resolve_mode("off", no_env), CoverMode::Off);
        assert_eq!(resolve_mode("blocks", no_env), CoverMode::Blocks);
        assert_eq!(resolve_mode("kitty", no_env), CoverMode::Kitty);
        // auto：普通终端（含 Windows Terminal）走字符格
        assert_eq!(resolve_mode("auto", no_env), CoverMode::Blocks);
        assert_eq!(resolve_mode("乱写的值", no_env), CoverMode::Blocks);
        let kitty = |k: &str| (k == "KITTY_WINDOW_ID").then(|| "1".to_string());
        assert_eq!(resolve_mode("auto", kitty), CoverMode::Kitty);
        let ghostty = |k: &str| (k == "TERM").then(|| "xterm-ghostty".to_string());
        assert_eq!(resolve_mode("auto", ghostty), CoverMode::Kitty);
        // tmux 里即使外层是 kitty 也不用图形协议
        let in_tmux = |k: &str| match k {
            "KITTY_WINDOW_ID" | "TMUX" => Some("x".to_string()),
            _ => None,
        };
        assert_eq!(resolve_mode("auto", in_tmux), CoverMode::Blocks);
    }

    #[test]
    fn thumb_url_only_accepts_http_and_sizes_known_hosts() {
        assert_eq!(
            thumb_url("https://p1.music.126.net/abc/1.jpg").as_deref(),
            Some("https://p1.music.126.net/abc/1.jpg?param=320y320")
        );
        assert_eq!(
            thumb_url("http://i0.hdslb.com/bfs/archive/a.jpg").as_deref(),
            Some("http://i0.hdslb.com/bfs/archive/a.jpg@480w_300h_1c.jpg")
        );
        // 已带参数的不再叠加；其它图床原样
        let sized = "https://p1.music.126.net/abc/1.jpg?param=90y90";
        assert_eq!(thumb_url(sized).as_deref(), Some(sized));
        let qq = "https://y.gtimg.cn/music/photo_new/T002R300x300M000abc.jpg";
        assert_eq!(thumb_url(qq).as_deref(), Some(qq));
        // 本地路径、file://、空主机都拒绝
        assert_eq!(thumb_url("C:\\music\\cover.jpg"), None);
        assert_eq!(thumb_url("file:///etc/passwd"), None);
        assert_eq!(thumb_url("https://"), None);
    }

    #[test]
    fn decode_shrinks_large_images_and_rejects_garbage() {
        let big = solid(1200, 600, [10, 200, 30]);
        let img = decode(&png_bytes(&big)).unwrap();
        assert_eq!((img.width(), img.height()), (320, 160));
        assert_eq!(img.get_pixel(5, 5).0, [10, 200, 30]);
        // 小图不放大
        let small = decode(&png_bytes(&solid(40, 40, [1, 2, 3]))).unwrap();
        assert_eq!((small.width(), small.height()), (40, 40));
        assert!(decode(b"not an image").is_err());
        assert!(decode(&[]).is_err());
    }

    /// jpeg / webp 是三平台封面的实际格式：确认对应解码特性真的编进来了。
    #[test]
    fn jpeg_and_webp_decoders_are_enabled() {
        for fmt in [image::ImageFormat::Jpeg, image::ImageFormat::WebP] {
            assert!(fmt.reading_enabled(), "{fmt:?} 解码未启用");
        }
    }

    #[test]
    fn fit_cells_keeps_aspect_and_refuses_tiny_areas() {
        // 方图：列 = 2 × 行
        assert_eq!(fit_cells(320, 320, 60, 20), Some((40, 20)));
        // 列数封顶 44
        assert_eq!(fit_cells(320, 320, 200, 60), Some((44, 22)));
        // 16:10 的 B 站封面
        assert_eq!(fit_cells(480, 300, 44, 30), Some((44, 14)));
        // 区域太小 → None，调用方回落 Logo / 文本
        assert_eq!(fit_cells(320, 320, 12, 20), None);
        assert_eq!(fit_cells(320, 320, 60, 4), None);
        assert_eq!(fit_cells(0, 320, 60, 20), None);
        // 极扁的图在可用区域里凑不出最少行数
        assert_eq!(fit_cells(3200, 100, 44, 20), None);
    }

    #[test]
    fn blocks_use_top_pixel_as_fg_and_bottom_as_bg() {
        // 上半红、下半蓝的图渲染成 1 行：前景红、背景蓝
        let mut img = solid(16, 2, [255, 0, 0]);
        for x in 0..16 {
            img.put_pixel(x, 1, image::Rgb([0, 0, 255]));
        }
        let lines = block_lines(&img, 16, 1);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].spans.len(), 16);
        let style = lines[0].spans[3].style;
        assert_eq!(style.fg, Some(Color::Rgb(255, 0, 0)));
        assert_eq!(style.bg, Some(Color::Rgb(0, 0, 255)));
        assert_eq!(lines[0].spans[3].content, "▀");
    }

    /// 封面回退：没地址、没下完、下载失败、区域太小、配置关闭都返回 None（→ Logo）。
    #[test]
    fn art_is_none_until_the_image_is_ready_and_big_enough() {
        let mut state = CoverState::new(CoverMode::Blocks);
        assert!(state.art(None, 60, 20, true).is_none(), "无封面地址");

        let (generation, url) = state.want(Some("https://x/a.jpg")).unwrap();
        assert!(state.loading());
        assert!(state.art(Some(&url), 60, 20, true).is_none(), "还在下载");

        // 下载失败：记入失败表，不再重试，也不出图
        assert!(state.accept(CoverReply {
            generation,
            url: url.clone(),
            image: Err("HTTP 404".into()),
        }));
        assert!(state.art(Some(&url), 60, 20, true).is_none());
        state.want(None);
        assert!(state.want(Some(&url)).is_none(), "失败过的地址不重复下载");

        // 成功后出图；区域太小仍然回退
        load(&mut state, "https://x/b.jpg", solid(64, 64, [9, 9, 9]));
        let art = state.art(Some("https://x/b.jpg"), 60, 20, true).unwrap();
        assert_eq!((art.width, art.lines.len()), (40, 20));
        assert!(!art.graphics);
        assert!(state.art(Some("https://x/b.jpg"), 10, 20, true).is_none());

        // 配置关闭：既不下载也不出图
        let mut off = CoverState::new(CoverMode::Off);
        assert!(off.want(Some("https://x/b.jpg")).is_none());
        assert!(off.art(Some("https://x/b.jpg"), 60, 20, true).is_none());
    }

    /// 防迟到串图：切到 B 之后 A 的回复才到——必须丢弃，B 的位置不能出现 A 的图。
    #[test]
    fn late_reply_for_previous_song_is_dropped() {
        let mut state = CoverState::new(CoverMode::Blocks);
        let (gen_a, url_a) = state.want(Some("https://x/a.jpg")).unwrap();
        let (gen_b, url_b) = state.want(Some("https://x/b.jpg")).unwrap();
        assert_ne!(gen_a, gen_b);

        assert!(!state.accept(CoverReply {
            generation: gen_a,
            url: url_a.clone(),
            image: Ok(solid(64, 64, [255, 0, 0])),
        }));
        assert_eq!(state.cached_len(), 0);
        assert!(state.art(Some(&url_b), 60, 20, true).is_none());

        // 代际对但地址不对的回复同样不收
        assert!(!state.accept(CoverReply {
            generation: gen_b,
            url: url_a,
            image: Ok(solid(64, 64, [255, 0, 0])),
        }));
        assert!(state.accept(CoverReply {
            generation: gen_b,
            url: url_b.clone(),
            image: Ok(solid(64, 64, [0, 255, 0])),
        }));
        let art = state.art(Some(&url_b), 60, 20, true).unwrap();
        assert_eq!(art.lines[0].spans[0].style.fg, Some(Color::Rgb(0, 255, 0)));
    }

    #[test]
    fn cache_is_bounded_and_hits_do_not_refetch() {
        let mut state = CoverState::new(CoverMode::Blocks);
        for i in 0..CACHE_CAP + 3 {
            load(
                &mut state,
                &format!("https://x/{i}.jpg"),
                solid(8, 8, [0; 3]),
            );
        }
        assert_eq!(state.cached_len(), CACHE_CAP);
        // 最早的几张被淘汰，需要重新下载；最近的直接命中
        assert!(state.want(Some("https://x/0.jpg")).is_some());
        state.cancel_pending();
        let recent = format!("https://x/{}.jpg", CACHE_CAP + 2);
        assert!(state.want(Some(&recent)).is_none());
        assert!(!state.loading());
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (input, expect) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), expect);
        }
    }

    /// kitty 模式：格子留空，帧后只在图或位置变化时发序列；浮层打开时退回字符格。
    #[test]
    fn kitty_graphics_are_sent_once_and_deleted_when_slot_goes_away() {
        let mut state = CoverState::new(CoverMode::Kitty);
        let url = "https://x/a.jpg";
        load(&mut state, url, solid(64, 64, [1, 2, 3]));

        let art = state.art(Some(url), 60, 20, true).unwrap();
        assert!(art.graphics);
        assert!(art.lines.iter().all(|l| l.width() == 40));
        let blocks = state.art(Some(url), 60, 20, false).unwrap();
        assert!(!blocks.graphics, "不允许图形时退回字符格");

        let rect = Rect::new(5, 3, 40, 20);
        let mut out: Vec<u8> = Vec::new();
        state.begin_frame();
        state.set_slot(url, rect);
        state.flush_graphics(&mut out).unwrap();
        let text = String::from_utf8(out.clone()).unwrap();
        assert!(text.contains("\x1b[4;6H"), "应先定位到格子左上角: {text:?}");
        assert!(text.contains("a=T,f=24,s=64,v=64,c=40,r=20"), "{text:?}");
        assert!(text.contains("q=2"), "必须关掉终端应答");
        // 64×64×3 字节 → 16384 个 base64 字符 → 4 块，最后一块 m=0
        assert_eq!(text.matches("\x1b_G").count(), 4);
        assert!(text.contains("\x1b_Gm=0;"));

        // 下一帧位置没变：一个字节都不发
        out.clear();
        state.begin_frame();
        state.set_slot(url, rect);
        state.flush_graphics(&mut out).unwrap();
        assert!(out.is_empty());

        // 这一帧没登记（离开播放页 / 浮层盖住）：发删除
        state.begin_frame();
        state.flush_graphics(&mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), kitty_delete());
    }
}
