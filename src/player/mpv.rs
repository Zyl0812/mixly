//! mpv process management + JSON IPC over interprocess local sockets.
//!
//! IPC 走一条持续连接：请求带 `request_id`，由后台读任务按 id 分发响应；
//! `pause` / `duration` / `eof-reached` 用 `observe_property` 订阅，事件直接更新缓存，
//! 快照只需再取 `time-pos` 与 `ao-volume`。连接断开（EOF）时挂起的请求立即失败，
//! 下一次调用自动重连并重新订阅；mpv 进程重启（`ensure_alive`）同理。

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use interprocess::local_socket::tokio::{prelude::*, SendHalf};
#[cfg(not(windows))]
use interprocess::local_socket::{GenericFilePath, ToFsName};
#[cfg(windows)]
use interprocess::local_socket::{GenericNamespaced, ToNsName};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, Mutex};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

/// 单个 IPC 请求等待响应的上限；mpv 卡死时不让调用方永远挂着。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// 通过 observe_property 订阅、由事件维护的属性。
const OBSERVED: [&str; 3] = ["pause", "duration", "eof-reached"];

#[derive(Debug, Clone, Default)]
pub struct PlaybackSnapshot {
    pub time_pos: f64,
    pub duration: f64,
    pub paused: bool,
    /// 输出设备音量（mpv `ao-volume`），也就是系统音量合成器里 mixly 那一条。
    /// 首次 loadfile 之前 AO 还没初始化，属性不可用，此时为 None。
    pub volume: Option<f64>,
    pub eof: bool,
}

/// 订阅属性的最新值（None = 属性当前不可用）。
#[derive(Debug, Clone, Default)]
struct Observed {
    pause: Option<bool>,
    duration: Option<f64>,
    eof: Option<bool>,
}

impl Observed {
    fn apply(&mut self, name: &str, data: Option<&Value>) {
        match name {
            "pause" => self.pause = data.and_then(Value::as_bool),
            "duration" => self.duration = data.and_then(Value::as_f64),
            "eof-reached" => self.eof = data.and_then(Value::as_bool),
            _ => {}
        }
    }
}

