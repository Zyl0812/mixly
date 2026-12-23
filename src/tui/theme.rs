//! Organic 配色映射到终端（真彩色）。终端不支持 24bit 时会自动降级到最近的 256 色。
//!
//! 主题可通过 `config_dir/theme/<name>.theme.toml` 自定义，`settings.json`
//! 的 `theme` 字段指定主题名。主题文件只需覆盖想改的颜色，缺省回落到
//! 内置 organic 配色。未调用 [`init`] 时（如单元测试）一律使用内置默认。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use serde::Deserialize;

use super::motion::lerp_color;

/// 一套主题的完整调色板。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeColors {
    pub bg: Color,
    pub surface: Color,
    pub raised: Color,
    pub text: Color,
    pub dim: Color,
    pub faint: Color,
    pub line: Color,
    pub accent: Color,
    pub accent_deep: Color,
    pub accent_soft: Color,
    pub accent_tag: Color,
    pub sage: Color,
    pub sage_deep: Color,
    pub tag_bg: Color,
}

impl Default for ThemeColors {
    /// 内置 organic 主题（暖纸色底 + 墨蓝/赭橙点缀）。
    fn default() -> Self {
        Self {
            bg: Color::Rgb(0xf5, 0xea, 0xd8),          // --color-bg
            surface: Color::Rgb(0xeb, 0xdd, 0xc5),     // --color-surface
            raised: Color::Rgb(0xf9, 0xf4, 0xed),      // --color-neutral-100
            text: Color::Rgb(0x20, 0x1e, 0x1d),        // --color-text
            dim: Color::Rgb(0x64, 0x5c, 0x50),         // --color-neutral-700
            faint: Color::Rgb(0xa1, 0x97, 0x86),       // --color-neutral-500
            line: Color::Rgb(0xdc, 0xd3, 0xc4),        // --color-neutral-300
            accent: Color::Rgb(0xc6, 0x71, 0x39),      // --color-accent
            accent_deep: Color::Rgb(0x8c, 0x49, 0x1a), // --color-accent-700
            accent_soft: Color::Rgb(0xff, 0xe1, 0xd0), // --color-accent-200
            accent_tag: Color::Rgb(0xf6, 0xa0, 0x6b),  // --color-accent-400
            sage: Color::Rgb(0x8f, 0xa0, 0x73),        // --color-accent-2-500
            sage_deep: Color::Rgb(0x56, 0x63, 0x3f),   // --color-accent-2-700
            tag_bg: Color::Rgb(0xee, 0xe7, 0xdb),      // --color-neutral-200
        }
    }
}

static THEME: OnceLock<ThemeColors> = OnceLock::new();

/// 启动时注入主题；重复调用只生效第一次（TUI 主题全程只读）。
pub fn init(colors: ThemeColors) {
    let _ = THEME.set(colors);
}

fn cur() -> &'static ThemeColors {
    THEME.get_or_init(ThemeColors::default)
}

/// 主题文件名：<name>.theme.toml
pub fn theme_file(theme_dir: &Path, name: &str) -> PathBuf {
    theme_dir.join(format!("{name}.theme.toml"))
}

/// 加载主题：文件不存在或字段非法时回落到内置 organic 对应值。
pub fn load(theme_dir: &Path, name: &str) -> ThemeColors {
    write_template_if_missing(theme_dir);

    let path = theme_file(theme_dir, name);
    if !path.exists() {
        if name != "organic" {
            tracing::warn!(theme = name, path = %path.display(), "主题文件不存在，使用内置 organic");
        }
        return ThemeColors::default();
    }

    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "主题文件读取失败，使用内置 organic");
            return ThemeColors::default();
        }
    };
    let file: ThemeFile = match toml::from_str(&text) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "主题文件解析失败，使用内置 organic");
            return ThemeColors::default();
        }
    };

    let mut colors = ThemeColors::default();
    let c = &file.colors;
    apply(&mut colors.bg, c.bg.as_deref(), "bg");
    apply(&mut colors.surface, c.surface.as_deref(), "surface");
    apply(&mut colors.raised, c.raised.as_deref(), "raised");
    apply(&mut colors.text, c.text.as_deref(), "text");
    apply(&mut colors.dim, c.dim.as_deref(), "dim");
    apply(&mut colors.faint, c.faint.as_deref(), "faint");
    apply(&mut colors.line, c.line.as_deref(), "line");
    apply(&mut colors.accent, c.accent.as_deref(), "accent");
    apply(
        &mut colors.accent_deep,
        c.accent_deep.as_deref(),
        "accent_deep",
    );
    apply(
        &mut colors.accent_soft,
        c.accent_soft.as_deref(),
        "accent_soft",
    );
    apply(
        &mut colors.accent_tag,
        c.accent_tag.as_deref(),
        "accent_tag",
    );
    apply(&mut colors.sage, c.sage.as_deref(), "sage");
    apply(&mut colors.sage_deep, c.sage_deep.as_deref(), "sage_deep");
    apply(&mut colors.tag_bg, c.tag_bg.as_deref(), "tag_bg");
    colors
}

