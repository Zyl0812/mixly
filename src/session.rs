//! 播放会话：单实例归属 + NowPlaying v1 发布 + 本地控制通道。
//!
//! - **归属**：配置目录下 `session.lock` 的独占文件锁（std `File::try_lock`，
//!   Windows / Unix 通用）。进程退出或被杀时由系统释放，不会留下“僵尸锁”。
//!   同一时间只有一个会话（CLI `play` 或 TUI），避免两个 mpv 争抢同一 IPC 管道、
//!   两个进程交替覆盖 `now-playing.json`。
//! - **发布**：[`Session::publish`] 补齐 version/pid/updated_at/source 后原子写入
//!   `now-playing.json`（格式即 `mixly status --json` 的 NowPlaying v1）；
//!   暂停时也要按节拍继续发布（保活），否则 3 秒后读取方会当作无播放。
//! - **清理**：[`Session::close`]（或 Drop）只删除 pid 仍是本进程的状态文件，再释放锁。
//! - **控制**：每个配置目录对应一个本机控制端点，CLI 与 TUI 处理相同的命令。

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use interprocess::local_socket::tokio::{prelude::*, Listener};
use interprocess::local_socket::{ListenerOptions, Name};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tracing::{debug, warn};

use crate::config::AppPaths;
use crate::models::{LyricsState, PlayMode, Song};
use crate::player::{MpvPlayer, PlaybackSnapshot};
use crate::playlist::PlayQueue;
use crate::status::{self, NowPlaying, NOW_PLAYING_VERSION};

/// 会话处理一条控制指令的上限（切歌加载期间指令会排队）。
const HANDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// 客户端等待回复的上限（略大于服务端上限，让服务端的 timeout 回复先到）。
const CLIENT_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub lock_file: PathBuf,
    pub now_playing: PathBuf,
    /// 本地 socket 名：Windows 为 `\\.\pipe\...`，Unix 为文件路径。
    pub control_name: String,
}

impl SessionConfig {
    pub fn from_paths(paths: &AppPaths) -> Self {
        Self {
            lock_file: paths.config_dir.join("session.lock"),
            now_playing: paths.now_playing.clone(),
            control_name: default_control_name(&paths.config_dir),
        }
    }
}

fn default_control_name(config_dir: &Path) -> String {
    #[cfg(windows)]
    {
        let profile = md5::compute(config_dir.as_os_str().as_encoded_bytes());
        format!(r"\\.\pipe\mixly-control-{profile:x}")
    }
    #[cfg(not(windows))]
    {
        config_dir
            .join("control.sock")
            .to_string_lossy()
            .into_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionSource {
    Cli,
    Tui,
}

impl SessionSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Tui => "tui",
        }
    }
}

/// 已有会话持有锁时 [`Session::open`] 返回的错误（可用 `downcast_ref` 识别）。
#[derive(Debug)]
pub struct SessionBusy {
    pub pid: Option<u32>,
    pub source: Option<String>,
}

impl std::fmt::Display for SessionBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "已有 Mixly 播放会话在运行")?;
        match (&self.source, self.pid) {
            (Some(s), Some(p)) => write!(f, "（{s}，pid {p}）")?,
            (None, Some(p)) => write!(f, "（pid {p}）")?,
            _ => {}
        }
        write!(
            f,
            "；用 `mixly control pause|resume|next` 控制它，或先结束该进程再启动新的播放"
        )
    }
}

impl std::error::Error for SessionBusy {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ControlCommand {
    Pause,
    Resume,
    Next,
}

impl ControlCommand {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Next => "next",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ControlMessage {
    cmd: ControlCommand,
}

/// 控制指令回复（`mixly control --json` 原样输出）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ControlReply {
    pub ok: bool,
    /// 失败分类：no_session | unreachable | not_accepting | timeout | at_end | player | bad_request
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 指令执行后的暂停状态
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
    /// 状态是否被本次指令改变（重复 pause/resume 为 false，即幂等）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
    /// 指令作用后的当前曲（next 时为即将播放的曲目）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub song_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl ControlReply {
    pub fn ok() -> Self {
        Self {
            ok: true,
            ..Self::default()
        }
    }

    pub fn err(code: &str, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            code: Some(code.to_string()),
            error: Some(message.into()),
            ..Self::default()
        }
    }

    pub fn with_song(mut self, song: &crate::models::Song) -> Self {
        self.platform = Some(song.platform.as_str().to_string());
        self.song_id = Some(song.id.clone());
        self.title = Some(song.name.clone());
        self
    }
}