/// 读任务在分发某个响应时顺带执行的动作（与事件同序，避免新旧值交错）。
#[derive(Debug, Clone, Copy)]
enum ReplyAction {
    None,
    /// loadfile 成功：上一首的 duration / eof 作废，等新文件的事件。
    ResetPlayback,
    /// 重连后的初值：把 get_property 结果写进缓存。
    Seed(&'static str),
    /// set pause 成功：立即记下新值（属性事件可能晚于回复到达，连按切换不读到旧值）。
    SetPause(bool),
}

type PendingMap = HashMap<u64, (oneshot::Sender<Value>, ReplyAction)>;

struct Conn {
    writer: Mutex<SendHalf>,
    pending: Arc<StdMutex<PendingMap>>,
    alive: Arc<AtomicBool>,
    reader: JoinHandle<()>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// 响度均衡滤镜：EBU R128，目标 -16 LUFS（流媒体常用值），峰值不超过 -1.5 dBTP。
/// loudnorm 内部升到 192 kHz 处理，后面接 aresample 降回来，避免独占高采样率输出。
const NORMALIZE_FILTER: &str = "lavfi=[loudnorm=I=-16:TP=-1.5:LRA=11,aresample=48000]";

pub struct MpvPlayer {
    /// 测试里接假的 IPC 服务端时没有子进程。
    child: Option<Child>,
    #[cfg(windows)]
    _job: Option<std::os::windows::io::OwnedHandle>,
    socket_path: String,
    mpv_path: String,
    /// Last successfully loaded URL (local relay), for crash recovery.
    last_url: Option<String>,
    /// 是否开着响度均衡（mpv 重启后要重新装上）
    normalize: bool,
    conn: Mutex<Option<Arc<Conn>>>,
    observed: Arc<StdMutex<Observed>>,
    next_id: AtomicU64,
}

impl MpvPlayer {
    pub async fn spawn(mpv_path: &str, socket_path: &str) -> Result<Self> {
        // Clean stale unix socket if present (no-op on Windows pipes).
        #[cfg(not(windows))]
        {
            let _ = std::fs::remove_file(socket_path);
        }

        let mut cmd = Command::new(mpv_path);
        cmd.args([
            "--no-video",
            "--idle=yes",
            // 播完停在文件末尾而不是卸载进 idle；否则 eof-reached 属性瞬间不可用，
            // 上层观察不到 eof=true，顺序播放无法推进。
            "--keep-open=yes",
            "--force-window=no",
            "--no-terminal",
            &format!("--input-ipc-server={socket_path}"),
            "--ytdl=no",
            "--cache=yes",
            "--demuxer-max-bytes=50M",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

        let child = cmd
            .spawn()
            .with_context(|| format!("spawn mpv at '{mpv_path}' (is mpv installed?)"))?;

        #[cfg(windows)]
        let job = playback_job(&child).context("绑定 mpv 到当前播放进程")?;
        let player = Self::with_child(Some(child), mpv_path, socket_path);
        #[cfg(windows)]
        let player = Self {
            _job: Some(job),
            ..player
        };

        // Wait until IPC is ready.
        let mut last_err = None;
        for _ in 0..50 {
            match player.ping().await {
                Ok(()) => {
                    info!(socket = %socket_path, "mpv IPC ready");
                    return Ok(player);
                }
                Err(e) => {
                    last_err = Some(e);
                    sleep(Duration::from_millis(100)).await;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("mpv IPC not ready"))).context("waiting for mpv IPC")
    }

    fn with_child(child: Option<Child>, mpv_path: &str, socket_path: &str) -> Self {
        Self {
            child,
            #[cfg(windows)]
            _job: None,
            socket_path: socket_path.to_string(),
            mpv_path: mpv_path.to_string(),
            last_url: None,
            normalize: false,
            conn: Mutex::new(None),
            observed: Arc::new(StdMutex::new(Observed::default())),
            next_id: AtomicU64::new(1),
        }
    }

    async fn ping(&self) -> Result<()> {
        let _ = self.command(json!(["get_property", "idle-active"])).await?;
        Ok(())
    }

    /// 取当前可用连接；断开时重连并重新订阅属性。
    async fn conn(&self) -> Result<Arc<Conn>> {
        let mut slot = self.conn.lock().await;
        if let Some(c) = slot.as_ref() {
            if c.alive.load(Ordering::Acquire) {
                return Ok(c.clone());
            }
        }
        *slot = None;
        let conn = Arc::new(self.open_conn().await?);
        *slot = Some(conn.clone());
        Ok(conn)
    }

    async fn open_conn(&self) -> Result<Conn> {
        let stream = connect_local(&self.socket_path).await?;
        let (recv, send) = stream.split();
        let pending: Arc<StdMutex<PendingMap>> = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        let reader = tokio::spawn(read_loop(
            BufReader::new(recv),
            pending.clone(),
            alive.clone(),
            self.observed.clone(),
        ));
        let conn = Conn {
            writer: Mutex::new(send),
            pending,
            alive,
            reader,
        };

        // 订阅 + 取初值。初值经读任务按到达顺序写入缓存，后续事件自然覆盖。
        let mut waits = Vec::new();
        for (i, prop) in OBSERVED.iter().enumerate() {
            waits.push(
                self.send_on(
                    &conn,
                    json!(["observe_property", i + 1, prop]),
                    ReplyAction::None,
                )
                .await?,
            );
            waits.push(
                self.send_on(
                    &conn,
                    json!(["get_property", prop]),
                    ReplyAction::Seed(prop),
                )
                .await?,
            );
        }
        for w in waits {
            // 属性暂不可用（如 idle 时 duration）不算失败；只有连接断开才失败
            wait_reply(w).await?;
        }
        debug!(socket = %self.socket_path, "mpv IPC connected + observing");
        Ok(conn)
    }

    async fn send_on(
        &self,
        conn: &Conn,
        command: Value,
        action: ReplyAction,
    ) -> Result<oneshot::Receiver<Value>> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        conn.pending.lock().unwrap().insert(id, (tx, action));
        let line = format!("{}\n", json!({ "command": command, "request_id": id }));
        let mut w = conn.writer.lock().await;
        if let Err(e) = w.write_all(line.as_bytes()).await {
            conn.alive.store(false, Ordering::Release);
            conn.pending.lock().unwrap().remove(&id);
            return Err(e).context("write mpv IPC");
        }
        Ok(rx)
    }

    /// 写失败说明请求没发出去（对端已关、读任务还没看到 EOF），换新连接重发一次是安全的。
    async fn send(&self, command: Value, action: ReplyAction) -> Result<oneshot::Receiver<Value>> {
        let conn = self.conn().await?;
        match self.send_on(&conn, command.clone(), action).await {
            Ok(rx) => Ok(rx),
            Err(e) => {
                debug!(error = %e, "mpv IPC write failed; reconnecting once");
                let conn = self.conn().await?;
                self.send_on(&conn, command, action).await
            }
        }
    }

    async fn request(&self, command: Value, action: ReplyAction) -> Result<Value> {
        let rx = self.send(command.clone(), action).await?;
        let v = wait_reply(rx).await?;
        let err = v.get("error").and_then(Value::as_str).unwrap_or("unknown");
        if err != "success" {
            bail!("mpv error: {err} (cmd={command})");
        }
        Ok(v)
    }

    pub async fn command(&self, command: Value) -> Result<Value> {
        self.request(command, ReplyAction::None).await
    }

    pub async fn loadfile(&mut self, url: &str) -> Result<()> {
        self.loadfile_at(url, 0.0).await
    }

    /// 从 `start` 秒处开始播。起点作为该文件的加载选项交给 mpv：loadfile 之后马上 seek
    /// 会因为文件还没打开而失败。用具名参数，避开 0.38 前后 loadfile 位置参数的差异。
    pub async fn loadfile_at(&mut self, url: &str, start: f64) -> Result<()> {
        let command = if start.is_finite() && start > 0.0 {
            json!({
                "name": "loadfile",
                "url": url,
                "flags": "replace",
                "options": { "start": format!("{start:.3}") },
            })
        } else {
            json!(["loadfile", url, "replace"])
        };
        self.request(command, ReplyAction::ResetPlayback).await?;
        self.last_url = Some(url.to_string());
        Ok(())
    }

    pub async fn set_pause(&self, paused: bool) -> Result<()> {
        self.request(
            json!(["set_property", "pause", paused]),
            ReplyAction::SetPause(paused),
        )
        .await?;
        Ok(())
    }

    pub async fn toggle_pause(&self) -> Result<bool> {
        let snap = self.snapshot().await?;
        let next = !snap.paused;
        self.set_pause(next).await?;
        Ok(next)
    }

    /// 写 `ao-volume` 而不是 `volume`：前者就是系统音量合成器里 mixly 那一条，
    /// 双向同步；后者只是 mpv 内部的软件增益，跟系统完全无关，界面上永远对不上。
    /// AO 未初始化（首次 loadfile 之前）时 mpv 会拒绝该属性，这里如实返回错误。
    pub async fn set_volume(&self, volume: f64) -> Result<()> {
        let volume = volume.clamp(0.0, 100.0);
        self.command(json!(["set_property", "ao-volume", volume]))
            .await?;
        Ok(())
    }

    /// 开关响度均衡，播放中也能切换。
    pub async fn set_normalize(&mut self, on: bool) -> Result<()> {
        let filter = if on { NORMALIZE_FILTER } else { "" };
        self.command(json!(["set_property", "af", filter])).await?;
        self.normalize = on;
        Ok(())
    }

    pub async fn seek_relative(&self, delta: f64) -> Result<()> {
        self.command(json!(["seek", delta, "relative"])).await?;
        Ok(())
    }

    pub async fn seek_absolute(&self, pos: f64) -> Result<()> {
        self.command(json!(["seek", pos, "absolute"])).await?;
        Ok(())
    }

    /// `pause` / `duration` / `eof-reached` 来自订阅缓存；`time-pos` 变化太频繁不订阅，
    /// `ao-volume` 的外部修改（系统合成器）mpv 不一定发事件，两者在同一连接上流水线取。
    pub async fn snapshot(&self) -> Result<PlaybackSnapshot> {
        let pos = self
            .send(json!(["get_property", "time-pos"]), ReplyAction::None)
            .await?;
        let vol = self
            .send(json!(["get_property", "ao-volume"]), ReplyAction::None)
            .await?;
        let time_pos = ok_data(&wait_reply(pos).await?).and_then(|d| d.as_f64());
        // ponytail: ao-volume 只在 AO 支持时可用（Windows wasapi、Linux pulse 都行，
        // ALSA 不行）。拿不到就是 None，界面显示「--」而不是编一个数出来。
        let volume = ok_data(&wait_reply(vol).await?).and_then(|d| d.as_f64());
        let obs = self.observed.lock().unwrap().clone();
        Ok(PlaybackSnapshot {
            time_pos: time_pos.unwrap_or(0.0),
            duration: obs.duration.unwrap_or(0.0),
            paused: obs.pause.unwrap_or(false),
            volume,
            eof: obs.eof.unwrap_or(false),
        })
    }

    pub fn is_running(&mut self) -> bool {
        match self.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => true,
        }
    }

    /// Restart mpv if the process died; reload last URL.
    ///
    /// 音量不需要在这里恢复：`ao-volume` 是系统按可执行文件记住的会话音量，
    /// mpv 重启后 Windows 会自己带回来，我们再写一遍反而会覆盖用户在合成器里的改动。
    pub async fn ensure_alive(&mut self) -> Result<()> {
        if self.is_running() {
            return Ok(());
        }
        warn!("mpv process died; restarting");
        let last = self.last_url.clone();
        let path = self.mpv_path.clone();
        let sock = self.socket_path.clone();
        let normalize = self.normalize;
        // Drop old child
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill().await;
        }
        *self = Self::spawn(&path, &sock).await?;
        if normalize {
            if let Err(e) = self.set_normalize(true).await {
                warn!(error = %e, "mpv 重启后响度均衡恢复失败");
            }
        }
        if let Some(url) = last {
            self.loadfile(&url).await?;
        }
        Ok(())
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        let _ = timeout(Duration::from_secs(1), self.command(json!(["quit"]))).await;
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill().await;
        }
        *self.conn.lock().await = None;
        Ok(())
    }
}

/// 所有者被强制结束时也由系统关闭 mpv，释放音频和同名管道。
#[cfg(windows)]
fn playback_job(child: &Child) -> std::io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    let process = child
        .raw_handle()
        .ok_or_else(|| std::io::Error::other("mpv exited"))?;
    // 两个空指针创建匿名且不可继承的 job。OwnedHandle 管理唯一句柄。
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // info 和两个句柄在同步 Win32 调用期间均有效。
    unsafe {
        if SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            std::mem::size_of_val(&info) as u32,
        ) == 0
            || AssignProcessToJobObject(job.as_raw_handle(), process) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(job)
}

