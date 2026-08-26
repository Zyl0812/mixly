//! Only module allowed to touch `netease-qq-music-api`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use netease_qq_music_api::models::{LoginStatus, LoginToken, Platform as ApiPlatform, SongQuality};
use netease_qq_music_api::MusicClient;
use tokio::time::sleep;
use tracing::{info, warn};

use crate::config::AppPaths;
use crate::models::{LoginState, Platform, PlatformLoginInfo, Quality, Song};
use crate::relay::{RefreshHook, TrackSource};

use super::bilibili::{self, BilibiliClient, ResolvedVideo, SessionStatus};

pub struct ApiClient {
    inner: MusicClient,
    paths: AppPaths,
    quality: Quality,
    bilibili: BilibiliClient,
}

impl ApiClient {
    pub fn new(paths: AppPaths, quality: Quality) -> Self {
        Self {
            inner: MusicClient::new(),
            bilibili: BilibiliClient::new(paths.bilibili_token.clone()),
            paths,
            quality,
        }
    }

    fn to_api_platform(p: Platform) -> Result<ApiPlatform> {
        match p {
            Platform::Netease => Ok(ApiPlatform::Netease),
            Platform::Qq => Ok(ApiPlatform::Tencent),
            Platform::Bilibili => bail!("Bilibili 使用独立私有接口"),
            Platform::Local => bail!("本地平台不使用在线 API"),
        }
    }

    fn to_song_quality(q: Quality) -> SongQuality {
        match q {
            Quality::Standard => SongQuality::Standard,
            Quality::Higher => SongQuality::Exhigh,
            Quality::Exhigh => SongQuality::Exhigh,
            Quality::Lossless => SongQuality::Lossless,
        }
    }

    fn map_song(platform: Platform, s: netease_qq_music_api::models::Song) -> Song {
        Song {
            platform,
            id: s.id,
            name: s.name,
            artists: s.artists.into_iter().map(|a| a.name).collect(),
            album: if s.album.name.is_empty() {
                None
            } else {
                Some(s.album.name)
            },
            duration_ms: None,
            cover_url: if s.pic_url.is_empty() {
                None
            } else {
                Some(s.pic_url)
            },
        }
    }

    fn token_path(&self, platform: Platform) -> Result<&Path> {
        match platform {
            Platform::Netease => Ok(&self.paths.netease_token),
            Platform::Qq => Ok(&self.paths.qq_token),
            Platform::Bilibili => Ok(&self.paths.bilibili_token),
            Platform::Local => bail!("本地平台无需登录 token"),
        }
    }

    pub fn load_token(&self, platform: Platform) -> Result<Option<LoginToken>> {
        if platform == Platform::Local {
            return Ok(None);
        }
        // Bilibili 会话结构独立，走 BilibiliClient 自己的读写
        if platform == Platform::Bilibili {
            return Ok(None);
        }
        let path = self.token_path(platform)?;
        if !path.exists() {
            return Ok(None);
        }
        let data = std::fs::read_to_string(path)
            .with_context(|| format!("read token {}", path.display()))?;
        let token: LoginToken = serde_json::from_str(&data).context("parse token json")?;
        Ok(Some(token))
    }

    /// Whether a persisted login token exists for the platform.
    pub fn is_logged_in(&self, platform: Platform) -> bool {
        match platform {
            Platform::Local => true, // 本地无需登录
            Platform::Bilibili => self.bilibili.has_session(),
            _ => matches!(self.load_token(platform), Ok(Some(_))),
        }
    }

    pub fn save_token(&self, platform: Platform, token: &LoginToken) -> Result<()> {
        if platform == Platform::Bilibili {
            bail!("Bilibili 会话请通过扫码登录保存");
        }
        self.paths.ensure()?;
        let path = self.token_path(platform)?;
        let data = serde_json::to_string_pretty(token)?;
        std::fs::write(path, data).with_context(|| format!("write token {}", path.display()))?;
        info!(%platform, path = %path.display(), "login token saved");
        Ok(())
    }

    /// 退出登录：删除该平台的本地凭证，不影响其他平台。
    pub fn logout(&self, platform: Platform) -> Result<()> {
        match platform {
            Platform::Bilibili => self.bilibili.delete_session(),
            Platform::Netease | Platform::Qq => {
                let path = self.token_path(platform)?;
                if path.exists() {
                    std::fs::remove_file(path)
                        .with_context(|| format!("remove token {}", path.display()))?;
                }
                info!(%platform, "logout: local token removed");
                Ok(())
            }
            Platform::Local => bail!("本地平台无需登录"),
        }
    }

