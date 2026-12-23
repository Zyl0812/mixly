//! 歌单操作：加歌、删歌、调序，以及歌单的新建 / 重命名 / 删除。

use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;

use super::app::{App, BgMsg, FocusPane, InputMode, TuiDeps};
use crate::api::OnlinePlaylist;
use crate::models::Song;
use crate::playlist::{locate_song, PlaylistStore};

/// 重新读取歌单，光标按歌单 id 和选中的歌跟随，不因为列表变化而跳走。
pub(super) fn reload_playlists(app: &mut App, store: &PlaylistStore) {
    app.playlists_revision = store.revision();
    let loaded = match store.load_all() {
        Ok(loaded) => loaded,
        Err(e) => {
            // 保留界面上已有的内容，别让用户以为歌单没了
            app.error = Some(format!("歌单读取失败: {e:#}"));
            return;
        }
    };
    if let Some(bad) = loaded.broken.first() {
        app.error = Some(format!(
            "歌单「{}」读取失败，文件仍在 {}",
            bad.name,
            bad.path.display()
        ));
    }
    let old = app.playlists.get(app.playlist_cursor);
    let selected = old.map(|p| p.id.clone());
    let song = old.and_then(|p| p.songs.get(app.song_cursor)).cloned();
    app.playlists = loaded.playlists;
    let found = selected.and_then(|id| app.playlists.iter().position(|p| p.id == id));
    if found.is_none() {
        app.song_cursor = 0;
    }
    app.playlist_cursor = found.unwrap_or_else(|| {
        app.playlist_cursor
            .min(app.playlists.len().saturating_sub(1))
    });
    let songs = app
        .playlists
        .get(app.playlist_cursor)
        .map_or(&[][..], |p| &p.songs);
    app.song_cursor = song
        .and_then(|song| locate_song(songs, app.song_cursor, &song))
        .unwrap_or_else(|| app.song_cursor.min(songs.len().saturating_sub(1)));
}

/// 别的进程（通常是 agent 调的 CLI）改过歌单就跟着刷新。
/// 浮层或输入框开着时先不动：它们正按下标指着某个歌单，等关掉再刷新。
pub(super) fn sync_playlists(app: &mut App, store: &PlaylistStore) {
    let editing = app.context_menu.is_some()
        || !app.pending_add.is_empty()
        || app.input_mode != InputMode::Normal;
    if !editing && store.revision() != app.playlists_revision {
        reload_playlists(app, store);
    }
}

/// a：把待加入的歌曲暂存起来并弹出歌单选择浮层（打开即持焦点）。
pub(super) fn open_add_picker(app: &mut App, songs: Vec<Song>) {
    if app.playlists.is_empty() || songs.is_empty() {
        app.status_message = "还没有歌单，无法加入".into();
        return;
    }
    let n = songs.len();
    app.pending_add = songs;
    // 默认停在当前歌单上，多数情况下就是要加到这里
    app.add_picker_cursor = app.playlist_cursor.min(app.playlists.len() - 1);
    app.status_message = if n > 1 {
        format!("选择歌单（{n} 首）：j/k 移动，Enter 确认，Esc 取消")
    } else {
        "选择歌单：j/k 移动，Enter 确认，Esc 取消".into()
    };
}

pub(super) fn close_add_picker(app: &mut App) {
    app.pending_add.clear();
    app.add_picker_cursor = 0;
}

/// 浮层里按 Enter：把暂存的歌曲加进选中的歌单。
pub(super) fn confirm_add_picker(app: &mut App, deps: &TuiDeps) {
    // 取走待加入列表 = 关闭浮层
    let songs = std::mem::take(&mut app.pending_add);
    let idx = app.add_picker_cursor;
    app.add_picker_cursor = 0;
    add_songs_to_playlist(app, deps, idx, songs);
}

/// 一组歌曲加入指定歌单并刷新本地缓存的歌单列表。
fn add_songs_to_playlist(app: &mut App, deps: &TuiDeps, pl_idx: usize, songs: Vec<Song>) {
    let Some(pl) = app.playlists.get(pl_idx) else {
        app.status_message = "没有选中的歌单".into();
        return;
    };
    let total = songs.len();
    let pl_id = pl.id.clone();
    let pl_name = pl.name.clone();
    if let Err(e) = deps.store.add_songs(&pl_id, songs) {
        app.error = Some(format!("加入歌单失败: {e:#}"));
        return;
    }
    reload_playlists(app, &deps.store);
    app.status_message = if total <= 1 {
        format!("已加入歌单「{pl_name}」")
    } else {
        format!("已把 {total} P 加入歌单「{pl_name}」")
    };
}

