//! 落盘工具：原子替换写入 + 跨进程文件锁。
//!
//! CLI（常由 agent 调用）和 TUI 会同时读写同一批 JSON：直接覆盖写入会让对方读到半个
//! 文件，中途崩溃还会把原文件写坏；「读 - 改 - 写」不加锁则会互相覆盖。

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};

/// 目标文件正被别的进程打开（杀毒扫描、编辑器）时，替换最多重试几次。
const REPLACE_ATTEMPTS: u32 = 10;
const REPLACE_BACKOFF: Duration = Duration::from_millis(20);

/// 原子写入：先写同目录临时文件并落盘，再整体替换目标。
/// 任何一步失败，原文件都保持不变。
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .with_context(|| format!("无效路径 {}", path.display()))?
        .to_string_lossy();
    // pid + 序号：多个进程 / 线程同时写同一个目标也不会共用临时文件
    let tmp = path.with_file_name(format!(
        "{name}.{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let result = write_synced(&tmp, data)
        .with_context(|| format!("write {}", tmp.display()))
        .and_then(|()| replace(&tmp, path).with_context(|| format!("commit {}", path.display())));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_synced(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(data)?;
    file.sync_all()
}

fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        match fs::rename(from, to) {
            Err(e)
                if e.kind() == std::io::ErrorKind::PermissionDenied
                    && attempt < REPLACE_ATTEMPTS =>
            {
                attempt += 1;
                std::thread::sleep(REPLACE_BACKOFF);
            }
            other => return other,
        }
    }
}

/// 跨进程独占锁，离开作用域自动释放。锁文件本身留在磁盘上，不删除。
#[must_use = "锁在返回值被丢弃时立即释放"]
pub struct FileLock(File);

impl FileLock {
    /// 阻塞直到拿到锁。只用来包住毫秒级的「读 - 改 - 写」。
    pub fn acquire(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("open lock {}", path.display()))?;
        file.lock()
            .with_context(|| format!("lock {}", path.display()))?;
        Ok(Self(file))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn atomic_write_replaces_content_and_leaves_no_temp_files() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested").join("a.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec!["a.json"], "临时文件没清干净");
    }

    #[test]
    fn failed_write_keeps_the_target_and_cleans_up() {
        let dir = tempdir().unwrap();
        // 目标是个非空目录：替换必然失败
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), b"x").unwrap();
        assert!(write_atomic(&target, b"data").is_err());
        assert!(target.join("keep").exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