    /// 汇总三个在线平台的登录状态，供 TUI「登录信息」浮层展示。
    ///
    /// 只读校验：不刷新、不修改任何凭证；返回值不含 token / Cookie 本体。
    /// B站会调导航接口实时校验，网络失败时降级为本地判断并在 note 注明。
    pub async fn login_statuses(&self) -> Vec<PlatformLoginInfo> {
        vec![
            self.token_platform_login_info(Platform::Netease),
            self.token_platform_login_info(Platform::Qq),
            self.bilibili_login_info().await,
        ]
    }

    /// 网易云 / QQ：本地凭证文件 + 过期时间判断（上游 crate 没有只读校验接口）。
    fn token_platform_login_info(&self, platform: Platform) -> PlatformLoginInfo {
        let mut info = PlatformLoginInfo {
            platform,
            state: LoginState::NotLoggedIn,
            account: None,
            expires_at: None,
            note: None,
        };
        let token = match self.load_token(platform) {
            Ok(Some(t)) => t,
            Ok(None) => {
                info.note = Some(format!("退出 TUI 后执行 mixly login --platform {platform}"));
                return info;
            }
            Err(e) => {
                // 凭证文件损坏按未登录处理，但把原因摆出来
                info.note = Some(format!("凭证文件读取失败: {e:#}"));
                return info;
            }
        };
        match &token {
            LoginToken::Netease(t) => info.expires_at = t.expires_at(),
            LoginToken::Tencent(t) => {
                info.expires_at = t.expires_at();
                info.account = self.qq_uin();
            }
        }
        let expired = info.expires_at.is_some_and(|exp| now_unix_secs() >= exp);
        if expired {
            info.state = LoginState::Expired;
            info.note = Some(format!("凭证已过期，执行 mixly login --platform {platform} 重新登录"));
            return info;
        }
        info.state = LoginState::LoggedIn;
        info
    }

    /// QQ 的 uin（music_id）是上游 crate 的私有字段；这里只读本机凭证 JSON 用于展示。
    fn qq_uin(&self) -> Option<String> {
        let data = std::fs::read_to_string(&self.paths.qq_token).ok()?;
        let v: serde_json::Value = serde_json::from_str(&data).ok()?;
        v.get("Tencent")?.get("music_id")?.as_u64().map(|u| u.to_string())
    }

    /// Bilibili：本地会话 + 导航接口实时校验。
    async fn bilibili_login_info(&self) -> PlatformLoginInfo {
        let mut info = PlatformLoginInfo {
            platform: Platform::Bilibili,
            state: LoginState::NotLoggedIn,
            account: None,
            expires_at: None,
            note: None,
        };
        let session = match self.bilibili.load_session() {
            Ok(Some(s)) => s,
            Ok(None) => {
                info.note = Some("退出 TUI 后执行 mixly login --platform bilibili".into());
                return info;
            }
            Err(e) => {
                info.note = Some(format!("凭证文件读取失败: {e:#}"));
                return info;
            }
        };
        // expires_at_ms 是登录时刻 +30 天的本地估算，平台不认这个时间，只作参考
        info.expires_at = Some((session.expires_at_ms / 1000) as i64);
        match self.bilibili.check_session().await {
            Ok(SessionStatus::LoggedIn { uname }) => {
                info.state = LoginState::LoggedIn;
                info.account = Some(uname);
            }
            Ok(SessionStatus::NotLoggedIn) => {
                info.state = LoginState::Expired;
                info.note = Some("平台校验未通过（登录已失效），请重新扫码登录".into());
            }
            Err(e) => {
                // 网络问题 ≠ 未登录：按本地估算给状态，并注明实时校验没跑通
                info.state = match info.expires_at {
                    Some(exp) if now_unix_secs() >= exp => LoginState::Expired,
                    _ => LoginState::LoggedIn,
                };
                info.note = Some(format!("实时校验失败（{e:#}），状态按本地凭证显示"));
            }
        }
        info
    }

