//! 网易云 / QQ 音乐的歌单、榜单分享链接解析。
//!
//! 用户贴进来的往往是整段分享文案（「分享歌单《…》https://… (来自@网易云音乐)」），
//! 所以先从文本里取出链接再判断。短链只对已知的官方域名发请求展开。

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};

use crate::models::Platform;

/// 官方短链域名；其它域名一律不请求
const SHORT_HOSTS: [&str; 3] = ["163cn.tv", "163cn.link", "c6.y.qq.com"];
const EXPAND_TIMEOUT: Duration = Duration::from_secs(10);
/// 短链落地页如果不是跳转而是 HTML，最多读这么多字节去找真正的链接
const MAX_LANDING_BYTES: usize = 256 * 1024;

/// 指向一张在线歌单（或榜单）的引用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistRef {
    pub platform: Platform,
    pub id: String,
    /// QQ 音乐的榜单走单独的接口；网易云榜单就是普通歌单
    pub toplist: bool,
}

/// 文本里是否带有看起来能导入的链接。输入框用它区分「歌单名」和「分享链接」。
pub fn looks_like_playlist_link(text: &str) -> bool {
    parse_playlist_link(text).is_some()
        || first_url(text).is_some_and(|url| SHORT_HOSTS.contains(&host_of(url).as_str()))
}

/// 从文本解析歌单引用，不发网络请求；短链返回 `None`。
pub fn parse_playlist_link(text: &str) -> Option<PlaylistRef> {
    let url = first_url(text)?;
    let host = host_of(url);
    let toplist = url.contains("toplist");
    let is_list = toplist || url.contains("playlist") || url.contains("taoge");
    if !is_list {
        return None;
    }
    let (platform, id) = if host == "music.163.com" || host.ends_with(".music.163.com") {
        (
            Platform::Netease,
            query_id(url).or_else(|| path_id(url, "playlist"))?,
        )
    } else if host == "y.qq.com" || host.ends_with(".y.qq.com") {
        let segment = if toplist { "toplist" } else { "playlist" };
        (
            Platform::Qq,
            path_id(url, segment).or_else(|| query_id(url))?,
        )
    } else {
        return None;
    };
    Some(PlaylistRef {
        platform,
        id,
        toplist: toplist && platform == Platform::Qq,
    })
}

