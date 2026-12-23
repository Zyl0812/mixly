use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::fsutil::{write_atomic, FileLock};
use crate::models::{PlayMode, Playlist, Song};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlaylistIndex {
    playlists: Vec<PlaylistMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlaylistMeta {
    id: String,
    name: String,
    file: String,
}

/// 歌单存储：`index.json` + 每个歌单一个 JSON。
///
/// CLI 和 TUI 可能同时开着：每次「读 - 改 - 写」都在 `.lock` 的独占锁里完成，
/// 每个文件都是原子替换；读取不加锁，看到的总是某个完整版本。
pub struct PlaylistStore {
    dir: PathBuf,
    index_path: PathBuf,
}

/// [`PlaylistStore::load_all`] 的结果：能读的歌单 + 读不出来的（名字与原因）。
#[derive(Debug, Default)]
pub struct LoadedPlaylists {
    pub playlists: Vec<Playlist>,
    pub broken: Vec<BrokenPlaylist>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenPlaylist {
    pub name: String,
    pub path: PathBuf,
    pub error: String,
}

impl PlaylistStore {
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        let index_path = dir.join("index.json");
        let store = Self { dir, index_path };
        let _lock = store.lock()?;
        if !store.index_path.exists() {
            store.write_index(&PlaylistIndex {
                playlists: Vec::new(),
            })?;
        }
        Ok(store)
    }

    fn lock(&self) -> Result<FileLock> {
        FileLock::acquire(&self.dir.join(".lock"))
    }

    fn read_index(&self) -> Result<PlaylistIndex> {
        let text = fs::read_to_string(&self.index_path)
            .with_context(|| format!("read {}", self.index_path.display()))?;
        serde_json::from_str(&text).context("parse playlist index")
    }

    fn write_index(&self, index: &PlaylistIndex) -> Result<()> {
        let text = serde_json::to_string_pretty(index)?;
        write_atomic(&self.index_path, text.as_bytes())
    }

    fn playlist_path(&self, file: &str) -> PathBuf {
        self.dir.join(file)
    }

    /// 索引文件的修改标记。任何一次写歌单都会重写索引，所以它变了就说明有人改过
    /// （可能是另一个进程），调用方据此决定要不要重新读取。
    pub fn revision(&self) -> Option<(SystemTime, u64)> {
        let meta = fs::metadata(&self.index_path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    /// 读取全部歌单。单个文件损坏不影响其它歌单，但会列进 `broken`，不会悄悄消失。
    pub fn load_all(&self) -> Result<LoadedPlaylists> {
        let index = self.read_index()?;
        let mut out = LoadedPlaylists::default();
        for meta in index.playlists {
            let path = self.playlist_path(&meta.file);
            match self.load_file(&path) {
                Ok(pl) => out.playlists.push(pl),
                // 不加锁读：读完索引后歌单刚好被另一个进程删掉，不算损坏
                Err(_) if !path.exists() && !self.indexed(&meta.id) => {}
                Err(e) => {
                    warn!(name = %meta.name, path = %path.display(), error = %format!("{e:#}"), "歌单读取失败");
                    out.broken.push(BrokenPlaylist {
                        name: meta.name,
                        path,
                        error: format!("{e:#}"),
                    });
                }
            }
        }
        Ok(out)
    }

    pub fn list(&self) -> Result<Vec<Playlist>> {
        Ok(self.load_all()?.playlists)
    }

    fn indexed(&self, id: &str) -> bool {
        self.read_index()
            .is_ok_and(|index| index.playlists.iter().any(|m| m.id == id))
    }

    fn load_file(&self, path: &Path) -> Result<Playlist> {
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
    }

    /// 调用方必须已持有 [`Self::lock`]。
    fn save_playlist(&self, pl: &Playlist) -> Result<()> {
        let file = format!("{}.json", pl.id);
        let path = self.playlist_path(&file);
        let text = serde_json::to_string_pretty(pl)?;
        write_atomic(&path, text.as_bytes())?;

        let mut index = self.read_index()?;
        if let Some(m) = index.playlists.iter_mut().find(|m| m.id == pl.id) {
            m.name = pl.name.clone();
            m.file = file;
        } else {
            index.playlists.push(PlaylistMeta {
                id: pl.id.clone(),
                name: pl.name.clone(),
                file,
            });
        }
        self.write_index(&index)?;
        Ok(())
    }

    pub fn create(&self, name: &str) -> Result<Playlist> {
        self.create_with(name, Vec::new())
    }

    /// 存下导入的歌单。同名歌单已存在时加序号：按名字查找只会命中第一个，重名会找不到新的。
    pub fn import(&self, name: &str, songs: Vec<Song>) -> Result<Playlist> {
        let name = match name.trim() {
            "" => "导入的歌单",
            name => name,
        };
        let mut unique = name.to_string();
        let mut n = 2;
        while self.find(&unique).is_ok() {
            unique = format!("{name} ({n})");
            n += 1;
        }
        self.create_with(&unique, songs)
    }

    /// 新建歌单并一次写入全部歌曲（导入在线歌单用，不逐首改写文件）。
    pub fn create_with(&self, name: &str, songs: Vec<Song>) -> Result<Playlist> {
        let now = now_ts();
        let pl = Playlist {
            id: Uuid::new_v4().to_string(),
            name: name.to_string(),
            songs,
            created_at: now,
            updated_at: now,
        };
        let _lock = self.lock()?;
        self.save_playlist(&pl)?;
        Ok(pl)
    }

    pub fn find(&self, id_or_name: &str) -> Result<Playlist> {
        let index = self.read_index()?;
        let meta = index
            .playlists
            .iter()
            .find(|m| m.id == id_or_name || m.name.eq_ignore_ascii_case(id_or_name))
            .with_context(|| format!("playlist not found: {id_or_name}"))?;
        self.load_file(&self.playlist_path(&meta.file))
    }

    pub fn delete(&self, id_or_name: &str) -> Result<()> {
        let _lock = self.lock()?;
        let mut index = self.read_index()?;
        let pos = index
            .playlists
            .iter()
            .position(|m| m.id == id_or_name || m.name.eq_ignore_ascii_case(id_or_name))
            .with_context(|| format!("playlist not found: {id_or_name}"))?;
        let meta = index.playlists.remove(pos);
        let path = self.playlist_path(&meta.file);
        // 先摘索引再删文件：中途失败最多留个孤儿文件，不会出现「索引指向空」
        self.write_index(&index)?;
        let _ = fs::remove_file(path);
        Ok(())
    }

    pub fn rename(&self, id_or_name: &str, new_name: &str) -> Result<Playlist> {
        let _lock = self.lock()?;
        let mut pl = self.find(id_or_name)?;
        pl.name = new_name.to_string();
        pl.updated_at = now_ts();
        self.save_playlist(&pl)?;
        Ok(pl)
    }

    pub fn add_song(&self, id_or_name: &str, song: Song) -> Result<Playlist> {
        self.add_songs(id_or_name, vec![song])
    }

    /// 一次加入多首（整个 B 站视频的全部分 P），只写一次文件。
    pub fn add_songs(&self, id_or_name: &str, songs: Vec<Song>) -> Result<Playlist> {
        let _lock = self.lock()?;
        let mut pl = self.find(id_or_name)?;
        pl.songs.extend(songs);
        pl.updated_at = now_ts();
        self.save_playlist(&pl)?;
        Ok(pl)
    }

    /// 将播放时识别到的专辑补回所有同平台、同 ID 的歌单条目。
    /// 只填空值，不覆盖用户已保存的专辑名。
    pub fn backfill_album(&self, song: &Song) -> Result<bool> {
        let Some(album) = song
            .album
            .as_deref()
            .map(str::trim)
            .filter(|album| !album.is_empty())
        else {
            return Ok(false);
        };

        let _lock = self.lock()?;
        let index = self.read_index()?;
        let mut updated = false;
        for meta in index.playlists {
            let mut pl = self.load_file(&self.playlist_path(&meta.file))?;
            let mut changed = false;
            for stored in &mut pl.songs {
                let missing = stored
                    .album
                    .as_deref()
                    .map(str::trim)
                    .filter(|album| !album.is_empty())
                    .is_none();
                if missing && stored.platform == song.platform && stored.id == song.id {
                    stored.album = Some(album.to_owned());
                    changed = true;
                }
            }
            if changed {
                pl.updated_at = now_ts();
                self.save_playlist(&pl)?;
                updated = true;
            }
        }
        Ok(updated)
    }

    pub fn remove_at(&self, id_or_name: &str, index: usize) -> Result<Playlist> {
        let _lock = self.lock()?;
        let mut pl = self.find(id_or_name)?;
        if index >= pl.songs.len() {
            bail!("index {index} out of range (len={})", pl.songs.len());
        }
        pl.songs.remove(index);
        pl.updated_at = now_ts();
        self.save_playlist(&pl)?;
        Ok(pl)
    }

    /// 删除界面上选中的那首歌。`index` 是界面看到的下标，磁盘上的歌单可能已被另一个
    /// 进程改过，所以按 `expected` 核对：对不上就找离得最近的同一首，找不到则拒绝。
    pub fn remove_song(&self, id: &str, index: usize, expected: &Song) -> Result<Playlist> {
        let _lock = self.lock()?;
        let mut pl = self.find(id)?;
        let at = locate_song(&pl.songs, index, expected)
            .with_context(|| format!("歌单已被其他程序修改，里面没有「{}」了", expected.name))?;
        pl.songs.remove(at);
        pl.updated_at = now_ts();
        self.save_playlist(&pl)?;
        Ok(pl)
    }

    /// 把选中的歌上移（`delta < 0`）/ 下移，核对规则同 [`Self::remove_song`]。
    /// 返回新歌单和这首歌的新下标；已经到顶 / 到底时下标不变。
    pub fn shift_song(
        &self,
        id: &str,
        index: usize,
        expected: &Song,
        delta: i32,
    ) -> Result<(Playlist, usize)> {
        let _lock = self.lock()?;
        let mut pl = self.find(id)?;
        let from = locate_song(&pl.songs, index, expected)
            .with_context(|| format!("歌单已被其他程序修改，里面没有「{}」了", expected.name))?;
        let to = from
            .saturating_add_signed(delta as isize)
            .min(pl.songs.len() - 1);
        if from != to {
            let song = pl.songs.remove(from);
            pl.songs.insert(to, song);
            pl.updated_at = now_ts();
            self.save_playlist(&pl)?;
        }
        Ok((pl, to))
    }

    pub fn reorder(&self, id_or_name: &str, from: usize, to: usize) -> Result<Playlist> {
        let _lock = self.lock()?;
        let mut pl = self.find(id_or_name)?;
        let len = pl.songs.len();
        if len == 0 {
            bail!("歌单为空，无法调序");
        }
        if from >= len || to >= len {
            bail!(
                "调序下标越界：from={from} to={to}，歌单共 {len} 首（下标 0..{}）",
                len - 1
            );
        }
        if from == to {
            return Ok(pl);
        }
        let song = pl.songs.remove(from);
        pl.songs.insert(to, song);
        pl.updated_at = now_ts();
        self.save_playlist(&pl)?;
        Ok(pl)
    }
}

/// 在 `songs` 里找 `expected`：优先原下标，否则取离它最近的同平台同 ID 条目。
pub(crate) fn locate_song(songs: &[Song], index: usize, expected: &Song) -> Option<usize> {
    songs
        .iter()
        .enumerate()
        .filter(|(_, s)| s.platform == expected.platform && s.id == expected.id)
        .map(|(i, _)| i)
        .min_by_key(|i| i.abs_diff(index))
}

fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Fisher–Yates 打乱，时间种子 LCG（免 rand 依赖）。CLI 歌单与队列洗牌共用。
pub fn shuffle<T>(items: &mut [T]) {
    if items.len() < 2 {
        return;
    }
    let mut state = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(1);
    for i in (1..items.len()).rev() {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let j = (state as usize) % (i + 1);
        items.swap(i, j);
    }
}

/// In-process play queue: one track loaded at a time via relay.
#[derive(Debug, Clone, Default)]
pub struct PlayQueue {
    pub songs: Vec<Song>,
    pub index: usize,
    pub mode: PlayMode,
    shuffle_order: Vec<usize>,
}

impl PlayQueue {
    pub fn from_songs(songs: Vec<Song>) -> Self {
        let mut q = Self {
            songs,
            index: 0,
            mode: PlayMode::Sequential,
            shuffle_order: Vec::new(),
        };
        q.rebuild_shuffle();
        q
    }

    pub fn current(&self) -> Option<&Song> {
        self.songs.get(self.index)
    }

    /// 预览「切歌后」会播的下一首（不修改队列）。
    /// 单曲循环 / 仅一首的列表循环返回 `None`（无需预取自己）。
    pub fn peek_next(&self) -> Option<&Song> {
        if self.songs.is_empty() {
            return None;
        }
        match self.mode {
            PlayMode::LoopOne => None,
            PlayMode::Sequential => {
                if self.index + 1 < self.songs.len() {
                    self.songs.get(self.index + 1)
                } else {
                    None
                }
            }
            PlayMode::LoopAll => {
                if self.songs.len() == 1 {
                    None
                } else {
                    self.songs.get((self.index + 1) % self.songs.len())
                }
            }
            PlayMode::Shuffle => {
                if self.songs.len() == 1 {
                    return None;
                }
                if let Some(pos) = self.shuffle_order.iter().position(|&i| i == self.index) {
                    let next_pos = (pos + 1) % self.shuffle_order.len();
                    let next_idx = self.shuffle_order[next_pos];
                    self.songs.get(next_idx)
                } else {
                    self.songs.get((self.index + 1) % self.songs.len())
                }
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.songs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.songs.len()
    }

    fn rebuild_shuffle(&mut self) {
        self.shuffle_order = (0..self.songs.len()).collect();
        shuffle(&mut self.shuffle_order);
    }

    pub fn set_mode(&mut self, mode: PlayMode) {
        self.mode = mode;
        if mode == PlayMode::Shuffle {
            self.rebuild_shuffle();
        }
    }

    pub fn cycle_mode(&mut self) {
        self.set_mode(self.mode.next());
    }

    /// Advance after eof. Returns false if queue should stop.
    pub fn advance(&mut self) -> bool {
        if self.songs.is_empty() {
            return false;
        }
        match self.mode {
            PlayMode::LoopOne => true,
            PlayMode::Sequential => {
                if self.index + 1 < self.songs.len() {
                    self.index += 1;
                    true
                } else {
                    false
                }
            }
            PlayMode::LoopAll => {
                self.index = (self.index + 1) % self.songs.len();
                true
            }
            PlayMode::Shuffle => {
                // next in shuffle order
                if let Some(pos) = self.shuffle_order.iter().position(|&i| i == self.index) {
                    let next_pos = (pos + 1) % self.shuffle_order.len();
                    self.index = self.shuffle_order[next_pos];
                    true
                } else {
                    self.index = 0;
                    true
                }
            }
        }
    }

    pub fn next_manual(&mut self) -> bool {
        if self.songs.is_empty() {
            return false;
        }
        match self.mode {
            PlayMode::Shuffle => {
                if let Some(pos) = self.shuffle_order.iter().position(|&i| i == self.index) {
                    self.index = self.shuffle_order[(pos + 1) % self.shuffle_order.len()];
                } else {
                    self.index = (self.index + 1) % self.songs.len();
                }
            }
            _ => {
                self.index = (self.index + 1) % self.songs.len();
            }
        }
        true
    }

    pub fn prev_manual(&mut self) -> bool {
        if self.songs.is_empty() {
            return false;
        }
        match self.mode {
            PlayMode::Shuffle => {
                if let Some(pos) = self.shuffle_order.iter().position(|&i| i == self.index) {
                    let prev = if pos == 0 {
                        self.shuffle_order.len() - 1
                    } else {
                        pos - 1
                    };
                    self.index = self.shuffle_order[prev];
                } else if self.index == 0 {
                    self.index = self.songs.len() - 1;
                } else {
                    self.index -= 1;
                }
            }
            _ => {
                if self.index == 0 {
                    self.index = self.songs.len() - 1;
                } else {
                    self.index -= 1;
                }
            }
        }
        true
    }

    pub fn jump(&mut self, index: usize) -> bool {
        if index < self.songs.len() {
            self.index = index;
            true
        } else {
            false
        }
    }

    /// 插到当前曲之后，下一首就播（随机模式下也是）。队列为空时直接成为队列。
    pub fn insert_next(&mut self, songs: Vec<Song>) {
        if self.songs.is_empty() {
            return self.push(songs);
        }
        let (at, n) = (self.index + 1, songs.len());
        self.songs.splice(at..at, songs);
        for i in &mut self.shuffle_order {
            if *i >= at {
                *i += n;
            }
        }
        let pos = self
            .shuffle_order
            .iter()
            .position(|&i| i == self.index)
            .map_or(self.shuffle_order.len(), |p| p + 1);
        self.shuffle_order.splice(pos..pos, at..at + n);
    }

    /// 追加到队尾（随机模式下排在本轮最后）。
    pub fn push(&mut self, songs: Vec<Song>) {
        let start = self.songs.len();
        self.songs.extend(songs);
        self.shuffle_order.extend(start..self.songs.len());
    }

    /// 用补全后的元数据覆盖当前曲（播放时 enrich 后写回队列，供 UI 展示）。
    /// 当前选中的整段视频在后台解析为多 P，保留下标和其余歌单曲目。
    pub(crate) fn expand_current(&mut self, parts: Vec<Song>) {
        if self.current().is_some() && !parts.is_empty() {
            self.songs.splice(self.index..=self.index, parts);
            self.rebuild_shuffle();
        }
    }

    pub fn update_current(&mut self, song: Song) {
        if let Some(slot) = self.songs.get_mut(self.index) {
            *slot = song;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Platform;
    use tempfile::tempdir;

    #[test]
    fn expanding_current_track_preserves_its_position_and_following_tracks() {
        let mut queue =
            PlayQueue::from_songs(["before", "video", "after"].map(sample_song).to_vec());
        queue.jump(1);
        queue.expand_current(vec![sample_song("p1"), sample_song("p2")]);
        assert_eq!(queue.current().unwrap().id, "p1");
        for id in ["p2", "after"] {
            assert!(queue.advance());
            assert_eq!(queue.current().unwrap().id, id);
        }
        assert!(!queue.advance());
    }

    fn sample_song(id: &str) -> Song {
        Song {
            platform: Platform::Netease,
            id: id.into(),
            name: format!("Song {id}"),
            artists: vec!["A".into()],
            album: None,
            duration_ms: None,
            cover_url: None,
        }
    }

    #[test]
    fn playlist_crud_roundtrip() {
        let dir = tempdir().unwrap();
        let store = PlaylistStore::new(dir.path()).unwrap();
        let pl = store.create("Mix").unwrap();
        assert_eq!(pl.name, "Mix");
        store.add_song(&pl.id, sample_song("1")).unwrap();
        store.add_song("Mix", sample_song("2")).unwrap();
        let loaded = store.find("Mix").unwrap();
        assert_eq!(loaded.songs.len(), 2);
        store.remove_at("Mix", 0).unwrap();
        let loaded = store.find(&pl.id).unwrap();
        assert_eq!(loaded.songs.len(), 1);
        assert_eq!(loaded.songs[0].id, "2");
        store.rename("Mix", "Mixed").unwrap();
        assert_eq!(store.find(&pl.id).unwrap().name, "Mixed");
        store.delete(&pl.id).unwrap();
        assert!(store.find(&pl.id).is_err());
    }

    fn ids(pl: &Playlist) -> Vec<&str> {
        pl.songs.iter().map(|s| s.id.as_str()).collect()
    }

    /// 界面下标过期（另一个进程删过 / 调过序）时，删的仍是选中的那首。
    #[test]
    fn stale_index_never_touches_another_song() {
        let dir = tempdir().unwrap();
        let store = PlaylistStore::new(dir.path()).unwrap();
        let songs = ["1", "2", "3", "4"].map(sample_song).to_vec();
        let pl = store.create_with("Mix", songs).unwrap();
        // 另一个进程删掉第一首；界面仍以为「3」在下标 2
        PlaylistStore::new(dir.path())
            .unwrap()
            .remove_at("Mix", 0)
            .unwrap();
        let after = store.remove_song(&pl.id, 2, &sample_song("3")).unwrap();
        assert_eq!(ids(&after), ["2", "4"]);
        // 已经不在歌单里：拒绝，歌单不变
        assert!(store.remove_song(&pl.id, 0, &sample_song("1")).is_err());
        assert_eq!(ids(&store.find("Mix").unwrap()), ["2", "4"]);

        let (after, at) = store.shift_song(&pl.id, 3, &sample_song("4"), -1).unwrap();
        assert_eq!((ids(&after), at), (vec!["4", "2"], 0));
        let (_, at) = store.shift_song(&pl.id, 0, &sample_song("4"), -1).unwrap();
        assert_eq!(at, 0, "到顶不动");
    }

    #[test]
    fn duplicate_songs_resolve_to_the_nearest_entry() {
        let songs = ["1", "2", "1", "3"].map(sample_song);
        assert_eq!(locate_song(&songs, 2, &sample_song("1")), Some(2));
        assert_eq!(locate_song(&songs, 0, &sample_song("1")), Some(0));
        assert_eq!(locate_song(&songs, 9, &sample_song("1")), Some(2));
        assert_eq!(locate_song(&songs, 0, &sample_song("9")), None);
    }

    #[test]
    fn imported_playlist_gets_a_unique_name() {
        let dir = tempdir().unwrap();
        let store = PlaylistStore::new(dir.path()).unwrap();
        for expected in ["夜里", "夜里 (2)", "夜里 (3)"] {
            let pl = store.import(" 夜里 ", vec![sample_song("1")]).unwrap();
            assert_eq!(pl.name, expected);
            assert_eq!(store.find(expected).unwrap().id, pl.id);
        }
        assert_eq!(store.import("", vec![]).unwrap().name, "导入的歌单");
    }

    /// 多个写入方同时加歌，一首都不能丢。
    #[test]
    fn concurrent_writers_do_not_lose_updates() {
        let dir = tempdir().unwrap();
        let pl = PlaylistStore::new(dir.path())
            .unwrap()
            .create("Mix")
            .unwrap();
        std::thread::scope(|scope| {
            for t in 0..4 {
                let (dir, id) = (dir.path(), pl.id.as_str());
                scope.spawn(move || {
                    let store = PlaylistStore::new(dir).unwrap();
                    for i in 0..10 {
                        store
                            .add_song(id, sample_song(&format!("{t}-{i}")))
                            .unwrap();
                        assert!(store.load_all().unwrap().broken.is_empty());
                    }
                });
            }
        });
        let store = PlaylistStore::new(dir.path()).unwrap();
        assert_eq!(store.find("Mix").unwrap().songs.len(), 40);
    }

    #[test]
    fn broken_playlist_is_reported_and_revision_tracks_writes() {
        let dir = tempdir().unwrap();
        let store = PlaylistStore::new(dir.path()).unwrap();
        let bad = store.create("坏的").unwrap();
        let before = store.revision().unwrap();
        store.create("好的").unwrap();
        assert_ne!(store.revision().unwrap(), before);
        fs::write(dir.path().join(format!("{}.json", bad.id)), "{半截").unwrap();
        let loaded = store.load_all().unwrap();
        assert_eq!(loaded.playlists.len(), 1);
        assert_eq!(loaded.broken.len(), 1);
        assert_eq!(loaded.broken[0].name, "坏的");
    }

    #[test]
    fn mixed_playlist_roundtrips_all_platforms() {
        // 三在线平台 + 本地文件混合歌单，往返一致
        let dir = tempdir().unwrap();
        let store = PlaylistStore::new(dir.path()).unwrap();
        let pl = store.create("混排").unwrap();
        store
            .add_song(
                &pl.id,
                Song {
                    platform: Platform::Qq,
                    id: "0039MnYb0qxYhV".into(),
                    name: "晴天".into(),
                    artists: vec!["周杰伦".into()],
                    album: Some("叶惠美".into()),
                    duration_ms: Some(269_000),
                    cover_url: None,
                },
            )
            .unwrap();
        store
            .add_song(
                &pl.id,
                Song {
                    platform: Platform::Netease,
                    id: "347230".into(),
                    name: "海阔天空".into(),
                    artists: vec!["Beyond".into()],
                    album: None,
                    duration_ms: None,
                    cover_url: None,
                },
            )
            .unwrap();
        store
            .add_song(
                &pl.id,
                Song {
                    platform: Platform::Bilibili,
                    id: "BV1xx411c7mD:p2".into(),
                    name: "晴天（P2）".into(),
                    artists: vec!["某某UP".into()],
                    album: Some("音乐".into()),
                    duration_ms: Some(225_000),
                    cover_url: None,
                },
            )
            .unwrap();
        store
            .add_song(
                &pl.id,
                Song {
                    platform: Platform::Local,
                    id: "D:\\music\\demo.flac".into(),
                    name: "demo".into(),
                    artists: vec!["本地".into()],
                    album: Some("本地文件".into()),
                    duration_ms: None,
                    cover_url: None,
                },
            )
            .unwrap();

        let loaded = store.find("混排").unwrap();
        assert_eq!(loaded.songs.len(), 4);
        let platforms: Vec<Platform> = loaded.songs.iter().map(|s| s.platform).collect();
        assert_eq!(
            platforms,
            vec![
                Platform::Qq,
                Platform::Netease,
                Platform::Bilibili,
                Platform::Local
            ]
        );
        let bili = &loaded.songs[2];
        assert_eq!(bili.id, "BV1xx411c7mD:p2");
        assert_eq!(bili.name, "晴天（P2）");
    }

    #[test]
    fn playback_backfills_album_without_overwriting_existing_value() {
        let dir = tempdir().unwrap();
        let store = PlaylistStore::new(dir.path()).unwrap();
        let pl = store.create("Mix").unwrap();
        store.add_song(&pl.id, sample_song("1")).unwrap();
        let mut existing = sample_song("1");
        existing.album = Some("手动专辑".into());
        store.add_song(&pl.id, existing).unwrap();

        let mut enriched = sample_song("1");
        enriched.album = Some("在线专辑".into());
        assert!(store.backfill_album(&enriched).unwrap());

        let loaded = store.find(&pl.id).unwrap();
        assert_eq!(loaded.songs[0].album.as_deref(), Some("在线专辑"));
        assert_eq!(loaded.songs[1].album.as_deref(), Some("手动专辑"));
        assert!(!store.backfill_album(&enriched).unwrap());
    }

    #[test]
    fn queue_sequential_advance() {
        let mut q = PlayQueue::from_songs(vec![sample_song("a"), sample_song("b")]);
        assert_eq!(q.current().unwrap().id, "a");
        assert!(q.advance());
        assert_eq!(q.current().unwrap().id, "b");
        assert!(!q.advance());
    }

    fn queue_ids(q: &PlayQueue) -> Vec<&str> {
        q.songs.iter().map(|s| s.id.as_str()).collect()
    }

    #[test]
    fn insert_next_plays_right_after_current_in_every_mode() {
        for mode in PlayMode::ALL {
            let mut q = PlayQueue::from_songs(["0", "1", "2", "3"].map(sample_song).to_vec());
            q.jump(1);
            q.set_mode(mode);
            q.insert_next(vec![sample_song("a"), sample_song("b")]);
            assert_eq!(queue_ids(&q), ["0", "1", "a", "b", "2", "3"]);
            assert_eq!(q.current().unwrap().id, "1");
            assert!(q.next_manual());
            assert_eq!(q.current().unwrap().id, "a", "{mode:?}");
            assert!(q.next_manual());
            assert_eq!(q.current().unwrap().id, "b", "{mode:?}");
        }
    }

    #[test]
    fn push_appends_and_shuffle_still_visits_everything_once() {
        let mut q = PlayQueue::default();
        q.insert_next(vec![sample_song("0")]);
        q.set_mode(PlayMode::Shuffle);
        q.push(vec![sample_song("1"), sample_song("2")]);
        q.insert_next(vec![sample_song("3")]);
        let mut seen: Vec<String> = (0..4)
            .map(|_| {
                let id = q.current().unwrap().id.clone();
                q.advance();
                id
            })
            .collect();
        assert_eq!(seen[..2], ["0", "3"]);
        seen.sort();
        assert_eq!(seen, ["0", "1", "2", "3"]);
    }

    #[test]
    fn peek_next_sequential() {
        let q = PlayQueue::from_songs(vec![sample_song("a"), sample_song("b")]);
        assert_eq!(q.peek_next().unwrap().id, "b");
        let mut q = q;
        q.advance();
        assert!(q.peek_next().is_none());
    }

    #[test]
    fn shuffle_songs_preserves_members() {
        let mut songs = vec![
            sample_song("a"),
            sample_song("b"),
            sample_song("c"),
            sample_song("d"),
        ];
        let before: std::collections::HashSet<_> = songs.iter().map(|s| s.id.clone()).collect();
        shuffle(&mut songs);
        let after: std::collections::HashSet<_> = songs.iter().map(|s| s.id.clone()).collect();
        assert_eq!(before, after);
        assert_eq!(songs.len(), 4);
    }

    #[test]
    fn playlist_reorder_moves_song() {
        let dir = tempdir().unwrap();
        let store = PlaylistStore::new(dir.path()).unwrap();
        let pl = store.create("Ord").unwrap();
        store.add_song(&pl.id, sample_song("a")).unwrap();
        store.add_song(&pl.id, sample_song("b")).unwrap();
        store.add_song(&pl.id, sample_song("c")).unwrap();
        // a b c → move index 2 to 0 → c a b
        let pl = store.reorder(&pl.id, 2, 0).unwrap();
        assert_eq!(
            pl.songs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["c", "a", "b"]
        );
        // move 1 (a) to 2 → c b a
        let pl = store.reorder("Ord", 1, 2).unwrap();
        assert_eq!(
            pl.songs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["c", "b", "a"]
        );
    }
}
