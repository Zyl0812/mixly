//! 三平台搜索的会话状态：每个平台各自一个后台请求，谁先回来谁先上屏。
//!
//! 这里只有纯状态，不碰网络也不碰界面：事件循环起任务、收到回复后调
//! [`SearchSession::accept`]，再用 [`SearchSession::results`] 重建列表。
//! 代际号（generation）是防串的唯一依据——发起新搜索、取消、离开搜索视图都会让它
//! 前进，之后到达的旧回复一律被拒收。

use super::app::{SearchResults, SearchTab};
use crate::models::{Platform, Song};

/// 单个平台在本次搜索里的状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceStatus {
    /// 请求已发出，还没回来
    Pending,
    Done,
    Failed(String),
    /// 没发请求（B 站未登录时跳过，与原行为一致）
    Skipped,
    /// 回来之前被用户取消（按 `/` 重新输入）
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct SourceSlot {
    pub platform: Platform,
    pub status: SourceStatus,
    pub songs: Vec<Song>,
    /// 每一页在 `songs` 里的结束下标；长度就是已经取到的页数
    pub page_ends: Vec<usize>,
    /// 后面已经没有新结果了
    pub exhausted: bool,
}

impl SourceSlot {
    fn new(platform: Platform, status: SourceStatus) -> Self {
        Self {
            platform,
            status,
            songs: Vec::new(),
            page_ends: Vec::new(),
            exhausted: false,
        }
    }

    fn page(&self, n: usize) -> &[Song] {
        let Some(&end) = self.page_ends.get(n) else {
            return &[];
        };
        let start = n.checked_sub(1).map_or(0, |prev| self.page_ends[prev]);
        &self.songs[start..end]
    }

    /// 收下一页。平台翻页时常混进前面出现过的歌，去重后什么都不剩就算到底了。
    fn push_page(&mut self, songs: Vec<Song>) {
        for song in songs {
            if !self.songs.iter().any(|s| s.id == song.id) {
                self.songs.push(song);
            }
        }
        let start = self.page_ends.last().copied().unwrap_or(0);
        self.exhausted = self.songs.len() == start;
        self.page_ends.push(self.songs.len());
    }
}

/// 后台搜索任务的回传。
#[derive(Debug)]
pub struct SearchReply {
    pub generation: u64,
    pub platform: Platform,
    pub result: Result<Vec<Song>, String>,
}

#[derive(Debug, Default)]
pub struct SearchSession {
    pub generation: u64,
    pub keyword: String,
    /// 按合并顺序排列：音乐源（优先平台在前）→ B 站
    pub sources: Vec<SourceSlot>,
}

impl SearchSession {
    /// 开始一次新搜索，返回 (代际, 需要发请求的平台)。上一轮没回来的请求随代际作废。
    ///
    /// 音乐源顺序沿用原规则：优先平台是网易云时它在前，否则（含优先 B 站）QQ 在前。
    pub fn begin(
        &mut self,
        keyword: &str,
        prefer: Platform,
        bilibili_logged_in: bool,
    ) -> (u64, Vec<Platform>) {
        self.generation += 1;
        self.keyword = keyword.to_string();
        let music = match prefer {
            Platform::Netease => [Platform::Netease, Platform::Qq],
            _ => [Platform::Qq, Platform::Netease],
        };
        self.sources = music
            .into_iter()
            .map(|platform| SourceSlot::new(platform, SourceStatus::Pending))
            .collect();
        self.sources.push(SourceSlot::new(
            Platform::Bilibili,
            if bilibili_logged_in {
                SourceStatus::Pending
            } else {
                SourceStatus::Skipped
            },
        ));
        let launch = self
            .sources
            .iter()
            .filter(|s| s.status == SourceStatus::Pending)
            .map(|s| s.platform)
            .collect();
        (self.generation, launch)
    }

    /// 给某个标签页取下一页，返回 (代际, 要请求的平台与页码)。还有平台没回来、
    /// 或都已经到底时返回空列表。第一页就失败的平台不在这里重试（重新搜索即可）。
    pub fn begin_more(&mut self, tab: SearchTab) -> (u64, Vec<(Platform, u64)>) {
        let mut launch = Vec::new();
        if !self.tab_pending(tab) {
            for slot in self.sources.iter_mut().filter(|s| in_tab(s, tab)) {
                if slot.exhausted || slot.page_ends.is_empty() {
                    continue;
                }
                slot.status = SourceStatus::Pending;
                launch.push((slot.platform, slot.page_ends.len() as u64 + 1));
            }
        }
        (self.generation, launch)
    }