/// 解析链接，必要时展开官方短链。
pub async fn resolve_playlist_link(text: &str) -> Result<PlaylistRef> {
    if let Some(found) = parse_playlist_link(text) {
        return Ok(found);
    }
    let url = first_url(text).context("没有找到链接，请粘贴网易云或 QQ 音乐的歌单分享链接")?;
    if !SHORT_HOSTS.contains(&host_of(url).as_str()) {
        bail!("不是网易云或 QQ 音乐的歌单链接: {url}");
    }
    // 代理由进程启动时注入的 ALL_PROXY 决定，和其它 API 请求一致
    let client = reqwest::Client::builder()
        .timeout(EXPAND_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()?;
    let mut resp = client
        .get(url)
        .header(reqwest::header::USER_AGENT, "Mozilla/5.0")
        .send()
        .await
        .context("展开短链失败")?;
    if let Some(found) = parse_playlist_link(resp.url().as_str()) {
        return Ok(found);
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.context("读取短链落地页失败")? {
        body.extend_from_slice(&chunk);
        if body.len() >= MAX_LANDING_BYTES {
            break;
        }
    }
    link_in_page(&String::from_utf8_lossy(&body))
        .ok_or_else(|| anyhow!("短链没有指向歌单，请改用浏览器打开后的完整链接"))
}

/// 落地页用脚本跳转时，真正的链接写在页面里。
fn link_in_page(html: &str) -> Option<PlaylistRef> {
    html.match_indices("http")
        .find_map(|(at, _)| parse_playlist_link(&html[at..]))
}

fn first_url(text: &str) -> Option<&str> {
    let start = [text.find("https://"), text.find("http://")]
        .into_iter()
        .flatten()
        .min()?;
    let rest = &text[start..];
    let end = rest
        .find(|c: char| {
            c.is_whitespace() || !c.is_ascii() || matches!(c, '"' | '\'' | '<' | '>' | ')' | '\\')
        })
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    host.split(':').next().unwrap_or("").to_ascii_lowercase()
}

/// 查询参数里的 `id=`。网易云网页版把它放在 `#/playlist?id=` 后面，所以不走标准解析。
fn query_id(url: &str) -> Option<String> {
    url.split(['?', '&'])
        .skip(1)
        .find_map(|pair| pair.strip_prefix("id="))
        .and_then(leading_digits)
}

/// 路径形如 `/playlist/123`、`/playlist/123.html`。
fn path_id(url: &str, segment: &str) -> Option<String> {
    let (_, rest) = url.split_once(&format!("/{segment}/"))?;
    leading_digits(rest)
}

fn leading_digits(s: &str) -> Option<String> {
    let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Option<(Platform, String, bool)> {
        parse_playlist_link(text).map(|r| (r.platform, r.id, r.toplist))
    }

    #[test]
    fn known_playlist_links_are_parsed() {
        use Platform::{Netease, Qq};
        for (text, platform, id, toplist) in [
            ("https://music.163.com/playlist?id=24381616&userid=1", Netease, "24381616", false),
            ("https://music.163.com/#/playlist?id=24381616", Netease, "24381616", false),
            ("https://y.music.163.com/m/playlist?userid=9&id=24381616", Netease, "24381616", false),
            ("https://music.163.com/#/discover/toplist?id=19723756", Netease, "19723756", false),
            (
                "分享歌单《夜里》https://music.163.com/playlist/24381616/?userid=1 (来自@网易云音乐)",
                Netease,
                "24381616",
                false,
            ),
            ("https://y.qq.com/n/ryqq/playlist/7256912512", Qq, "7256912512", false),
            ("https://y.qq.com/n/yqq/playlist/7256912512.html#stat", Qq, "7256912512", false),
            ("https://i.y.qq.com/n2/m/share/details/taoge.html?hosteuin=x&id=7256912512", Qq, "7256912512", false),
            ("https://y.qq.com/n/ryqq/toplist/26", Qq, "26", true),
        ] {
            assert_eq!(parsed(text), Some((platform, id.into(), toplist)), "{text}");
        }
    }

    #[test]
    fn other_text_is_not_a_playlist_link() {
        for text in [
            "我的歌单",
            "https://music.163.com/song?id=347230",
            "https://y.qq.com/n/ryqq/songDetail/0039MnYb0qxYhV",
            "https://example.com/playlist?id=1",
            // 伪装成官方域名的地址
            "https://music.163.com.evil.test/playlist?id=1",
            "https://music.163.com@evil.test/playlist?id=1",
            "https://music.163.com/playlist?id=abc",
        ] {
            assert_eq!(parsed(text), None, "{text}");
            assert!(!looks_like_playlist_link(text), "{text}");
        }
        assert!(looks_like_playlist_link(
            "分享歌单 https://163cn.tv/AbCd12 (来自网易云)"
        ));
    }

    #[test]
    fn landing_page_script_redirect_is_followed() {
        let html = r#"<script src="https://y.qq.com/a.js"></script>
            <script>location.href="https://i.y.qq.com/n2/m/share/details/taoge.html?id=77"</script>"#;
        assert_eq!(link_in_page(html).map(|r| r.id).as_deref(), Some("77"));
        assert_eq!(link_in_page("<html>没有</html>"), None);
    }

    #[tokio::test]
    async fn unknown_hosts_are_rejected_without_a_request() {
        let err = resolve_playlist_link("http://127.0.0.1:1/playlist?id=1")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("不是网易云或 QQ"), "{err}");
    }
}
