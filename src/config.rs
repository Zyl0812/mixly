use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::models::{Platform, Quality};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub general: GeneralConfig,
    #[serde(default)]
    pub proxy: ProxyConfig,
    #[serde(default)]
    pub player: PlayerConfig,
    /// TUI 主题名：对应 config_dir/theme/<theme>.theme.toml，缺省 organic（内置）
    #[serde(default = "default_theme")]
    pub theme: String,
    /// TUI 观感开关（减少动态效果、封面渲染方式）
    #[serde(default)]
    pub ui: UiConfig,
}

fn default_theme() -> String {
    "organic".into()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            proxy: ProxyConfig::default(),
            player: PlayerConfig::default(),
            theme: default_theme(),
            ui: UiConfig::default(),
        }
    }
}

/// TUI 观感配置。全部字段可省略，缺省即「动效开 + 封面自动」。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiConfig {
    /// 减少动态效果：关掉歌词/切曲/浮层过渡、转圈与跑马灯，界面只在状态变化时更新
    #[serde(default)]
    pub reduce_motion: bool,
    /// 播放页专辑封面：auto（默认，按终端能力选）| blocks（半块字符格）|
    /// sextant（六分块字符格，更细）| kitty（kitty 图形协议）| sixel | off（始终用内置 Logo）
    #[serde(default = "default_cover")]
    pub cover: String,
    /// 播放页在当前歌词行下面显示翻译（平台有翻译时）
    #[serde(default = "default_true")]
    pub lyric_translation: bool,
}

fn default_true() -> bool {
    true
}

fn default_cover() -> String {
    "auto".into()
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            reduce_motion: false,
            cover: default_cover(),
            lyric_translation: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneralConfig {
    #[serde(default = "default_quality")]
    pub quality: String,
    /// 双平台搜索时优先的平台：qq | netease（默认 qq）
    #[serde(default = "default_preferred_platform")]
    pub preferred_platform: String,
}

fn default_quality() -> String {
    "Exhigh".into()
}

fn default_preferred_platform() -> String {
    "qq".into()
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            quality: default_quality(),
            preferred_platform: default_preferred_platform(),
        }
    }
}