async fn wait_reply(rx: oneshot::Receiver<Value>) -> Result<Value> {
    match timeout(REQUEST_TIMEOUT, rx).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(_)) => bail!("mpv IPC closed"),
        Err(_) => bail!("mpv IPC timeout"),
    }
}

fn ok_data(v: &Value) -> Option<&Value> {
    if v.get("error").and_then(Value::as_str) == Some("success") {
        v.get("data")
    } else {
        None
    }
}

async fn read_loop<R>(
    mut reader: BufReader<R>,
    pending: Arc<StdMutex<PendingMap>>,
    alive: Arc<AtomicBool>,
    observed: Arc<StdMutex<Observed>>,
) where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if let Some(id) = v.get("request_id").and_then(Value::as_u64) {
            let entry = pending.lock().unwrap().remove(&id);
            if let Some((tx, action)) = entry {
                if v.get("error").and_then(Value::as_str) == Some("success") {
                    let mut obs = observed.lock().unwrap();
                    match action {
                        ReplyAction::None => {}
                        ReplyAction::ResetPlayback => {
                            obs.duration = None;
                            obs.eof = Some(false);
                        }
                        ReplyAction::Seed(prop) => obs.apply(prop, v.get("data")),
                        ReplyAction::SetPause(p) => obs.pause = Some(p),
                    }
                } else if let ReplyAction::Seed(prop) = action {
                    observed.lock().unwrap().apply(prop, None);
                }
                let _ = tx.send(v);
            }
            continue;
        }
        if v.get("event").and_then(Value::as_str) == Some("property-change") {
            if let Some(name) = v.get("name").and_then(Value::as_str) {
                observed.lock().unwrap().apply(name, v.get("data"));
            }
        } else {
            debug!(event = %line.trim(), "mpv event");
        }
    }
    // EOF / 读错：标记断开，丢弃挂起请求让等待方立刻失败
    alive.store(false, Ordering::Release);
    pending.lock().unwrap().clear();
}