/// 主题文件的全部字段都是可选的：只覆盖想改的颜色。
#[derive(Debug, Default, Deserialize)]
struct ThemeFile {
    #[serde(default)]
    colors: ThemeFileColors,
}

#[derive(Debug, Default, Deserialize)]
struct ThemeFileColors {
    bg: Option<String>,
    surface: Option<String>,
    raised: Option<String>,
    text: Option<String>,
    dim: Option<String>,
    faint: Option<String>,
    line: Option<String>,
    accent: Option<String>,
    accent_deep: Option<String>,
    accent_soft: Option<String>,
    accent_tag: Option<String>,
    sage: Option<String>,
    sage_deep: Option<String>,
    tag_bg: Option<String>,
}

fn apply(slot: &mut Color, value: Option<&str>, field: &str) {
    let Some(v) = value else { return };
    match parse_color(v) {
        Some(c) => *slot = c,
        None => tracing::warn!(field, value = v, "主题颜色值非法，应为 #rrggbb，已忽略"),
    }
}

/// 解析 `#rrggbb` / `rrggbb`（大小写不敏感）。
fn parse_color(s: &str) -> Option<Color> {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color::Rgb(r, g, b))
}

/// 首次运行写出 organic 模板，方便用户复制修改。
fn write_template_if_missing(theme_dir: &Path) {
    let path = theme_file(theme_dir, "organic");
    if path.exists() {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(theme_dir) {
        tracing::warn!(error = %e, "创建主题目录失败");
        return;
    }
    if let Err(e) = std::fs::write(&path, ORGANIC_TEMPLATE) {
        tracing::warn!(path = %path.display(), error = %e, "写出主题模板失败");
    }
}

const ORGANIC_TEMPLATE: &str = r##"# mixly TUI 主题。settings.json 里 "theme": "organic" 指向本文件
# （theme/organic.theme.toml）。复制为 theme/my.theme.toml 并改 settings.json
# 的 theme 为 "my" 即可启用自己的主题；只需覆盖想改的颜色，其余回落到
# 下方默认值。颜色格式：#rrggbb。

[colors]
bg          = "#f5ead8" # 主背景
surface     = "#ebddc5" # 播放条底色
raised      = "#f9f4ed" # 顶栏/底栏浅色带
text        = "#201e1d" # 主文字
dim         = "#645c50" # 次要文字
faint       = "#a19786" # 弱提示文字
line        = "#dcd3c4" # 分隔线/滚动槽
accent      = "#c67139" # 主强调色
accent_deep = "#8c491a" # 深强调（标题/按钮）
accent_soft = "#ffe1d0" # 列表选中行底色
accent_tag  = "#f6a06b" # 选中行平台标签底色
sage        = "#8fa073" # 成功/已登录指示
sage_deep   = "#56633f" # 深绿（设置项标记）
tag_bg      = "#eee7db" # 平台标签底色
"##;

// 颜色常量（大写函数名保持旧调用习惯，值为运行时主题）
#[allow(non_snake_case)]
pub fn BG() -> Color {
    cur().bg
}
#[allow(non_snake_case)]
pub fn SURFACE() -> Color {
    cur().surface
}
#[allow(non_snake_case)]
pub fn RAISED() -> Color {
    cur().raised
}
#[allow(non_snake_case)]
pub fn TEXT() -> Color {
    cur().text
}
#[allow(non_snake_case)]
pub fn DIM() -> Color {
    cur().dim
}
#[allow(non_snake_case)]
pub fn FAINT() -> Color {
    cur().faint
}
#[allow(non_snake_case)]
pub fn LINE() -> Color {
    cur().line
}
#[allow(non_snake_case)]
pub fn ACCENT() -> Color {
    cur().accent
}
#[allow(non_snake_case)]
pub fn ACCENT_DEEP() -> Color {
    cur().accent_deep
}
#[allow(non_snake_case)]
pub fn ACCENT_SOFT() -> Color {
    cur().accent_soft
}
#[allow(non_snake_case)]
pub fn ACCENT_TAG() -> Color {
    cur().accent_tag
}
#[allow(non_snake_case)]
pub fn SAGE() -> Color {
    cur().sage
}
#[allow(non_snake_case)]
pub fn SAGE_DEEP() -> Color {
    cur().sage_deep
}
#[allow(non_snake_case)]
pub fn TAG_BG() -> Color {
    cur().tag_bg
}

pub fn base() -> Style {
    Style::default().bg(cur().bg).fg(cur().text)
}
pub fn dim() -> Style {
    Style::default().fg(cur().dim)
}
pub fn faint() -> Style {
    Style::default().fg(cur().faint)
}
pub fn accent() -> Style {
    Style::default().fg(cur().accent_deep)
}
pub fn bold_accent() -> Style {
    Style::default()
        .fg(cur().accent_deep)
        .add_modifier(Modifier::BOLD)
}
pub fn line() -> Style {
    Style::default().fg(cur().line)
}
/// 顶栏 / 底栏的浅色带
pub fn strip() -> Style {
    Style::default().bg(cur().raised).fg(cur().dim)
}
/// 播放条底色
pub fn player_strip() -> Style {
    Style::default().bg(cur().surface).fg(cur().text)
}
/// 列表选中行
pub fn selected() -> Style {
    Style::default().bg(cur().accent_soft).fg(cur().text)
}

/// 浮层阴影里的一格该变成什么颜色：在原色上压暗一档，底下的字仍隐约可见。
pub fn shaded(color: Color) -> Color {
    shade_with(cur(), color)
}

/// 浅色主题往正文色（深暖棕）靠，得到同色系的暖灰而不是黑块；深色主题的正文是亮色，
/// 往它靠会变成发光，所以改往黑色靠，并且压得重一些才看得出来。
fn shade_with(theme: &ThemeColors, color: Color) -> Color {
    if luma(theme.text) < luma(theme.bg) {
        lerp_color(color, theme.text, 0.2)
    } else {
        lerp_color(color, Color::Rgb(0, 0, 0), 0.45)
    }
}

/// 感知亮度（0–255）。主题色都是 RGB；万一不是就当最暗。
fn luma(color: Color) -> u32 {
    match color {
        Color::Rgb(r, g, b) => (299 * r as u32 + 587 * g as u32 + 114 * b as u32) / 1000,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 阴影跟着主题走：深浅主题都是变暗，且浅色主题下离纯黑很远。
    #[test]
    fn shade_darkens_on_both_light_and_dark_themes() {
        let light = ThemeColors::default();
        let shadow = shade_with(&light, light.bg);
        assert!(luma(shadow) < luma(light.bg));
        assert!(luma(shadow) > 150, "浅色主题的阴影不能是黑块: {shadow:?}");

        let dark = ThemeColors {
            bg: Color::Rgb(0x1e, 0x1e, 0x2e),
            text: Color::Rgb(0xcd, 0xd6, 0xf4),
            ..ThemeColors::default()
        };
        assert!(luma(shade_with(&dark, dark.bg)) < luma(dark.bg));
        // 非 RGB 色不硬改
        assert_eq!(shade_with(&light, Color::Reset), Color::Reset);
    }

    #[test]
    fn parse_hex_colors() {
        assert_eq!(parse_color("#c67139"), Some(Color::Rgb(0xc6, 0x71, 0x39)));
        assert_eq!(parse_color("F5EAD8"), Some(Color::Rgb(0xf5, 0xea, 0xd8)));
        assert_eq!(parse_color(" #fff "), None); // 短格式不支持
        assert_eq!(parse_color("#zzz000"), None);
        assert_eq!(parse_color(""), None);
    }

    #[test]
    fn partial_override_falls_back_to_organic() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("dark.theme.toml"),
            "[colors]\nbg = \"#1e1e2e\"\ntext = \"#cdd6f4\"\n",
        )
        .unwrap();
        let t = load(dir.path(), "dark");
        assert_eq!(t.bg, Color::Rgb(0x1e, 0x1e, 0x2e));
        assert_eq!(t.text, Color::Rgb(0xcd, 0xd6, 0xf4));
        // 未覆盖字段回落默认
        assert_eq!(t.accent, ThemeColors::default().accent);
    }

    #[test]
    fn missing_file_uses_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path(), "nope"), ThemeColors::default());
    }

    #[test]
    fn invalid_color_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("bad.theme.toml"),
            "[colors]\naccent = \"not-a-color\"\n",
        )
        .unwrap();
        assert_eq!(load(dir.path(), "bad"), ThemeColors::default());
    }

    #[test]
    fn template_written_on_first_load() {
        let dir = tempfile::tempdir().unwrap();
        let _ = load(dir.path(), "organic");
        assert!(dir.path().join("organic.theme.toml").exists());
    }
}
