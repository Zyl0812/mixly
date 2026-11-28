//! `--json` 输出的稳定结构（search / parts / playlist show）。
//!
//! 约定：stdout 只有一个 JSON 文档；歌曲对象的 `platform` + `id` 可原样用于
//! `mixly play <platform> <id>` 与 `mixly playlist add <歌单> <platform> <id>`。

use serde::{Deserialize, Serialize};

use crate::api::VideoParts;
use crate::models::{Platform, Playlist, Song};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SongJson {
    /// netease | qq | bilibili | local
    pub platform: String,
    /// 平台歌曲 ID（B站为 `BV…` 或 `BV…:pN`，local 为文件路径）
    pub id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
}

impl From<&Song> for SongJson {
    fn from(s: &Song) -> Self {
        Self {
            platform: s.platform.as_str().to_string(),
            id: s.id.clone(),
            title: s.name.clone(),
            artists: s.artists.clone(),
            album: s.album.clone(),
            duration_ms: s.duration_ms,
        }
    }
}

impl SongJson {
    /// 反向构造 Song（平台名无法识别时 None）。
    pub fn to_song(&self) -> Option<Song> {
        Some(Song {
            platform: Platform::parse(&self.platform)?,
            id: self.id.clone(),
            name: self.title.clone(),
            artists: self.artists.clone(),
            album: self.album.clone(),
            duration_ms: self.duration_ms,
            cover_url: None,
        })
    }
}

