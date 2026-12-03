//! GUI file logging (ticket 058, SPEC §18.3.4).
//!
//! Each GUI start writes one `<install>\logs\gui-<timestamp>-<pid>.log`. Files
//! rotate at 5 MiB and the directory keeps the five newest `gui-*` files. Every
//! line passes through the shared [`Redaction`] policy, so public endpoints and
//! ports never reach the log by accident. The engine log is read-only for the
//! GUI; this module never opens it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use net_core::redact::Redaction;

/// Rotate one GUI log after 5 MiB.
pub const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
/// Keep this many files (current plus rotated) per log directory.
pub const KEEP_LOGS: usize = 5;
/// Maximum bytes of the newest engine log shown read-only in diagnostics.
pub const ENGINE_LOG_TAIL_BYTES: u64 = 16 * 1024;

/// Read the tail of the newest `engine-*.log` in `dir` (read-only).
///
/// The engine already redacts every line before writing; the GUI never opens
/// the engine log for writing and never lists non-engine files. A missing
/// directory, no engine log, or an I/O error yields `None` instead of failing
/// diagnostics.
pub fn read_engine_log_tail(dir: &Path, max_bytes: u64) -> Option<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};

    let mut logs: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("engine-") && name.contains(".log"))
        })
        .collect();
    logs.sort();
    let newest = logs.pop()?;
    let mut file = File::open(newest).ok()?;
    let length = file.metadata().ok()?.len();
    let skip = length.saturating_sub(max_bytes);
    if skip > 0 {
        file.seek(SeekFrom::Start(skip)).ok()?;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Cloneable handle to one rotating GUI log.
#[derive(Clone)]
pub struct GuiLog {
    inner: Arc<Inner>,
}

struct Inner {
    base: PathBuf,
    limit: u64,
    keep: usize,
    state: Mutex<State>,
    redaction: Redaction,
}

struct State {
    file: File,
    size: u64,
}

impl GuiLog {
    /// Open the current file after pruning older runs.
    pub fn open(dir: &Path) -> io::Result<Self> {
        Self::with_limits(dir, MAX_LOG_BYTES, KEEP_LOGS)
    }

    /// Testable open with explicit limits.
    pub fn with_limits(dir: &Path, limit: u64, keep: usize) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        prune_old_logs(dir, keep.saturating_sub(1))?;
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let base = dir.join(format!("gui-{timestamp:020}-{}.log", std::process::id()));
        let file = open_append(&base)?;
        Ok(Self {
            inner: Arc::new(Inner {
                base,
                limit,
                keep: keep.max(1),
                state: Mutex::new(State { file, size: 0 }),
                redaction: Redaction::new(false),
            }),
        })
    }

    /// Path of the current (non-rotated) file.
    pub fn path(&self) -> &Path {
        &self.inner.base
    }

    /// Write a timestamped line (redacted).
    pub fn log(&self, level: &str, message: &str) {
        let redacted = self.inner.redaction.text(message).to_string();
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let line = format!("unix={timestamp} {level} {redacted}\n");
        // Logging must never take down the GUI; failure is reported on stderr.
        if let Err(error) = self.inner.write_all(line.as_bytes()) {
            eprintln!("p2p-net: cannot write the GUI log: {error}");
        }
    }

    /// Informational line.
    pub fn info(&self, message: &str) {
        self.log("INFO", message);
    }

    /// Warning line.
    pub fn warn(&self, message: &str) {
        self.log("WARN", message);
    }

    /// Error line.
    pub fn error(&self, message: &str) {
        self.log("ERROR", message);
    }
}