/// 鼠标左键分发。顺序：浮层（最顶层优先；有浮层但没点中任何一个 = 点外部，
/// 关闭最顶层浮层，点击不穿透）→ ▶/⏸ → 音量格 → 进度条（按下即 seek 并进拖拽态）
/// → 歌单标签 → 主列表（单击选中、双击播放）。
/// d：删除当前歌单里选中的歌。搜索态无效（删搜索结果没有意义）。
/// 光标跟随：删掉最后一行就上移一位；播放队列是独立快照，不受影响。
pub(super) fn delete_selected_song(app: &mut App, deps: &TuiDeps) {
    if app.focus != FocusPane::Songs {
        app.status_message = "搜索结果不能删除，Esc 返回歌单后再按 d".into();
        return;
    }
    let Some(pl) = app.playlists.get(app.playlist_cursor) else {
        app.status_message = "没有选中的歌单".into();
        return;
    };
    let idx = app.song_cursor;
    let Some(song) = pl.songs.get(idx) else {
        return;
    };
    let song = song.clone();
    let pl_id = pl.id.clone();
    match deps.store.remove_song(&pl_id, idx, &song) {
        Ok(after) => {
            reload_playlists(app, &deps.store);
            app.song_cursor = idx.min(after.songs.len().saturating_sub(1));
            app.status_message = format!("已删除 {}", song.name);
        }
        Err(e) => {
            reload_playlists(app, &deps.store);
            app.error = Some(format!("删除失败: {e:#}"));
        }
    }
}

/// 二次确认的有效窗口：第一次按 x 后 3 秒内再按才生效。
const CONFIRM_DELETE_MS: u128 = 3000;

/// x：删除当前歌单。第一次按只是 arm（状态栏提示），3 秒内再按一次才真正删除。
/// 右键菜单的「删除歌单」也走这里，所以菜单选一次同样只是 arm。
pub(super) fn delete_current_playlist(app: &mut App, deps: &TuiDeps) {
    let Some(pl) = app.playlists.get(app.playlist_cursor) else {
        app.status_message = "没有选中的歌单".into();
        return;
    };
    let armed = app
        .confirm_delete_playlist
        .as_ref()
        .map(|(id, at)| *id == pl.id && at.elapsed().as_millis() <= CONFIRM_DELETE_MS)
        .unwrap_or(false);
    if !armed {
        app.confirm_delete_playlist = Some((pl.id.clone(), Instant::now()));
        app.status_message = format!(
            "再按一次 x 确认删除歌单「{}」（{} 首）",
            pl.name,
            pl.songs.len()
        );
        return;
    }
    app.confirm_delete_playlist = None;
    let name = pl.name.clone();
    let id = pl.id.clone();
    match deps.store.delete(&id) {
        Ok(()) => {
            reload_playlists(app, &deps.store);
            app.status_message = format!("已删除歌单「{name}」");
        }
        Err(e) => app.error = Some(format!("删除歌单失败: {e}")),
    }
}

/// c：新建歌单。创建成功后切到新歌单，光标归零。
pub(super) fn create_playlist(app: &mut App, deps: &TuiDeps, name: &str) {
    match deps.store.create(name) {
        Ok(pl) => {
            let new_id = pl.id.clone();
            reload_playlists(app, &deps.store);
            if let Some(pos) = app.playlists.iter().position(|p| p.id == new_id) {
                app.playlist_cursor = pos;
                app.song_cursor = 0;
            }
            app.status_message = format!("已创建歌单「{name}」");
        }
        Err(e) => app.error = Some(format!("创建歌单失败: {e}")),
    }
}

/// 新建歌单时粘贴的是分享链接：后台取回歌单，取到再存。
pub(super) fn start_import(app: &mut App, deps: &TuiDeps, link: String) {
    if app.import_task.is_some() {
        app.status_message = "上一个歌单还在导入，请稍等".into();
        return;
    }
    app.status_message = "正在导入歌单…".into();
    let api = Arc::clone(&deps.api);
    let tx = app.bg_tx.clone();
    app.import_task = Some(tokio::spawn(async move {
        let result = api.online_playlist(&link).await;
        let _ = tx.send(BgMsg::Imported(result.map_err(|e| format!("{e:#}"))));
    }));
}

/// 在线歌单取回来了：存成本地歌单并切过去（正在看搜索结果时不打断）。
pub(super) fn apply_import(
    app: &mut App,
    store: &PlaylistStore,
    result: Result<OnlinePlaylist, String>,
) {
    app.import_task = None;
    let saved = result.and_then(|online| {
        store
            .import(&online.name, online.songs)
            .map_err(|e| format!("{e:#}"))
    });
    let pl = match saved {
        Ok(pl) => pl,
        Err(e) => {
            app.status_message = format!("导入失败: {e}");
            return;
        }
    };
    reload_playlists(app, store);
    if let Some(pos) = app.playlists.iter().position(|p| p.id == pl.id) {
        app.playlist_cursor = pos;
        app.song_cursor = 0;
    }
    app.status_message = format!("已导入「{}」（{} 首）", pl.name, pl.songs.len());
}

