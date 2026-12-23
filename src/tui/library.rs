//! 歌单操作：加歌、删歌、调序，以及歌单的新建 / 重命名 / 删除。

use std::time::Instant;

use anyhow::Result;

use super::app::{App, FocusPane, TuiDeps};
use crate::models::Song;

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
    let mut added = 0usize;
    for song in songs {
        match deps.store.add_song(&pl_id, song) {
            Ok(_) => added += 1,
            Err(e) => {
                app.error = Some(format!("加入歌单失败: {e}"));
                break;
            }
        }
    }
    app.playlists = deps.store.list().unwrap_or_default();
    app.status_message = if total <= 1 {
        format!("已加入歌单「{pl_name}」")
    } else {
        format!("已把 {added}/{total} P 加入歌单「{pl_name}」")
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
    let name = song.name.clone();
    let pl_id = pl.id.clone();
    match deps.store.remove_at(&pl_id, idx) {
        Ok(_) => {
            app.playlists = deps.store.list().unwrap_or_default();
            let len = app
                .playlists
                .get(app.playlist_cursor)
                .map(|p| p.songs.len())
                .unwrap_or(0);
            if app.song_cursor >= len {
                app.song_cursor = len.saturating_sub(1);
            }
            app.status_message = format!("已删除 {name}");
        }
        Err(e) => app.error = Some(format!("删除失败: {e}")),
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
            app.playlists = deps.store.list().unwrap_or_default();
            app.playlist_cursor = app
                .playlist_cursor
                .min(app.playlists.len().saturating_sub(1));
            app.song_cursor = 0;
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
            app.playlists = deps.store.list().unwrap_or_default();
            if let Some(pos) = app.playlists.iter().position(|p| p.id == new_id) {
                app.playlist_cursor = pos;
                app.song_cursor = 0;
            }
            app.status_message = format!("已创建歌单「{name}」");
        }
        Err(e) => app.error = Some(format!("创建歌单失败: {e}")),
    }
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
            app.playlists = deps.store.list().unwrap_or_default();
            if let Some(pos) = app.playlists.iter().position(|p| p.id == id) {
                app.playlist_cursor = pos;
            }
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
    let to = to as usize;
    let pl_id = pl.id.clone();
    deps.store.reorder(&pl_id, from, to)?;
    app.playlists = deps.store.list().unwrap_or_default();
    // 光标跟随被移动的那一首
    app.song_cursor = to;
    app.status_message = format!("已调序：{from} → {to}");
    Ok(())
}