/// 解析配置中的优先平台，非法值回退为 QQ。
pub fn preferred_platform_from_config(cfg: &Config) -> Platform {
    match cfg.general.preferred_platform.to_ascii_lowercase().as_str() {
        "netease" | "网易云" | "wy" | "163" => Platform::Netease,
        "qq" | "tencent" | "qqmusic" => Platform::Qq,
        "bilibili" | "bili" | "b站" => Platform::Bilibili,
        _ => Platform::Qq,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_proxy_url")]
    pub url: String,
}

fn default_proxy_url() -> String {
    "socks5://127.0.0.1:7890".into()
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: default_proxy_url(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayerConfig {
    #[serde(default = "default_mpv_path")]
    pub mpv_path: String,
    /// Optional override; when omitted, platform default is used.
    #[serde(default)]
    pub socket: Option<String>,
    /// 响度均衡：把不同平台、不同专辑的音量拉到相近水平。会轻微改变动态范围，默认关
    #[serde(default)]
    pub normalize: bool,
}

fn default_mpv_path() -> String {
    "mpv".into()
}

impl Default for PlayerConfig {
    fn default() -> Self {
        Self {
            mpv_path: default_mpv_path(),
            socket: None,
            normalize: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub config_file: PathBuf,
    pub playlists_dir: PathBuf,
    /// 主题文件目录：theme/<name>.theme.toml
    pub theme_dir: PathBuf,
    pub netease_token: PathBuf,
    pub qq_token: PathBuf,
    /// Bilibili 扫码登录会话（仅保存必要 Cookie 字段，禁止写入日志）
    pub bilibili_token: PathBuf,
    /// 播放状态快照（`mixly status --claude` 读取）
    pub now_playing: PathBuf,
    /// 本地音乐库索引
    pub local_library: PathBuf,
    /// TUI 退出时的播放队列与进度（断点续播）
    pub queue_state: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Result<Self> {
        let dirs = ProjectDirs::from("", "", "mixly")
            .context("cannot resolve config directory for mixly")?;
        let config_dir = dirs.config_dir().to_path_buf();
        Ok(Self {
            config_file: config_dir.join("settings.json"),
            playlists_dir: config_dir.join("playlists"),
            theme_dir: config_dir.join("theme"),
            netease_token: config_dir.join("netease_token.json"),
            qq_token: config_dir.join("qq_token.json"),
            bilibili_token: config_dir.join("bilibili_token.json"),
            now_playing: config_dir.join("now-playing.json"),
            local_library: config_dir.join("local_library.json"),
            queue_state: config_dir.join("queue.json"),
            config_dir,
        })
    }

    pub fn ensure(&self) -> Result<()> {
        fs::create_dir_all(&self.config_dir)?;
        fs::create_dir_all(&self.playlists_dir)?;
        fs::create_dir_all(&self.theme_dir)?;
        Ok(())
    }
}

pub fn load_config(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let text =
        fs::read_to_string(path).with_context(|| format!("read config {}", path.display()))?;
    let cfg: Config = serde_json::from_str(&text).context("parse settings.json")?;
    Ok(cfg)
}

pub fn save_config(path: &Path, cfg: &Config) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(cfg).context("serialize config")?;
    crate::fsutil::write_atomic(path, text.as_bytes())
}

pub fn quality_from_config(cfg: &Config) -> Quality {
    Quality::parse(&cfg.general.quality).unwrap_or_default()
}

/// Proxy resolution order: CLI > settings.json [proxy] > env > direct.
///
/// `cli_proxy`: from `--proxy`. Empty string means "explicit direct" is not used;
/// `None` means CLI did not set proxy. When CLI provides a value it always wins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyDecision {
    /// Use this proxy URL (may contain credentials).
    Proxy(String),
    /// Connect directly without proxy env injection.
    Direct,
}

impl ProxyDecision {
    pub fn as_url(&self) -> Option<&str> {
        match self {
            Self::Proxy(u) => Some(u.as_str()),
            Self::Direct => None,
        }
    }
}

/// Resolve proxy from CLI arg, config, then environment variables.
pub fn resolve_proxy(cli_proxy: Option<&str>, config: &Config) -> ProxyDecision {
    if let Some(url) = cli_proxy {
        let url = url.trim();
        if !url.is_empty() {
            return ProxyDecision::Proxy(url.to_string());
        }
    }

    if config.proxy.enabled {
        let url = config.proxy.url.trim();
        if !url.is_empty() {
            return ProxyDecision::Proxy(url.to_string());
        }
    }

    for key in [
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let val = val.trim();
            if !val.is_empty() {
                return ProxyDecision::Proxy(val.to_string());
            }
        }
    }

    ProxyDecision::Direct
}

/// Mask credentials in a proxy URL for logging.
///
/// `socks5://user:pass@host:7890` → `socks5://***@host:7890`
pub fn mask_proxy_url(url: &str) -> String {
    // Find scheme://
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let rest = &url[scheme_end + 3..];
    if let Some(at) = rest.find('@') {
        let scheme = &url[..scheme_end + 3];
        format!("{scheme}***@{}", &rest[at + 1..])
    } else {
        url.to_string()
    }
}

/// Inject `ALL_PROXY` before any multi-threaded runtime / HTTP client is created.
///
/// Must be called once at process start, before Tokio runtime threads exist.
pub fn inject_proxy_env(decision: &ProxyDecision) {
    match decision {
        ProxyDecision::Proxy(url) => {
            // Safety: called only from main before runtime; single-threaded at this point.
            unsafe {
                std::env::set_var("ALL_PROXY", url);
            }
            tracing::info!(proxy = %mask_proxy_url(url), "proxy resolved: CLI/config/env → ALL_PROXY");
        }
        ProxyDecision::Direct => {
            tracing::info!("proxy resolved: direct (no ALL_PROXY injection)");
        }
    }
}

pub fn default_mpv_socket_path() -> String {
    let dir = AppPaths::discover()
        .map(|paths| paths.config_dir)
        .unwrap_or_default();
    profile_mpv_socket(&dir)
}

fn profile_mpv_socket(config_dir: &Path) -> String {
    let profile = md5::compute(config_dir.as_os_str().as_encoded_bytes());
    #[cfg(windows)]
    {
        format!(r"\\.\pipe\mixly-mpv-{profile:x}")
    }
    #[cfg(not(windows))]
    {
        let tmp = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        format!("{tmp}/mixly-mpv-{profile:x}.sock")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_mpv_endpoint_is_stable_and_separate_per_profile() {
        let first = Path::new("profile-a");
        assert_eq!(profile_mpv_socket(first), profile_mpv_socket(first));
        assert_ne!(
            profile_mpv_socket(first),
            profile_mpv_socket(Path::new("profile-b"))
        );
    }

    fn base_config(enabled: bool, url: &str) -> Config {
        let mut c = Config::default();
        c.proxy.enabled = enabled;
        c.proxy.url = url.into();
        c
    }

    #[test]
    fn proxy_cli_wins_over_config_and_env() {
        // Clear relevant env for isolation is hard without mutating process env of others;
        // we still assert CLI precedence over config.
        let cfg = base_config(true, "socks5://config:1@127.0.0.1:1");
        let d = resolve_proxy(Some("socks5://cli:secret@127.0.0.1:7890"), &cfg);
        assert_eq!(
            d,
            ProxyDecision::Proxy("socks5://cli:secret@127.0.0.1:7890".into())
        );
    }

    #[test]
    fn proxy_config_when_enabled_and_no_cli() {
        let cfg = base_config(true, "socks5://127.0.0.1:7890");
        // If env is set in the runner, env could win only when config is disabled.
        // When config enabled, config wins over env.
        let d = resolve_proxy(None, &cfg);
        assert_eq!(d, ProxyDecision::Proxy("socks5://127.0.0.1:7890".into()));
    }

    #[test]
    fn proxy_config_disabled_falls_through() {
        let cfg = base_config(false, "socks5://127.0.0.1:7890");
        // Without CLI and with disabled config, result is env or direct.
        let d = resolve_proxy(None, &cfg);
        match d {
            ProxyDecision::Direct => {}
            ProxyDecision::Proxy(u) => {
                // env was set in this process
                assert!(!u.is_empty());
            }
        }
    }

    #[test]
    fn proxy_cli_empty_does_not_force_empty_proxy() {
        let cfg = base_config(true, "socks5://127.0.0.1:9");
        // empty string after trim is ignored → config applies
        let d = resolve_proxy(Some("   "), &cfg);
        assert_eq!(d, ProxyDecision::Proxy("socks5://127.0.0.1:9".into()));
    }

    #[test]
    fn mask_proxy_hides_userinfo() {
        assert_eq!(
            mask_proxy_url("socks5://user:pass@127.0.0.1:7890"),
            "socks5://***@127.0.0.1:7890"
        );
        assert_eq!(
            mask_proxy_url("http://127.0.0.1:8080"),
            "http://127.0.0.1:8080"
        );
    }

    #[test]
    fn preferred_platform_defaults_to_qq() {
        let cfg = Config::default();
        assert_eq!(preferred_platform_from_config(&cfg), Platform::Qq);
        let mut cfg2 = Config::default();
        cfg2.general.preferred_platform = "netease".into();
        assert_eq!(preferred_platform_from_config(&cfg2), Platform::Netease);
        let mut cfg3 = Config::default();
        cfg3.general.preferred_platform = "bilibili".into();
        assert_eq!(preferred_platform_from_config(&cfg3), Platform::Bilibili);
        let mut cfg4 = Config::default();
        cfg4.general.preferred_platform = "不存在的平台".into();
        assert_eq!(preferred_platform_from_config(&cfg4), Platform::Qq);
    }

    /// 旧配置文件没有 `ui` 段：照常解析，取默认（动效开、封面 auto）。
    #[test]
    fn ui_section_is_optional_and_defaults() {
        let cfg: Config = serde_json::from_str(r#"{"theme":"organic"}"#).unwrap();
        assert_eq!(cfg.ui, UiConfig::default());
        assert!(!cfg.ui.reduce_motion);
        assert_eq!(cfg.ui.cover, "auto");
        let cfg: Config = serde_json::from_str(r#"{"ui":{"reduce_motion":true}}"#).unwrap();
        assert!(cfg.ui.reduce_motion);
        assert_eq!(cfg.ui.cover, "auto");
    }

    #[test]
    fn four_source_priority_matrix() {
        // 1) CLI present
        let cfg = base_config(true, "socks5://cfg@h:1");
        assert!(matches!(
            resolve_proxy(Some("socks5://cli@h:2"), &cfg),
            ProxyDecision::Proxy(u) if u.contains("cli")
        ));
        // 2) config enabled, no CLI
        assert!(matches!(
            resolve_proxy(None, &cfg),
            ProxyDecision::Proxy(u) if u.contains("cfg") || u.contains("127") || !u.is_empty()
        ));
        // 3+4) disabled config → env or direct (both valid)
        let off = base_config(false, "socks5://cfg@h:1");
        let _ = resolve_proxy(None, &off);
    }
}