/// r：重命名当前歌单。光标按 id 跟随，避免列表顺序变化后串位。
pub(super) fn rename_current_playlist(app: &mut App, deps: &TuiDeps, new_name: &str) {
    let Some(pl) = app.playlists.get(app.playlist_cursor) else {
        app.status_message = "没有选中的歌单".into();
        return;
    };
    let id = pl.id.clone();
    match deps.store.rename(&id, new_name) {
        Ok(_) => {
            reload_playlists(app, &deps.store);
            app.status_message = format!("已重命名为「{new_name}」");
        }
        Err(e) => app.error = Some(format!("重命名歌单失败: {e}")),
    }
}

/// `delta`: -1 上移，+1 下移。仅在焦点为歌曲列表时生效。
pub(super) fn move_selected_song(app: &mut App, deps: &TuiDeps, delta: i32) -> Result<()> {
    if app.focus != FocusPane::Songs {
        app.status_message = "搜索结果里不能调序，Esc 返回歌单后再试（Ctrl+↑/↓）".into();
        return Ok(());
    }
    let Some(pl) = app.playlists.get(app.playlist_cursor) else {
        app.status_message = "没有选中的歌单".into();
        return Ok(());
    };
    let from = app.song_cursor;
    let len = pl.songs.len();
    if len < 2 {
        app.status_message = "歌曲不足，无需调序".into();
        return Ok(());
    }
    let to = from as i32 + delta;
    if to < 0 || to >= len as i32 {
        app.status_message = "已经到顶/底了".into();
        return Ok(());
    }
    let song = pl.songs[from].clone();
    let pl_id = pl.id.clone();
    let moved = deps.store.shift_song(&pl_id, from, &song, delta);
    reload_playlists(app, &deps.store);
    let (_, to) = moved?;
    // 光标跟随被移动的那一首
    app.song_cursor = to;
    app.status_message = format!("「{}」已移到第 {} 首", song.name, to + 1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Platform, Quality};

    fn song(id: &str) -> Song {
        Song {
            platform: Platform::Qq,
            id: id.into(),
            name: id.into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            cover_url: None,
        }
    }

    /// 开着 TUI 时另一个进程改了歌单：自动刷新，选中的还是原来那首歌。
    #[test]
    fn external_edits_refresh_and_selection_follows_the_song() {
        let dir = tempfile::tempdir().unwrap();
        let store = PlaylistStore::new(dir.path()).unwrap();
        store.create("A").unwrap();
        store
            .create_with("B", ["1", "2", "3"].map(song).to_vec())
            .unwrap();
        let mut app = App::new(Vec::new(), Platform::Qq, Quality::default());
        reload_playlists(&mut app, &store);
        app.playlist_cursor = 1;
        app.song_cursor = 2;

        let other = PlaylistStore::new(dir.path()).unwrap();
        other.remove_at("B", 0).unwrap();
        other.delete("A").unwrap();

        // 浮层正按下标指着歌单时先不刷新
        app.pending_add = vec![song("x")];
        sync_playlists(&mut app, &store);
        assert_eq!(app.playlists.len(), 2);
        app.pending_add.clear();
        sync_playlists(&mut app, &store);
        assert_eq!((app.playlist_cursor, app.song_cursor), (0, 1));
        assert_eq!(app.selected_song().unwrap().id, "3");

        // 选中的歌被删掉：停在附近，不越界
        other.remove_at("B", 1).unwrap();
        sync_playlists(&mut app, &store);
        assert_eq!(app.selected_song().unwrap().id, "2");
    }

    #[test]
    fn imported_playlist_is_saved_and_selected() {
        let dir = tempfile::tempdir().unwrap();
        let store = PlaylistStore::new(dir.path()).unwrap();
        store.create("A").unwrap();
        let mut app = App::new(Vec::new(), Platform::Qq, Quality::default());
        reload_playlists(&mut app, &store);
        let online = OnlinePlaylist {
            platform: Platform::Qq,
            name: "夜里".into(),
            songs: vec![song("1"), song("2")],
        };
        apply_import(&mut app, &store, Ok(online));
        assert_eq!(app.playlists[app.playlist_cursor].name, "夜里");
        assert_eq!(app.selected_song().unwrap().id, "1");
        apply_import(&mut app, &store, Err("没有权限".into()));
        assert!(app.status_message.contains("没有权限"));
        assert_eq!(app.playlists.len(), 2);
    }

    /// 歌单目录读不出来时保留界面上的内容，并把原因说出来。
    #[test]
    fn unreadable_index_keeps_what_is_on_screen() {
        let dir = tempfile::tempdir().unwrap();
        let store = PlaylistStore::new(dir.path()).unwrap();
        store.create("A").unwrap();
        let mut app = App::new(Vec::new(), Platform::Qq, Quality::default());
        reload_playlists(&mut app, &store);
        std::fs::write(dir.path().join("index.json"), "{半截").unwrap();
        sync_playlists(&mut app, &store);
        assert_eq!(app.playlists.len(), 1);
        assert!(app.error.as_deref().unwrap().contains("读取失败"));
    }
}