    /// 收下一个平台的结果。代际不符（旧搜索的迟到回复）或该平台已不在等待
    /// （被取消）时返回 false，状态不变。
    pub fn accept(&mut self, reply: SearchReply) -> bool {
        if reply.generation != self.generation {
            return false;
        }
        let Some(slot) = self
            .sources
            .iter_mut()
            .find(|s| s.platform == reply.platform && s.status == SourceStatus::Pending)
        else {
            return false;
        };
        match reply.result {
            Ok(songs) => {
                slot.push_page(songs);
                slot.status = SourceStatus::Done;
            }
            Err(e) => slot.status = SourceStatus::Failed(e),
        }
        true
    }

    /// 取消还没回来的平台，已到的结果保留。返回是否真的取消了什么。
    pub fn cancel(&mut self) -> bool {
        self.generation += 1;
        let mut any = false;
        for slot in &mut self.sources {
            if slot.status == SourceStatus::Pending {
                slot.status = SourceStatus::Cancelled;
                any = true;
            }
        }
        any
    }

    /// 离开搜索视图：作废所有在途请求并清空结果。
    pub fn reset(&mut self) {
        self.generation += 1;
        self.keyword.clear();
        self.sources.clear();
    }

    pub fn pending(&self) -> usize {
        self.sources
            .iter()
            .filter(|s| s.status == SourceStatus::Pending)
            .count()
    }

    /// 发过请求的平台数（跳过的不算）与其中已有结论的个数。
    pub fn progress(&self) -> (usize, usize) {
        let asked = self
            .sources
            .iter()
            .filter(|s| s.status != SourceStatus::Skipped)
            .count();
        (asked - self.pending(), asked)
    }

    pub fn failed(&self) -> Vec<Platform> {
        self.sources
            .iter()
            .filter(|s| matches!(s.status, SourceStatus::Failed(_)))
            .map(|s| s.platform)
            .collect()
    }

    /// 合并出两个标签页的列表：先按页、页内按固定的平台顺序，与到达顺序无关。
    /// 慢的优先平台回来后仍排在快的平台前面；翻页的新结果总是接在列表末尾。
    pub fn results(&self) -> SearchResults {
        let mut out = SearchResults::default();
        let pages = self.sources.iter().map(|s| s.page_ends.len()).max();
        for page in 0..pages.unwrap_or(0) {
            for slot in &self.sources {
                let list = match slot.platform {
                    Platform::Bilibili => &mut out.bilibili,
                    _ => &mut out.music,
                };
                list.extend_from_slice(slot.page(page));
            }
        }
        out
    }

    /// 某个标签页下属的平台里是否还有在等的。
    pub fn tab_pending(&self, tab: SearchTab) -> bool {
        self.sources
            .iter()
            .any(|s| s.status == SourceStatus::Pending && in_tab(s, tab))
    }
}

fn in_tab(slot: &SourceSlot, tab: SearchTab) -> bool {
    (slot.platform == Platform::Bilibili) == (tab == SearchTab::Bilibili)
}

/// 默认落在有结果的标签页上：音乐优先，音乐为空而 B 站有结果才落 B 站。
pub fn default_tab(results: &SearchResults) -> SearchTab {
    if results.music.is_empty() && !results.bilibili.is_empty() {
        SearchTab::Bilibili
    } else {
        SearchTab::Music
    }
}

