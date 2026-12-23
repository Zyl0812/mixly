//! 断点续播：退出时记下队列、播放模式和进度，下次进 TUI 恢复成「暂停在原处」。
//!
//! 恢复后不会自动出声，按空格才真正加载。这个文件只有持有会话锁的 TUI 会写，
//! 不需要额外加锁。

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::fsutil::write_atomic;
use crate::models::{PlayMode, Song};
use crate::playlist::PlayQueue;

/// 播放中多久存一次进度。窗口被直接关掉时最多丢这么多。
const SAVE_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResumeState {
    pub songs: Vec<Song>,
    pub index: usize,
    pub mode: PlayMode,
    pub position_secs: f64,
    /// 当前曲总时长，恢复后画进度条用；未知为 0
    #[serde(default)]
    pub duration_secs: f64,
}

impl ResumeState {
    /// 队列为空返回 `None`（没有可恢复的东西）。
    pub fn capture(queue: &PlayQueue, position_secs: f64, duration_secs: f64) -> Option<Self> {
        queue.current()?;
        let known = |secs: f64| if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        Some(Self {
            songs: queue.songs.clone(),
            index: queue.index,
            mode: queue.mode,
            position_secs: known(position_secs),
            duration_secs: known(duration_secs),
        })
    }

    pub fn into_queue(self) -> (PlayQueue, f64) {
        let mut queue = PlayQueue::from_songs(self.songs);
        queue.jump(self.index);
        queue.set_mode(self.mode);
        (queue, self.position_secs.max(0.0))
    }
}

/// 读取上次的状态。没有文件、内容损坏或队列为空都当作没有，不影响启动。
pub fn load(path: &Path) -> Option<ResumeState> {
    let text = std::fs::read_to_string(path).ok()?;
    let state: ResumeState = serde_json::from_str(&text)
        .inspect_err(|e| tracing::warn!(error = %e, "上次的播放队列读取失败，忽略"))
        .ok()?;
    (state.index < state.songs.len() && state.position_secs.is_finite()).then_some(state)
}

/// 决定什么时候落盘：换歌 / 队列变化立即存，只有进度在走时按间隔存。
#[derive(Debug, Default)]
pub struct ResumeSaver {
    saved: Option<ResumeState>,
    saved_at: Option<Instant>,
}

impl ResumeSaver {
    /// 刚从磁盘恢复出来的状态不必马上再写一遍。
    pub fn restored(state: ResumeState, now: Instant) -> Self {
        Self {
            saved: Some(state),
            saved_at: Some(now),
        }
    }

    pub fn save_if_due(
        &mut self,
        path: &Path,
        queue: &PlayQueue,
        (position, duration): (f64, f64),
        now: Instant,
    ) -> Result<()> {
        if self.due(queue, position, now) {
            self.save(path, queue, (position, duration), now)?;
        }
        Ok(())
    }

    fn due(&self, queue: &PlayQueue, position: f64, now: Instant) -> bool {
        let Some(saved) = &self.saved else {
            return !queue.is_empty();
        };
        if saved.index != queue.index || saved.mode != queue.mode || saved.songs != queue.songs {
            return true;
        }
        (saved.position_secs - position).abs() > 1.0
            && self
                .saved_at
                .is_none_or(|at| now.saturating_duration_since(at) >= SAVE_INTERVAL)
    }

    /// 立即保存（退出时用）。
    pub fn save(
        &mut self,
        path: &Path,
        queue: &PlayQueue,
        (position, duration): (f64, f64),
        now: Instant,
    ) -> Result<()> {
        let Some(state) = ResumeState::capture(queue, position, duration) else {
            return Ok(());
        };
        // 写失败也等下一个间隔再试，不在每一帧里反复撞磁盘
        self.saved_at = Some(now);
        let data = serde_json::to_vec(&state)?;
        self.saved = Some(state);
        write_atomic(path, &data).context("保存播放队列")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Platform;

    fn queue(n: usize) -> PlayQueue {
        PlayQueue::from_songs(
            (0..n)
                .map(|i| Song {
                    platform: Platform::Qq,
                    id: i.to_string(),
                    name: format!("歌{i}"),
                    artists: vec![],
                    album: None,
                    duration_ms: None,
                    cover_url: None,
                })
                .collect(),
        )
    }

    #[test]
    fn queue_position_and_mode_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.json");
        assert_eq!(load(&path), None);
        let mut q = queue(3);
        q.jump(1);
        q.set_mode(PlayMode::LoopAll);
        let now = Instant::now();
        ResumeSaver::default()
            .save(&path, &q, (83.5, 200.0), now)
            .unwrap();
        let state = load(&path).unwrap();
        assert_eq!(state.duration_secs, 200.0);
        let (restored, position) = state.into_queue();
        assert_eq!(restored.current().unwrap().id, "1");
        assert_eq!((restored.len(), restored.mode), (3, PlayMode::LoopAll));
        assert_eq!(position, 83.5);
    }

    #[test]
    fn damaged_or_inconsistent_state_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.json");
        std::fs::write(&path, "{半截").unwrap();
        assert_eq!(load(&path), None);
        let mut state = ResumeState::capture(&queue(2), 1.0, f64::NAN).unwrap();
        state.index = 2;
        std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(load(&path), None);
        assert_eq!(ResumeState::capture(&PlayQueue::default(), 1.0, 2.0), None);
    }

    #[test]
    fn track_changes_save_now_but_progress_is_throttled() {
        let mut q = queue(2);
        let t0 = Instant::now();
        let mut saver = ResumeSaver::default();
        assert!(!saver.due(&PlayQueue::default(), 0.0, t0), "空队列不写");
        assert!(saver.due(&q, 0.0, t0));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.json");
        saver.save_if_due(&path, &q, (0.0, 0.0), t0).unwrap();
        assert!(!saver.due(&q, 5.0, t0 + Duration::from_secs(5)));
        assert!(saver.due(&q, 15.0, t0 + SAVE_INTERVAL));
        assert!(!saver.due(&q, 0.0, t0 + SAVE_INTERVAL), "暂停时不重复写");
        q.advance();
        assert!(saver.due(&q, 0.0, t0 + Duration::from_secs(1)));
    }
}