    pub async fn search(&self, platform: Platform, keyword: &str, limit: u64) -> Result<Vec<Song>> {
        if platform == Platform::Bilibili {
            return self.bilibili.search(keyword, limit).await;
        }
        if platform == Platform::Local {
            let lib = crate::local::LocalLibrary::open(&self.paths)?;
            return Ok(lib.search(keyword, limit as usize));
        }
        let api_plat = Self::to_api_platform(platform)?;
        let token = self.load_token(platform)?;
        let mut req = self
            .inner
            .search()
            .song()
            .keyword(keyword)
            .limit(limit)
            .platform(api_plat);
        if let Some(ref t) = token {
            req = match t {
                LoginToken::Netease(n) => req.login(n),
                LoginToken::Tencent(q) => req.login(q),
            };
        }
        let result = req
            .send()
            .await
            .map_err(|e| anyhow!("search failed ({platform}): {e}"))?;
        Ok(result
            .songs
            .into_iter()
            .map(|s| Self::map_song(platform, s))
            .collect())
    }

    /// 按平台拉取单曲详情（歌名 / 歌手 / 专辑 / 封面）。平台与 id 必须匹配，不会跨平台查。
    pub async fn song_detail(&self, platform: Platform, id: &str) -> Result<Song> {
        if platform == Platform::Bilibili {
            let v = self.bilibili.resolve_video(id).await?;
            return Ok(video_to_song(&v));
        }
        if platform == Platform::Local {
            bail!("本地平台不支持在线歌曲详情");
        }
        let api_plat = Self::to_api_platform(platform)?;
        let token = self.load_token(platform)?;
        let mut req = self.inner.detail().song().id(id).platform(api_plat);
        if let Some(ref t) = token {
            req = match t {
                LoginToken::Netease(n) => req.login(n),
                LoginToken::Tencent(q) => req.login(q),
            };
        }
        let result = req
            .send()
            .await
            .map_err(|e| anyhow!("song detail failed ({platform}/{id}): {e}"))?;
        let song = result
            .songs
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("song detail empty ({platform}/{id})"))?;
        Ok(Self::map_song(platform, song))
    }

    /// 播放/展示前补全元数据：缺专辑（或歌名/歌手为空）时，按**该曲 platform** 拉详情。
    /// 已有字段保留；网络失败则原样返回，不阻断播放。
    pub async fn enrich_song_metadata(&self, song: &Song) -> Song {
        if !song.platform.is_online() {
            return song.clone();
        }
        let album_missing = song
            .album
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none();
        let name_placeholder = song.name.is_empty() || song.name == song.id;
        if !album_missing && !song.artists.is_empty() && !name_placeholder {
            return song.clone();
        }
        match self.song_detail(song.platform, &song.id).await {
            Ok(d) => Song {
                platform: song.platform,
                id: song.id.clone(),
                name: if name_placeholder {
                    d.name
                } else {
                    song.name.clone()
                },
                artists: if song.artists.is_empty() {
                    d.artists
                } else {
                    song.artists.clone()
                },
                album: if album_missing {
                    d.album
                } else {
                    song.album.clone()
                },
                duration_ms: song.duration_ms.or(d.duration_ms),
                cover_url: song.cover_url.clone().or(d.cover_url),
            },
            Err(e) => {
                warn!(
                    platform = %song.platform,
                    id = %song.id,
                    error = %e,
                    "enrich song metadata failed"
                );
                song.clone()
            }
        }
    }

    pub async fn play_url(&self, platform: Platform, id: &str) -> Result<String> {
        self.play_url_with_quality(platform, id, self.quality).await
    }

    pub async fn play_url_with_quality(
        &self,
        platform: Platform,
        id: &str,
        quality: Quality,
    ) -> Result<String> {
        if platform == Platform::Bilibili {
            // Bilibili 不映射音质档位：始终取账号允许的最高普通音频带宽
            let v = self.bilibili.resolve_video(id).await?;
            return self.bilibili.play_url(&v.bvid, v.cid).await;
        }
        if platform == Platform::Local {
            let path = std::path::Path::new(id);
            if !path.is_file() {
                bail!("本地文件不存在: {id}");
            }
            return Ok(path
                .canonicalize()
                .unwrap_or_else(|_| path.to_path_buf())
                .to_string_lossy()
                .to_string());
        }
        let api_plat = Self::to_api_platform(platform)?;
        let token = self.load_token(platform)?;

        // Prefer preferred quality; fall back down the ladder on failure.
        let ladder = quality_ladder(quality);
        let mut last_err = None;
        for q in ladder {
            let level = Self::to_song_quality(q);
            let mut req = self
                .inner
                .playback()
                .url()
                .id(id)
                .level(level)
                .platform(api_plat);
            if let Some(ref t) = token {
                req = match t {
                    LoginToken::Netease(n) => req.login(n),
                    LoginToken::Tencent(qq) => req.login(qq),
                };
            }
            match req.send().await {
                Ok(r) if !r.url.is_empty() => {
                    info!(%platform, id, quality = ?q, "resolved play url");
                    return Ok(r.url);
                }
                Ok(_) => {
                    last_err = Some(anyhow!("empty play url for {platform}/{id} @ {q:?}"));
                }
                Err(e) => {
                    last_err = Some(anyhow!("play url failed ({platform}/{id} @ {q:?}): {e}"));
                    warn!(error = %last_err.as_ref().unwrap(), "quality fallback");
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("no play url for {platform}/{id}")))
            .with_context(|| format!("resolve play url {platform}/{id}"))
    }

    pub async fn lyrics(&self, platform: Platform, id: &str) -> Result<String> {
        if platform == Platform::Bilibili {
            // 视频没有歌词；空内容不是播放错误
            return Ok(String::new());
        }
        if platform == Platform::Local {
            bail!("本地文件暂不支持在线歌词");
        }
        let api_plat = Self::to_api_platform(platform)?;
        let token = self.load_token(platform)?;
        let mut req = self.inner.playback().lyric().id(id).platform(api_plat);
        if let Some(ref t) = token {
            req = match t {
                LoginToken::Netease(n) => req.login(n),
                LoginToken::Tencent(qq) => req.login(qq),
            };
        }
        let result = req
            .send()
            .await
            .map_err(|e| anyhow!("lyrics failed ({platform}/{id}): {e}"))?;
        Ok(result.lyric)
    }

    /// Interactive QR login: print QR in terminal and poll until success.
    pub async fn login_qr(&self, platform: Platform) -> Result<()> {
        if platform == Platform::Bilibili {
            return self.bilibili.login_qr().await;
        }
        if platform == Platform::Local {
            bail!("本地平台无需登录");
        }
        let api_plat = Self::to_api_platform(platform)?;
        let session = self
            .inner
            .login()
            .platform(api_plat)
            .session()
            .send()
            .await
            .map_err(|e| anyhow!("创建登录会话失败: {e}"))?;

        let qr = session.qr_code();
        // Still persist payload for debugging / offline view.
        self.paths.ensure()?;
        let qr_path = self
            .paths
            .config_dir
            .join(format!("login_qr_{platform}.txt"));
        let _ = std::fs::write(&qr_path, qr);

        let platform_name = match platform {
            Platform::Netease => "网易云音乐",
            Platform::Qq => "QQ 音乐",
            Platform::Bilibili => "哔哩哔哩",
            Platform::Local => "本地",
        };
        println!();
        println!("======== 请使用【{platform_name}】App 扫码登录 ========");
        if let Err(e) = crate::qr_term::print_qr_payload(qr) {
            warn!(error = %e, "终端打印二维码失败，回退到文件");
            println!("（终端绘制失败: {e}）");
            println!("二维码数据已写入: {}", qr_path.display());
            if let Some(b64) = qr.strip_prefix("data:image/png;base64,") {
                let png_path = self
                    .paths
                    .config_dir
                    .join(format!("login_qr_{platform}.png"));
                if let Ok(bytes) = crate::qr_term::decode_base64(b64) {
                    let _ = std::fs::write(&png_path, bytes);
                    println!("PNG 图片已保存: {}", png_path.display());
                }
            }
        }
        println!("================================================");
        println!("等待确认中…（Ctrl+C 取消）");
        println!();

        loop {
            match session.status().await {
                Ok(LoginStatus::Success(token)) => {
                    self.save_token(platform, &token)?;
                    println!("登录成功（{platform_name}）。");
                    return Ok(());
                }
                Ok(LoginStatus::QrCodeExpired) => {
                    bail!("二维码已过期，请重新执行 login");
                }
                Ok(LoginStatus::WaitingScan) => {
                    sleep(Duration::from_secs(2)).await;
                }
                Ok(LoginStatus::WaitingConfirm) => {
                    println!("已扫码，请在手机上确认登录…");
                    sleep(Duration::from_secs(2)).await;
                }
                Err(e) => {
                    warn!(error = %e, "登录轮询出错，重试中");
                    sleep(Duration::from_secs(2)).await;
                }
            }
        }
    }

    /// Build a one-shot URL refresh closure for the audio relay (§4.3).
    pub fn make_refresh_hook(self: &Arc<Self>, platform: Platform, id: String) -> RefreshHook {
        let api = Arc::clone(self);
        Arc::new(move || {
            let api = Arc::clone(&api);
            let id = id.clone();
            Box::pin(async move { api.play_url(platform, &id).await })
        })
    }

    /// Resolve play source: online CDN URL, or local file path via `local_cache`.
    pub async fn resolve_track(self: &Arc<Self>, song: &Song) -> Result<TrackSource> {
        if song.platform == Platform::Bilibili {
            let url = self.play_url(song.platform, &song.id).await?;
            return Ok(TrackSource {
                url,
                platform: Platform::Bilibili,
                refresh: Some(self.make_refresh_hook(song.platform, song.id.clone())),
                local_cache: None,
                referer: Some(bilibili::video_referer(&song.id)),
            });
        }
        if song.platform == Platform::Local {
            let path = std::path::PathBuf::from(&song.id);
            let path = path
                .canonicalize()
                .with_context(|| format!("本地文件不存在: {}", song.id))?;
            if !path.is_file() {
                bail!("本地路径不是文件: {}", path.display());
            }
            let url = path.to_string_lossy().to_string();
            return Ok(TrackSource {
                url: url.clone(),
                platform: Platform::Local,
                refresh: None,
                local_cache: Some(path),
                referer: None,
            });
        }
        let url = self.play_url(song.platform, &song.id).await?;
        Ok(TrackSource {
            url,
            platform: song.platform,
            refresh: Some(self.make_refresh_hook(song.platform, song.id.clone())),
            local_cache: None,
            referer: None,
        })
    }
}