/// 会话收到的一条控制指令；必须调用 [`respond`](Self::respond)（丢弃则客户端收到错误）。
#[derive(Debug)]
pub struct ControlRequest {
    pub command: ControlCommand,
    reply: oneshot::Sender<ControlReply>,
}

impl ControlRequest {
    /// 返回 true 表示队列已前进，调用方负责加载新曲目。
    pub async fn apply(
        self,
        player: &MpvPlayer,
        queue: &mut PlayQueue,
        current: Option<&Song>,
    ) -> bool {
        // 加载耗时较长时，客户端可能已经收到 timeout 并重试。
        if self.reply.is_closed() {
            return false;
        }
        if self.command == ControlCommand::Next {
            if (queue.mode == PlayMode::Sequential && queue.index + 1 >= queue.len())
                || !queue.next_manual()
            {
                self.respond(ControlReply::err("at_end", "没有下一首可播放的歌曲"));
                return false;
            }
            let mut reply = ControlReply::ok().with_song(queue.current().expect("advanced queue"));
            reply.changed = Some(true);
            reply.paused = Some(false);
            self.respond(reply);
            return true;
        }
        let Some(song) = current else {
            self.respond(ControlReply::err(
                "not_accepting",
                "当前没有可控制的已加载曲目",
            ));
            return false;
        };
        let paused = self.command == ControlCommand::Pause;
        let before = player.snapshot().await.ok().map(|s| s.paused);
        let reply = match player.set_pause(paused).await {
            Ok(()) => {
                let mut reply = ControlReply::ok().with_song(song);
                reply.changed = Some(before != Some(paused));
                reply.paused = Some(paused);
                reply
            }
            Err(e) => ControlReply::err("player", format!("{e:#}")),
        };
        self.respond(reply);
        false
    }

    pub fn respond(self, reply: ControlReply) {
        let _ = self.reply.send(reply);
    }
}

pub struct Session {
    cfg: SessionConfig,
    source: SessionSource,
    pid: u32,
    lock: Option<File>,
    control: Option<mpsc::Receiver<ControlRequest>>,
    accepting: Arc<AtomicBool>,
    server: Option<JoinHandle<()>>,
}