async fn connect_local(path: &str) -> Result<LocalSocketStream> {
    // Windows named pipes use namespaced names; Unix uses filesystem paths.
    #[cfg(windows)]
    {
        let name = path
            .trim_start_matches(r"\\.\pipe\")
            .to_ns_name::<GenericNamespaced>()
            .context("mpv pipe name")?;
        LocalSocketStream::connect(name)
            .await
            .with_context(|| format!("connect mpv pipe {path}"))
    }
    #[cfg(not(windows))]
    {
        use std::path::PathBuf;
        let name = PathBuf::from(path)
            .to_fs_name::<GenericFilePath>()
            .context("mpv socket path")?;
        LocalSocketStream::connect(name)
            .await
            .with_context(|| format!("connect mpv socket {path}"))
    }
}

#[cfg(test)]
mod tests {
    //! 用假的 mpv IPC 服务端验证：request_id 分发、事件更新缓存、EOF 后重连重订阅。
    use super::*;
    use interprocess::local_socket::ListenerOptions;
    use tokio::sync::mpsc;

    fn unique_path() -> String {
        let tag = format!("mixly-mpv-test-{}", uuid::Uuid::new_v4().simple());
        #[cfg(windows)]
        {
            format!(r"\\.\pipe\{tag}")
        }
        #[cfg(not(windows))]
        {
            std::env::temp_dir()
                .join(format!("{tag}.sock"))
                .to_string_lossy()
                .into_owned()
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires mpv"]
    async fn closing_owner_job_stops_mpv() {
        let exe = std::env::var("MIXLY_MPV").unwrap_or_else(|_| "mpv".to_owned());
        let mut player = MpvPlayer::spawn(&exe, &unique_path()).await.unwrap();
        drop(
            player
                ._job
                .take()
                .expect("mpv was assigned to the owner's job"),
        );
        timeout(
            Duration::from_secs(3),
            player.child.as_mut().unwrap().wait(),
        )
        .await
        .expect("mpv survived the owner")
        .unwrap();
    }

    fn listen(path: &str) -> interprocess::local_socket::tokio::Listener {
        #[cfg(windows)]
        let name = path
            .trim_start_matches(r"\\.\pipe\")
            .to_string()
            .to_ns_name::<GenericNamespaced>()
            .unwrap();
        #[cfg(not(windows))]
        let name = std::path::PathBuf::from(path)
            .to_fs_name::<GenericFilePath>()
            .unwrap();
        ListenerOptions::new().name(name).create_tokio().unwrap()
    }

    /// 每条连接：记录收到的命令；先发一个无关事件再回复（检验 id 匹配与事件穿插）。
    /// `drop_after`：第一条连接处理这么多条请求后主动断开（模拟 EOF）。
    async fn fake_mpv(
        path: String,
        drop_after: Option<usize>,
    ) -> mpsc::UnboundedReceiver<(usize, Value)> {
        let listener = listen(&path);
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut conn_no = 0usize;
            loop {
                let Ok(stream) = listener.accept().await else {
                    return;
                };
                conn_no += 1;
                let tx = tx.clone();
                let n = conn_no;
                tokio::spawn(async move {
                    let (recv, mut send) = stream.split();
                    let mut reader = BufReader::new(recv);
                    let mut line = String::new();
                    let mut handled = 0usize;
                    let mut pause = false;
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let req: Value = serde_json::from_str(line.trim()).unwrap();
                        let _ = tx.send((n, req.clone()));
                        let id = req["request_id"].as_u64().unwrap();
                        let cmd = req["command"].as_array().unwrap().clone();
                        let mut out = String::from("{\"event\":\"audio-reconfig\"}\n");
                        let reply = match (cmd[0].as_str().unwrap(), cmd.get(1)) {
                            ("get_property", Some(p)) if p == "time-pos" => {
                                json!({"error":"success","data": 12.5 * n as f64,"request_id":id})
                            }
                            ("get_property", Some(p)) if p == "duration" => {
                                json!({"error":"success","data": 200.0,"request_id":id})
                            }
                            ("get_property", Some(p)) if p == "pause" => {
                                json!({"error":"success","data": pause,"request_id":id})
                            }
                            ("get_property", Some(p)) if p == "ao-volume" => {
                                json!({"error":"property unavailable","request_id":id})
                            }
                            ("get_property", _) => {
                                json!({"error":"success","data": false,"request_id":id})
                            }
                            ("set_property", Some(p)) if p == "pause" => {
                                pause = cmd[2].as_bool().unwrap();
                                out.push_str(
                                    &json!({"event":"property-change","id":1,"name":"pause","data":pause})
                                        .to_string(),
                                );
                                out.push('\n');
                                json!({"error":"success","request_id":id})
                            }
                            ("loadfile", _) => json!({"error":"success","request_id":id}),
                            _ => json!({"error":"success","request_id":id}),
                        };
                        out.push_str(&reply.to_string());
                        out.push('\n');
                        if cmd[0] == "loadfile" {
                            // 新文件的事件在回复之后到达
                            out.push_str(
                                "{\"event\":\"property-change\",\"id\":2,\"name\":\"duration\",\"data\":321.0}\n",
                            );
                        }
                        if send.write_all(out.as_bytes()).await.is_err() {
                            return;
                        }
                        handled += 1;
                        if n == 1 && drop_after == Some(handled) {
                            return; // 断开 → 客户端读到 EOF
                        }
                    }
                });
            }
        });
        rx
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<(usize, Value)>) -> Vec<(usize, Value)> {
        let mut v = Vec::new();
        while let Ok(x) = rx.try_recv() {
            v.push(x);
        }
        v
    }

    #[tokio::test]
    async fn persistent_connection_matches_ids_and_tracks_events() {
        let path = unique_path();
        let mut log = fake_mpv(path.clone(), None).await;
        let p = MpvPlayer::with_child(None, "mpv", &path);

        let s = p.snapshot().await.unwrap();
        assert_eq!(s.time_pos, 12.5);
        assert_eq!(s.duration, 200.0); // 初值由 Seed 写入
        assert!(!s.paused);
        assert_eq!(s.volume, None);

        p.set_pause(true).await.unwrap();
        p.set_pause(true).await.unwrap(); // 幂等
        let s = p.snapshot().await.unwrap();
        assert!(s.paused, "property-change 事件应更新缓存");

        // 多次请求只有一条连接，且 observe_property 只发一轮
        let reqs = drain(&mut log);
        assert!(reqs.iter().all(|(n, _)| *n == 1), "{reqs:?}");
        let observes = reqs
            .iter()
            .filter(|(_, r)| r["command"][0] == "observe_property")
            .count();
        assert_eq!(observes, OBSERVED.len());
    }

    #[tokio::test]
    async fn loadfile_resets_stale_eof_and_takes_new_duration() {
        let path = unique_path();
        let _log = fake_mpv(path.clone(), None).await;
        let mut p = MpvPlayer::with_child(None, "mpv", &path);
        p.snapshot().await.unwrap();
        p.observed.lock().unwrap().eof = Some(true); // 上一首已播完
        p.loadfile("http://127.0.0.1/x").await.unwrap();
        // 回复之后的 duration 事件可能稍晚到达
        let mut s = p.snapshot().await.unwrap();
        for _ in 0..20 {
            if s.duration == 321.0 {
                break;
            }
            sleep(Duration::from_millis(10)).await;
            s = p.snapshot().await.unwrap();
        }
        assert!(!s.eof, "loadfile 后不应沿用上一首的 eof");
        assert_eq!(s.duration, 321.0);
    }

    #[tokio::test]
    async fn eof_reconnects_and_resubscribes() {
        let path = unique_path();
        // 第一条连接处理完 订阅(6 条) + 1 次快照(2 条) 后断开
        let mut log = fake_mpv(path.clone(), Some(OBSERVED.len() * 2 + 2)).await;
        let p = MpvPlayer::with_child(None, "mpv", &path);
        assert_eq!(p.snapshot().await.unwrap().time_pos, 12.5);

        // 等读任务观察到 EOF
        for _ in 0..50 {
            let dead = p
                .conn
                .lock()
                .await
                .as_ref()
                .map(|c| !c.alive.load(Ordering::Acquire))
                .unwrap_or(true);
            if dead {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }

        // 断开后下一次调用自动重连；第二条连接返回 25.0
        let s = p.snapshot().await.unwrap();
        assert_eq!(s.time_pos, 25.0);
        assert_eq!(s.duration, 200.0);
        p.set_pause(true).await.unwrap();
        assert!(p.snapshot().await.unwrap().paused);

        let reqs = drain(&mut log);
        let observes_on_2 = reqs
            .iter()
            .filter(|(n, r)| *n == 2 && r["command"][0] == "observe_property")
            .count();
        assert_eq!(observes_on_2, OBSERVED.len(), "重连后应重新订阅");
    }

    #[tokio::test]
    async fn no_server_is_an_error_not_a_hang() {
        let p = MpvPlayer::with_child(None, "mpv", &unique_path());
        assert!(p.snapshot().await.is_err());
        assert!(p.set_pause(true).await.is_err());
    }
}