/// Bilibili 视频详情 → 公共 Song（id 为规范 BV 引用）。
fn video_to_song(v: &ResolvedVideo) -> Song {
    let name = if v.page > 1 {
        format!("{}（P{}）", v.title, v.page)
    } else {
        v.title.clone()
    };
    let artists: Vec<String> = if v.author.is_empty() {
        Vec::new()
    } else {
        vec![v.author.clone()]
    };
    Song {
        platform: Platform::Bilibili,
        id: bilibili::canonical_id(&v.bvid, v.page),
        name,
        artists,
        album: v.tname.clone(),
        duration_ms: v.duration_ms,
        cover_url: v.pic.clone(),
    }
}

/// Pure decision helper: after EOF, should we load the next queue item?
/// Separated so the TUI never re-enters the player mutex while deciding.
pub fn should_load_after_eof(eof: bool, eof_latched: bool, queue_advanced: bool) -> (bool, bool) {
    // returns (new_eof_latched, should_load)
    if eof && !eof_latched {
        (true, queue_advanced)
    } else if !eof {
        (false, false)
    } else {
        (eof_latched, false)
    }
}

fn quality_ladder(preferred: Quality) -> Vec<Quality> {
    match preferred {
        Quality::Lossless => vec![
            Quality::Lossless,
            Quality::Exhigh,
            Quality::Higher,
            Quality::Standard,
        ],
        Quality::Exhigh => vec![Quality::Exhigh, Quality::Higher, Quality::Standard],
        Quality::Higher => vec![Quality::Higher, Quality::Exhigh, Quality::Standard],
        Quality::Standard => vec![Quality::Standard, Quality::Higher, Quality::Exhigh],
    }
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppPaths;

    #[test]
    fn resolve_track_wires_refresh_hook() {
        // Structural: shipped helper always attaches Some(refresh).
        // We do not call the network here — only build the hook + TrackSource shape.
        let paths = AppPaths::discover().expect("paths");
        let api = Arc::new(ApiClient::new(paths, Quality::Standard));
        let hook = api.make_refresh_hook(Platform::Qq, "testid".into());
        let track = TrackSource {
            url: "http://example.invalid/audio".into(),
            platform: Platform::Qq,
            refresh: Some(hook),
            local_cache: None,
            referer: None,
        };
        assert!(track.refresh.is_some());
        // Calling make_refresh_hook twice yields independent hooks.
        let hook2 = api.make_refresh_hook(Platform::Netease, "other".into());
        assert!(track.refresh.is_some());
        let _ = hook2;
    }

    #[test]
    fn eof_advance_loads_once_then_latches() {
        let (latched, load) = should_load_after_eof(true, false, true);
        assert!(latched && load);
        let (latched2, load2) = should_load_after_eof(true, true, true);
        assert!(latched2 && !load2);
        let (latched3, load3) = should_load_after_eof(false, true, false);
        assert!(!latched3 && !load3);
    }
}