/// 单个平台的搜索结果状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStatus {
    /// 搜索成功（songs 可能为空 = 确实没搜到）
    Ok,
    /// 平台需要登录而未登录（未发请求）
    NotLoggedIn,
    /// 请求失败（网络 / 风控 / 接口错误），见 error
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlatformResult {
    pub platform: String,
    pub status: SearchStatus,
    pub songs: Vec<SongJson>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl PlatformResult {
    pub fn ok(platform: Platform, songs: &[Song]) -> Self {
        Self {
            platform: platform.as_str().to_string(),
            status: SearchStatus::Ok,
            songs: songs.iter().map(SongJson::from).collect(),
            error: None,
        }
    }

    pub fn failed(platform: Platform, status: SearchStatus, error: impl Into<String>) -> Self {
        Self {
            platform: platform.as_str().to_string(),
            status,
            songs: Vec::new(),
            error: Some(error.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchJson {
    pub keyword: String,
    /// 按搜索顺序（local 在前，在线平台按优先侧）
    pub results: Vec<PlatformResult>,
}

impl SearchJson {
    /// 至少一个平台搜索成功（即使结果为空）。全部失败时 CLI 以退出码 1 结束。
    pub fn any_ok(&self) -> bool {
        self.results.iter().any(|r| r.status == SearchStatus::Ok)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartJson {
    pub page: u32,
    /// 分 P 原始标题
    pub part: String,
    /// `id` 一律带 `:pN`，原样播放即只播这一 P
    #[serde(flatten)]
    pub song: SongJson,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartsJson {
    pub bvid: String,
    pub title: String,
    pub author: String,
    pub parts: Vec<PartJson>,
}

impl From<&VideoParts> for PartsJson {
    fn from(v: &VideoParts) -> Self {
        let parts = v
            .parts
            .iter()
            .map(|p| {
                let mut song = SongJson::from(&crate::api::bilibili_part_song(v, p));
                song.id = format!("{}:p{}", v.bvid, p.page);
                PartJson {
                    page: p.page,
                    part: p.part.clone(),
                    song,
                }
            })
            .collect();
        Self {
            bvid: v.bvid.clone(),
            title: v.title.clone(),
            author: v.author.clone(),
            parts,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaylistSongJson {
    /// 歌单内下标（从 0 起，对应 playlist remove / move）
    pub index: usize,
    #[serde(flatten)]
    pub song: SongJson,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaylistJson {
    pub id: String,
    pub name: String,
    pub songs: Vec<PlaylistSongJson>,
}

impl From<&Playlist> for PlaylistJson {
    fn from(pl: &Playlist) -> Self {
        Self {
            id: pl.id.clone(),
            name: pl.name.clone(),
            songs: pl
                .songs
                .iter()
                .enumerate()
                .map(|(index, s)| PlaylistSongJson {
                    index,
                    song: SongJson::from(s),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn song() -> Song {
        Song {
            platform: Platform::Qq,
            id: "0039MnYb0qxYhV".into(),
            name: "晴天".into(),
            artists: vec!["周杰伦".into()],
            album: Some("叶惠美".into()),
            duration_ms: Some(269_000),
            cover_url: Some("http://x".into()),
        }
    }

    #[test]
    fn song_json_roundtrips_platform_id_title_artists() {
        let j = SongJson::from(&song());
        let v = serde_json::to_value(&j).unwrap();
        assert_eq!(
            v,
            json!({"platform":"qq","id":"0039MnYb0qxYhV","title":"晴天",
                   "artists":["周杰伦"],"album":"叶惠美","duration_ms":269000})
        );
        let back: SongJson = serde_json::from_value(v).unwrap();
        let s = back.to_song().unwrap();
        assert_eq!(s.platform, Platform::Qq);
        assert_eq!(s.id, "0039MnYb0qxYhV");
        assert_eq!(s.name, "晴天");
        assert_eq!(s.artists, vec!["周杰伦".to_string()]);
    }

    #[test]
    fn search_distinguishes_empty_from_failure() {
        let report = SearchJson {
            keyword: "x".into(),
            results: vec![
                PlatformResult::ok(Platform::Qq, &[]),
                PlatformResult::failed(Platform::Netease, SearchStatus::Error, "timeout"),
                PlatformResult::failed(Platform::Bilibili, SearchStatus::NotLoggedIn, "login"),
            ],
        };
        assert!(report.any_ok());
        let v: Value = serde_json::to_value(&report).unwrap();
        assert_eq!(v["results"][0]["status"], "ok");
        assert_eq!(v["results"][0]["songs"], json!([]));
        assert!(v["results"][0].get("error").is_none());
        assert_eq!(v["results"][1]["status"], "error");
        assert_eq!(v["results"][2]["status"], "not_logged_in");

        let all_failed = SearchJson {
            keyword: "x".into(),
            results: vec![PlatformResult::failed(
                Platform::Qq,
                SearchStatus::Error,
                "e",
            )],
        };
        assert!(!all_failed.any_ok());
    }

    #[test]
    fn playlist_json_has_indexes_and_flat_song_fields() {
        let pl = Playlist {
            id: "abc".into(),
            name: "通勤".into(),
            songs: vec![song(), song()],
            created_at: 0,
            updated_at: 0,
        };
        let v = serde_json::to_value(PlaylistJson::from(&pl)).unwrap();
        assert_eq!(v["songs"][1]["index"], 1);
        assert_eq!(v["songs"][1]["platform"], "qq");
        assert_eq!(v["songs"][1]["title"], "晴天");
    }

    #[test]
    fn parts_ids_always_carry_page_suffix() {
        use crate::api::VideoPart;
        let v = VideoParts {
            bvid: "BV1xx411c7mD".into(),
            title: "合集".into(),
            author: "UP".into(),
            tname: None,
            pic: None,
            parts: vec![
                VideoPart {
                    page: 1,
                    cid: 1,
                    part: "开场".into(),
                    duration_ms: Some(1000),
                },
                VideoPart {
                    page: 2,
                    cid: 2,
                    part: "".into(),
                    duration_ms: None,
                },
            ],
        };
        let j = serde_json::to_value(PartsJson::from(&v)).unwrap();
        assert_eq!(j["parts"][0]["id"], "BV1xx411c7mD:p1");
        assert_eq!(j["parts"][0]["platform"], "bilibili");
        assert_eq!(j["parts"][0]["part"], "开场");
        assert_eq!(j["parts"][1]["id"], "BV1xx411c7mD:p2");
        assert_eq!(j["parts"][1]["artists"], json!(["UP"]));
    }
}