impl Inner {
    fn write_all(&self, buffer: &[u8]) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("log lock poisoned"))?;
        if state.size > 0 && state.size + buffer.len() as u64 > self.limit {
            let next = self.rotate(&mut state)?;
            state.file = next;
            state.size = 0;
        }
        state.file.write_all(buffer)?;
        state.size += buffer.len() as u64;
        Ok(())
    }

    fn rotate(&self, state: &mut State) -> io::Result<File> {
        state.file.flush()?;
        let rotated = self.keep.saturating_sub(1);
        if rotated == 0 {
            fs::remove_file(&self.base).ok();
        } else {
            fs::remove_file(rotated_path(&self.base, rotated)).ok();
            for index in (1..rotated).rev() {
                let from = rotated_path(&self.base, index);
                let to = rotated_path(&self.base, index + 1);
                if from.exists() {
                    fs::rename(&from, &to)?;
                }
            }
            fs::rename(&self.base, rotated_path(&self.base, 1))?;
        }
        open_append(&self.base)
    }
}

fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

fn rotated_path(base: &Path, index: usize) -> PathBuf {
    let mut name = base.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

fn is_gui_log(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("gui-") && name.contains(".log"))
}

fn prune_old_logs(dir: &Path, keep: usize) -> io::Result<()> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| is_gui_log(path))
        .collect();
    files.sort();
    while files.len() > keep {
        let oldest = files.remove(0);
        fs::remove_file(oldest).ok();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-gui-log-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn gui_log_count(dir: &Path) -> usize {
        fs::read_dir(dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|entry| is_gui_log(&entry.path()))
            .count()
    }

    #[test]
    fn writes_redacted_lines_to_a_gui_prefixed_file() {
        let dir = temp_dir("write");
        let log = GuiLog::with_limits(&dir, 4096, KEEP_LOGS).expect("open");
        log.info("connecting to 203.0.113.7:51820");
        let contents = fs::read_to_string(log.path()).expect("read");
        assert!(contents.contains("INFO"));
        assert!(contents.contains("<redacted>"), "{contents}");
        assert!(!contents.contains("203.0.113.7"), "{contents}");
        assert!(!contents.contains("51820"), "{contents}");
        assert!(log
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("gui-"));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rotates_and_keeps_the_newest_files() {
        let dir = temp_dir("rotate");
        let log = GuiLog::with_limits(&dir, 16, 3).expect("open");
        for _ in 0..10 {
            log.info("0123456789");
        }
        assert!(log.path().exists());
        assert!(rotated_path(log.path(), 1).exists());
        assert_eq!(gui_log_count(&dir), 3);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pruning_ignores_engine_logs_and_keeps_the_newest_gui_logs() {
        let dir = temp_dir("prune");
        for index in 1..=4 {
            fs::write(dir.join(format!("gui-{index:020}-1.log")), "old").expect("old gui log");
        }
        fs::write(dir.join("engine-00000000000000000001-1.log"), "engine").expect("engine log");
        let log = GuiLog::with_limits(&dir, 1024, 3).expect("open");
        assert!(dir.join("engine-00000000000000000001-1.log").exists());
        assert!(dir.join("gui-00000000000000000003-1.log").exists());
        assert!(!dir.join("gui-00000000000000000001-1.log").exists());
        assert_eq!(gui_log_count(&dir), 3);
        assert!(log.path().exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn engine_log_tail_reads_only_the_newest_engine_file() {
        let dir = temp_dir("engine-tail");
        fs::write(dir.join("engine-00000000000000000001-1.log"), "old").expect("old engine log");
        fs::write(
            dir.join("engine-00000000000000000002-1.log"),
            "newest engine line",
        )
        .expect("new engine log");
        fs::write(dir.join("gui-00000000000000000001-1.log"), "gui").expect("gui log");
        let tail = read_engine_log_tail(&dir, 1024).expect("tail");
        assert_eq!(tail, "newest engine line");
        assert!(!tail.contains("gui"), "only engine logs are read");

        // Truncation keeps the most recent bytes.
        let long = "x".repeat(100);
        fs::write(dir.join("engine-00000000000000000003-1.log"), &long).expect("long log");
        let tail = read_engine_log_tail(&dir, 10).expect("tail");
        assert_eq!(tail, "x".repeat(10));
        assert_eq!(read_engine_log_tail(&temp_dir("empty-tail"), 10), None);
        fs::remove_dir_all(&dir).ok();
    }
}