impl Session {
    /// 取得会话归属并开始监听控制通道。已有会话时返回 [`SessionBusy`]。
    pub async fn open(cfg: SessionConfig, source: SessionSource) -> Result<Self> {
        if let Some(parent) = cfg.lock_file.parent() {
            fs::create_dir_all(parent).with_context(|| format!("创建 {}", parent.display()))?;
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&cfg.lock_file)
            .with_context(|| format!("打开会话锁 {}", cfg.lock_file.display()))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let current = status::read_now_playing(&cfg.now_playing);
                return Err(SessionBusy {
                    pid: current.as_ref().map(|n| n.pid),
                    source: current.and_then(|n| n.source),
                }
                .into());
            }
            Err(TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("锁定 {}", cfg.lock_file.display()))
            }
        }

        // 持有锁之后才清理/占用 socket 名，旧 socket 一定是已死会话留下的
        #[cfg(not(windows))]
        {
            let _ = fs::remove_file(&cfg.control_name);
        }
        // 持锁即说明旧会话已结束；它的监听器可能还在异步释放（abort 后的 drop、
        // 进程退出收尾），短暂重试而不是直接失败。
        let mut attempt = 0;
        let listener = loop {
            match ListenerOptions::new()
                // shutdown 在持有会话锁时清理路径，延迟析构的旧监听器不应删除下一任的 socket。
                .reclaim_name(false)
                .name(local_name(&cfg.control_name)?)
                .create_tokio()
            {
                Ok(l) => break l,
                Err(e) if attempt < 40 => {
                    debug!(error = %e, "control name still busy; retrying");
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => {
                    return Err(e).with_context(|| format!("监听控制通道 {}", cfg.control_name))
                }
            }
        };

        let (tx, rx) = mpsc::channel(8);
        let accepting = Arc::new(AtomicBool::new(false));
        let server = tokio::spawn(serve(listener, tx, accepting.clone(), source));
        Ok(Self {
            cfg,
            source,
            pid: std::process::id(),
            lock: Some(lock),
            control: Some(rx),
            accepting,
            server: Some(server),
        })
    }

    /// 取出控制指令接收端（只能取一次）；取出后控制通道才开始接受指令。
    pub fn take_control(&mut self) -> Option<mpsc::Receiver<ControlRequest>> {
        let rx = self.control.take();
        if rx.is_some() {
            self.accepting.store(true, Ordering::Release);
        }
        rx
    }

    pub fn source(&self) -> SessionSource {
        self.source
    }

    /// 发布当前播放状态；version/pid/updated_at_ms/source 由会话填写。
    pub fn publish(&self, mut np: NowPlaying) -> Result<()> {
        np.version = NOW_PLAYING_VERSION;
        np.pid = self.pid;
        np.updated_at_ms = status::now_ms();
        np.source = Some(self.source.as_str().to_string());
        status::write_now_playing(&self.cfg.now_playing, &np)
    }

    /// 将一次已加载曲目的播放器快照发布给状态栏。
    pub fn publish_track(
        &self,
        song: &Song,
        snap: &PlaybackSnapshot,
        lyrics: &LyricsState,
    ) -> Result<()> {
        self.publish(NowPlaying {
            version: NOW_PLAYING_VERSION,
            pid: self.pid,
            updated_at_ms: 0,
            source: None,
            platform: song.platform.as_str().to_owned(),
            song_id: song.id.clone(),
            title: song.name.clone(),
            artists: song.artists.clone(),
            position_secs: snap.time_pos,
            duration_secs: snap.duration,
            paused: snap.paused,
            lyric: lyrics.current_line().map(str::to_owned),
        })
    }

    /// 停止发布：只清理本进程写的状态（不在播放时调用，如队列结束等待下一步）。
    pub fn clear(&self) {
        status::clear_now_playing(&self.cfg.now_playing, self.pid);
    }

    /// 结束会话：清理本进程的状态文件 → 停止控制通道 → 释放锁。
    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let Some(lock) = self.lock.take() else {
            return;
        };
        self.clear();
        if let Some(server) = self.server.take() {
            server.abort();
        }
        #[cfg(not(windows))]
        {
            let _ = fs::remove_file(&self.cfg.control_name);
        }
        drop(lock);
        debug!(source = self.source.as_str(), "session closed");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn serve(
    listener: Listener,
    tx: mpsc::Sender<ControlRequest>,
    accepting: Arc<AtomicBool>,
    source: SessionSource,
) {
    loop {
        match listener.accept().await {
            Ok(stream) => {
                tokio::spawn(handle_client(stream, tx.clone(), accepting.clone(), source));
            }
            Err(e) => {
                warn!(error = %e, "control accept failed");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

async fn handle_client(
    stream: LocalSocketStream,
    tx: mpsc::Sender<ControlRequest>,
    accepting: Arc<AtomicBool>,
    source: SessionSource,
) {
    let (recv, mut send) = stream.split();
    let mut reader = BufReader::new(recv);
    let mut line = String::new();
    let reply = match timeout(Duration::from_secs(2), reader.read_line(&mut line)).await {
        Ok(Ok(n)) if n > 0 => dispatch(&line, &tx, &accepting, source).await,
        _ => ControlReply::err("bad_request", "未收到控制指令"),
    };
    let out = format!(
        "{}\n",
        serde_json::to_string(&reply).unwrap_or_else(|_| "{\"ok\":false}".into())
    );
    let _ = send.write_all(out.as_bytes()).await;
}

async fn dispatch(
    line: &str,
    tx: &mpsc::Sender<ControlRequest>,
    accepting: &AtomicBool,
    source: SessionSource,
) -> ControlReply {
    let msg: ControlMessage = match serde_json::from_str(line.trim()) {
        Ok(m) => m,
        Err(e) => return ControlReply::err("bad_request", format!("无法解析控制指令: {e}")),
    };
    if !accepting.load(Ordering::Acquire) {
        return ControlReply::err(
            "not_accepting",
            format!("当前 {} 会话尚未接入控制指令", source.as_str()),
        );
    }
    let (otx, orx) = oneshot::channel();
    let req = ControlRequest {
        command: msg.cmd,
        reply: otx,
    };
    let deliver = async {
        tx.send(req).await.map_err(|_| ())?;
        orx.await.map_err(|_| ())
    };
    match timeout(HANDLE_TIMEOUT, deliver).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => ControlReply::err("not_accepting", "会话未处理该指令"),
        Err(_) => ControlReply::err("timeout", "会话处理超时（可能正在切歌加载），请稍后重试"),
    }
}

/// 发送一条控制指令。连不上时区分“没有会话”和“会话存在但通道不可用”。
pub async fn send_control(cfg: &SessionConfig, cmd: ControlCommand) -> ControlReply {
    let stream = match connect(&cfg.control_name).await {
        Ok(s) => s,
        Err(_) => return diagnose_unreachable(cfg),
    };
    let (recv, mut send) = stream.split();
    let req = format!(
        "{}\n",
        serde_json::to_string(&ControlMessage { cmd }).expect("serialize control")
    );
    if send.write_all(req.as_bytes()).await.is_err() {
        return ControlReply::err("unreachable", "控制通道写入失败");
    }
    let mut reader = BufReader::new(recv);
    let mut line = String::new();
    match timeout(CLIENT_TIMEOUT, reader.read_line(&mut line)).await {
        Ok(Ok(n)) if n > 0 => serde_json::from_str(line.trim())
            .unwrap_or_else(|e| ControlReply::err("unreachable", format!("无法解析会话回复: {e}"))),
        Ok(_) => ControlReply::err("unreachable", "会话未回复即断开"),
        Err(_) => ControlReply::err("timeout", "等待会话回复超时"),
    }
}

fn diagnose_unreachable(cfg: &SessionConfig) -> ControlReply {
    if session_lock_held(&cfg.lock_file) {
        return ControlReply::err(
            "unreachable",
            "检测到 Mixly 会话进程，但控制通道不可用；稍后重试或重启播放",
        );
    }
    if let Some(np) = status::read_now_playing(&cfg.now_playing) {
        return ControlReply::err(
            "unreachable",
            format!(
                "有未过期的播放状态（pid {}）但没有控制通道：该进程可能刚退出（状态 3 秒内过期），或是不支持控制的旧版 mixly",
                np.pid
            ),
        );
    }
    ControlReply::err(
        "no_session",
        "没有正在运行的 Mixly 播放会话；先在后台运行 `mixly play …` 或 `mixly playlist play …`",
    )
}

/// 会话锁是否被某个进程持有（探测后立即释放）。
pub fn session_lock_held(lock_file: &Path) -> bool {
    let Ok(f) = OpenOptions::new().read(true).write(true).open(lock_file) else {
        return false;
    };
    matches!(f.try_lock(), Err(TryLockError::WouldBlock))
}

fn local_name(path: &str) -> Result<Name<'static>> {
    #[cfg(windows)]
    {
        use interprocess::local_socket::{GenericNamespaced, ToNsName};
        path.trim_start_matches(r"\\.\pipe\")
            .to_string()
            .to_ns_name::<GenericNamespaced>()
            .context("control pipe name")
    }
    #[cfg(not(windows))]
    {
        use interprocess::local_socket::{GenericFilePath, ToFsName};
        PathBuf::from(path)
            .to_fs_name::<GenericFilePath>()
            .context("control socket path")
    }
}

async fn connect(path: &str) -> Result<LocalSocketStream> {
    Ok(LocalSocketStream::connect(local_name(path)?).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::read_now_playing;

    #[test]
    fn control_endpoint_is_scoped_to_its_profile() {
        let profile = Path::new("profile-a");
        assert_eq!(default_control_name(profile), default_control_name(profile));
        assert_ne!(
            default_control_name(profile),
            default_control_name(Path::new("profile-b"))
        );
    }

    fn test_cfg(dir: &Path) -> SessionConfig {
        let tag = format!("mixly-ctl-test-{}", uuid::Uuid::new_v4().simple());
        #[cfg(windows)]
        let control_name = format!(r"\\.\pipe\{tag}");
        #[cfg(not(windows))]
        let control_name = dir
            .join(format!("{tag}.sock"))
            .to_string_lossy()
            .into_owned();
        SessionConfig {
            lock_file: dir.join("session.lock"),
            now_playing: dir.join("now-playing.json"),
            control_name,
        }
    }

    fn sample() -> NowPlaying {
        NowPlaying {
            version: 0,
            pid: 0,
            updated_at_ms: 0,
            platform: "qq".into(),
            song_id: "001".into(),
            title: "晴天".into(),
            artists: vec!["周杰伦".into()],
            position_secs: 1.0,
            duration_secs: 10.0,
            paused: false,
            lyric: None,
            source: None,
        }
    }

    #[tokio::test]
    async fn second_open_is_busy_until_first_closes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        let s1 = Session::open(cfg.clone(), SessionSource::Cli)
            .await
            .unwrap();
        s1.publish(sample()).unwrap();
        assert!(session_lock_held(&cfg.lock_file));

        let err = match Session::open(cfg.clone(), SessionSource::Tui).await {
            Ok(_) => panic!("second session must be refused"),
            Err(e) => e,
        };
        let busy = err.downcast_ref::<SessionBusy>().expect("SessionBusy");
        assert_eq!(busy.pid, Some(std::process::id()));
        assert_eq!(busy.source.as_deref(), Some("cli"));
        // 被拒绝的启动不能清掉别人的状态
        assert!(read_now_playing(&cfg.now_playing).is_some());

        s1.close();
        assert!(!session_lock_held(&cfg.lock_file));
        assert!(!cfg.now_playing.exists(), "拥有者关闭时清理状态");
        let s2 = Session::open(cfg.clone(), SessionSource::Tui)
            .await
            .unwrap();
        drop(s2); // Drop 同样释放
        assert!(!session_lock_held(&cfg.lock_file));
    }

    #[tokio::test]
    async fn publish_fills_identity_and_close_keeps_foreign_state() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        let s = Session::open(cfg.clone(), SessionSource::Tui)
            .await
            .unwrap();
        s.publish(sample()).unwrap();
        let np = read_now_playing(&cfg.now_playing).unwrap();
        assert_eq!(np.version, NOW_PLAYING_VERSION);
        assert_eq!(np.pid, std::process::id());
        assert_eq!(np.source.as_deref(), Some("tui"));

        // 别的 pid 写的状态不归本会话清理
        let mut foreign = sample();
        foreign.pid = 1;
        foreign.updated_at_ms = status::now_ms();
        status::write_now_playing(&cfg.now_playing, &foreign).unwrap();
        s.close();
        assert!(cfg.now_playing.exists());
    }

    #[tokio::test]
    async fn control_roundtrip_and_idempotent_pause() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        let mut s = Session::open(cfg.clone(), SessionSource::Cli)
            .await
            .unwrap();
        let mut rx = s.take_control().unwrap();
        assert!(s.take_control().is_none());
        tokio::spawn(async move {
            let mut paused = false;
            while let Some(req) = rx.recv().await {
                let want = match req.command {
                    ControlCommand::Pause => true,
                    ControlCommand::Resume => false,
                    ControlCommand::Next => {
                        req.respond(ControlReply::err("at_end", "已是最后一首"));
                        continue;
                    }
                };
                let changed = paused != want;
                paused = want;
                let mut r = ControlReply::ok();
                r.paused = Some(paused);
                r.changed = Some(changed);
                req.respond(r);
            }
        });

        let r = send_control(&cfg, ControlCommand::Pause).await;
        assert!(
            r.ok && r.paused == Some(true) && r.changed == Some(true),
            "{r:?}"
        );
        let r = send_control(&cfg, ControlCommand::Pause).await;
        assert!(
            r.ok && r.paused == Some(true) && r.changed == Some(false),
            "{r:?}"
        );
        let r = send_control(&cfg, ControlCommand::Resume).await;
        assert_eq!(r.paused, Some(false));
        let r = send_control(&cfg, ControlCommand::Next).await;
        assert!(!r.ok);
        assert_eq!(r.code.as_deref(), Some("at_end"));
        s.close();
    }

    #[tokio::test]
    async fn session_without_control_receiver_says_not_accepting() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        let s = Session::open(cfg.clone(), SessionSource::Tui)
            .await
            .unwrap();
        let r = send_control(&cfg, ControlCommand::Pause).await;
        assert_eq!(r.code.as_deref(), Some("not_accepting"), "{r:?}");
        s.close();
    }

    #[tokio::test]
    async fn no_session_is_diagnosed() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        let r = send_control(&cfg, ControlCommand::Resume).await;
        assert!(!r.ok);
        assert_eq!(r.code.as_deref(), Some("no_session"));

        // 有新鲜状态文件但没有控制通道（旧版 mixly）
        let mut np = sample();
        np.pid = 7;
        np.updated_at_ms = status::now_ms();
        status::write_now_playing(&cfg.now_playing, &np).unwrap();
        let r = send_control(&cfg, ControlCommand::Resume).await;
        assert_eq!(r.code.as_deref(), Some("unreachable"));
    }

    #[test]
    fn reply_json_is_compact_and_roundtrips() {
        let r = ControlReply::err("no_session", "x");
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(s, r#"{"ok":false,"code":"no_session","error":"x"}"#);
        assert_eq!(serde_json::from_str::<ControlReply>(&s).unwrap(), r);
        let m: ControlMessage = serde_json::from_str(r#"{"cmd":"resume"}"#).unwrap();
        assert_eq!(m.cmd, ControlCommand::Resume);
    }
}