/// 列表被重建后光标该落在哪。
///
/// 用户手动选过（`manual`）：按 platform + id 找回原来那首——前面插进来更优先平台的
/// 结果时，光标跟着歌走而不是停在原下标上。那首歌不在新列表里就留在原下标（夹到末尾）。
/// 没手动选过：回到第一行，新到的优先平台结果直接可播。
pub fn relocate_cursor(old: &[Song], cursor: usize, new: &[Song], manual: bool) -> usize {
    if !manual {
        return 0;
    }
    old.get(cursor)
        .and_then(|sel| {
            new.iter()
                .position(|s| s.platform == sel.platform && s.id == sel.id)
        })
        .unwrap_or_else(|| cursor.min(new.len().saturating_sub(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(platform: Platform, id: &str) -> Song {
        Song {
            platform,
            id: id.into(),
            name: id.into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            cover_url: None,
        }
    }

    fn reply(generation: u64, platform: Platform, ids: &[&str]) -> SearchReply {
        SearchReply {
            generation,
            platform,
            result: Ok(ids.iter().map(|id| song(platform, id)).collect()),
        }
    }

    fn ids(songs: &[Song]) -> Vec<String> {
        songs
            .iter()
            .map(|s| format!("{}:{}", s.platform, s.id))
            .collect()
    }

    /// 快源先到就能用；慢的优先平台后到，仍然排在前面（与原来等齐再拼的顺序一致）。
    #[test]
    fn results_stream_in_but_keep_preferred_order() {
        let mut s = SearchSession::default();
        let (generation, launch) = s.begin("晴天", Platform::Qq, true);
        assert_eq!(
            launch,
            vec![Platform::Qq, Platform::Netease, Platform::Bilibili]
        );
        assert_eq!(s.pending(), 3);
        assert!(s.results().music.is_empty());

        assert!(s.accept(reply(generation, Platform::Netease, &["n1", "n2"])));
        assert_eq!(ids(&s.results().music), ["netease:n1", "netease:n2"]);
        assert_eq!(s.progress(), (1, 3));
        assert!(s.tab_pending(SearchTab::Music));

        assert!(s.accept(reply(generation, Platform::Qq, &["q1"])));
        assert_eq!(
            ids(&s.results().music),
            ["qq:q1", "netease:n1", "netease:n2"]
        );
        assert!(!s.tab_pending(SearchTab::Music));
        assert!(s.tab_pending(SearchTab::Bilibili));

        assert!(s.accept(reply(generation, Platform::Bilibili, &["BV1"])));
        assert_eq!(ids(&s.results().bilibili), ["bilibili:BV1"]);
        assert_eq!(s.pending(), 0);
    }

    #[test]
    fn preferred_platform_and_login_decide_sources() {
        let mut s = SearchSession::default();
        let (_, launch) = s.begin("k", Platform::Netease, false);
        assert_eq!(launch, vec![Platform::Netease, Platform::Qq]);
        assert_eq!(s.sources[2].status, SourceStatus::Skipped);
        assert_eq!(s.progress(), (0, 2));
        // 优先 B 站时音乐源仍按 QQ 在前
        let (_, launch) = s.begin("k", Platform::Bilibili, true);
        assert_eq!(
            launch,
            vec![Platform::Qq, Platform::Netease, Platform::Bilibili]
        );
    }

    /// 换搜索：上一轮的迟到回复不能混进新一轮的结果。
    #[test]
    fn late_reply_from_previous_search_is_rejected() {
        let mut s = SearchSession::default();
        let (old, _) = s.begin("晴天", Platform::Qq, true);
        let (new, _) = s.begin("夜曲", Platform::Qq, true);
        assert!(!s.accept(reply(old, Platform::Qq, &["旧结果"])));
        assert!(s.results().music.is_empty());
        assert_eq!(s.pending(), 3);
        assert!(s.accept(reply(new, Platform::Qq, &["新结果"])));
        assert_eq!(ids(&s.results().music), ["qq:新结果"]);
        // 同一平台重复回复（不应发生）也只收第一次
        assert!(!s.accept(reply(new, Platform::Qq, &["重复"])));
        assert_eq!(ids(&s.results().music), ["qq:新结果"]);
    }

    /// 取消：已到的结果留着，没到的标记为已取消，之后到达也不收。
    #[test]
    fn cancel_keeps_arrived_results_and_drops_the_rest() {
        let mut s = SearchSession::default();
        let (generation, _) = s.begin("晴天", Platform::Qq, true);
        assert!(s.accept(reply(generation, Platform::Qq, &["q1"])));
        assert!(s.cancel());
        assert_eq!(s.pending(), 0);
        assert_eq!(s.sources[1].status, SourceStatus::Cancelled);
        assert!(!s.accept(reply(generation, Platform::Netease, &["n1"])));
        assert_eq!(ids(&s.results().music), ["qq:q1"]);
        assert!(!s.cancel(), "没有在途请求时取消是空操作");

        // 离开搜索视图：全部清空，旧回复照样拒收
        s.reset();
        assert!(s.results().music.is_empty());
        assert!(!s.accept(reply(generation, Platform::Bilibili, &["BV1"])));
    }

    #[test]
    fn failed_source_is_reported_without_blocking_others() {
        let mut s = SearchSession::default();
        let (generation, _) = s.begin("晴天", Platform::Qq, true);
        assert!(s.accept(SearchReply {
            generation,
            platform: Platform::Qq,
            result: Err("超时".into()),
        }));
        assert!(s.accept(reply(generation, Platform::Netease, &["n1"])));
        assert_eq!(s.failed(), vec![Platform::Qq]);
        assert_eq!(ids(&s.results().music), ["netease:n1"]);
        assert_eq!(s.progress(), (2, 3));
    }

    /// 翻页：新结果接在末尾、去重；没有新歌就到底，不再请求；一页失败不丢已有结果。
    #[test]
    fn more_pages_append_and_stop_when_exhausted() {
        let mut s = SearchSession::default();
        let (generation, _) = s.begin("晴天", Platform::Qq, true);
        assert!(s.begin_more(SearchTab::Music).1.is_empty(), "首页还没回来");
        s.accept(reply(generation, Platform::Qq, &["q1", "q2"]));
        s.accept(reply(generation, Platform::Netease, &["n1"]));
        s.accept(reply(generation, Platform::Bilibili, &["BV1"]));

        let (same, launch) = s.begin_more(SearchTab::Music);
        assert_eq!(same, generation);
        assert_eq!(launch, vec![(Platform::Qq, 2), (Platform::Netease, 2)]);
        assert!(s.begin_more(SearchTab::Music).1.is_empty(), "不重复请求");
        // 网易云先到，QQ 后到且混进了重复的歌
        s.accept(reply(generation, Platform::Netease, &["n2"]));
        s.accept(reply(generation, Platform::Qq, &["q2", "q3"]));
        assert_eq!(
            ids(&s.results().music),
            ["qq:q1", "qq:q2", "netease:n1", "qq:q3", "netease:n2"]
        );

        // QQ 到底了，网易云这一页失败：下次只再试网易云的同一页
        s.begin_more(SearchTab::Music);
        s.accept(reply(generation, Platform::Qq, &["q1"]));
        s.accept(SearchReply {
            generation,
            platform: Platform::Netease,
            result: Err("超时".into()),
        });
        assert_eq!(s.results().music.len(), 5);
        assert_eq!(
            s.begin_more(SearchTab::Music).1,
            vec![(Platform::Netease, 3)]
        );
    }

    #[test]
    fn default_tab_prefers_music() {
        let mut r = SearchResults::default();
        assert_eq!(default_tab(&r), SearchTab::Music);
        r.bilibili.push(song(Platform::Bilibili, "BV1"));
        assert_eq!(default_tab(&r), SearchTab::Bilibili);
        r.music.push(song(Platform::Qq, "q1"));
        assert_eq!(default_tab(&r), SearchTab::Music);
    }

    /// 手动选中的歌按 platform + id 跟随，不按下标。
    #[test]
    fn manual_selection_follows_the_song_not_the_index() {
        let old = vec![song(Platform::Netease, "n1"), song(Platform::Netease, "n2")];
        let new = vec![
            song(Platform::Qq, "q1"),
            song(Platform::Qq, "q2"),
            song(Platform::Netease, "n1"),
            song(Platform::Netease, "n2"),
        ];
        // 选在 n2（下标 1）→ 重建后仍在 n2（下标 3）
        assert_eq!(relocate_cursor(&old, 1, &new, true), 3);
        // 没手动选过：回到首行，优先平台的第一条直接可播
        assert_eq!(relocate_cursor(&old, 1, &new, false), 0);
        // 同 id 不同平台不算同一首
        let other = vec![song(Platform::Qq, "n2")];
        assert_eq!(relocate_cursor(&old, 1, &other, true), 0);
        // 原来那首不在了：留在原下标并夹到末尾；空列表归 0
        assert_eq!(relocate_cursor(&old, 1, &new[..1], true), 0);
        assert_eq!(relocate_cursor(&old, 1, &[], true), 0);
        assert_eq!(relocate_cursor(&[], 0, &new, true), 0);
    }
}
