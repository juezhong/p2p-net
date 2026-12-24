//! Engine file logging (ticket 055, SPEC §18.3.4).
//!
//! Each engine start writes one `engine-<timestamp>-<pid>.log` under
//! `--log-dir`. A file rotates at 5 MiB and the directory keeps the most
//! recent five files. Every rendered line goes through the shared
//! [`Redaction`] policy. On Windows the file is also granted read access to
//! the GUI caller's SID so a medium-integrity GUI can show it.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use net_core::log_limit::FailureLimiter;
use net_core::redact::Redaction;
use tracing::{Event, Subscriber};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::format::{Format, Full, Writer};
use tracing_subscriber::fmt::writer::MakeWriter;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;

/// Rotate one engine log after 5 MiB.
pub const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
/// Keep this many files (current plus rotated) per log directory.
pub const KEEP_LOGS: usize = 5;

/// Keep-alive handle for the installed subscriber.
pub struct LogHandle {
    _logs: Arc<RotatingLogs>,
}

/// Budgeted, rotating engine log files.
pub struct RotatingLogs {
    base: PathBuf,
    limit: u64,
    keep: usize,
    gui_sid: Option<String>,
    state: Mutex<State>,
}

struct State {
    file: File,
    size: u64,
}

impl RotatingLogs {
    /// Open the current log file after pruning older runs.
    pub fn open(dir: &Path, gui_sid: Option<&str>) -> io::Result<Self> {
        Self::with_limits(dir, MAX_LOG_BYTES, KEEP_LOGS, gui_sid)
    }

    fn with_limits(dir: &Path, limit: u64, keep: usize, gui_sid: Option<&str>) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        // Reserve a slot for the file we are about to create.
        prune_old_logs(dir, keep.saturating_sub(1))?;

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let base = dir.join(format!("engine-{timestamp:020}-{}.log", std::process::id()));
        let file = open_append(&base)?;
        let size = file.metadata()?.len();
        let logs = Self {
            base,
            limit,
            keep,
            gui_sid: gui_sid.map(str::to_owned),
            state: Mutex::new(State { file, size }),
        };
        logs.grant_gui_read(&logs.base);
        Ok(logs)
    }

    /// Path of the current (non-rotated) file; used by tests.
    #[cfg(test)]
    fn base_path(&self) -> &Path {
        &self.base
    }

    fn write_all(&self, buffer: &[u8]) -> io::Result<usize> {
        let accepted = buffer.len();
        let buffer = net_core::log_limit::bounded_record(buffer, self.limit);
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("log lock poisoned"))?;
        if state.size > 0 && state.size + buffer.len() as u64 > self.limit {
            let next = self.rotate(&mut state)?;
            state.file = next;
            state.size = 0;
        }
        state.size += buffer.len() as u64;
        state.file.write_all(buffer)?;
        Ok(accepted)
    }

    fn rotate(&self, state: &mut State) -> io::Result<File> {
        state.file.flush()?;
        let rotated = self.keep.saturating_sub(1);
        if rotated == 0 {
            fs::remove_file(&self.base).ok();
        } else {
            // Drop the oldest, then shift `.N` -> `.N+1`.
            let oldest = rotated_path(&self.base, rotated);
            fs::remove_file(&oldest).ok();
            for index in (1..rotated).rev() {
                let from = rotated_path(&self.base, index);
                let to = rotated_path(&self.base, index + 1);
                if from.exists() {
                    fs::rename(&from, &to)?;
                }
            }
            fs::rename(&self.base, rotated_path(&self.base, 1))?;
        }
        let file = open_append(&self.base)?;
        self.grant_gui_read(&self.base);
        if let Some(dir) = self.base.parent() {
            prune_old_logs(dir, self.keep)?;
        }
        Ok(file)
    }

    fn grant_gui_read(&self, path: &Path) {
        if let Some(sid) = &self.gui_sid {
            grant_gui_read(path, sid);
        }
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

fn is_engine_log(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("engine-") && name.contains(".log"))
}

fn prune_old_logs(dir: &Path, keep: usize) -> io::Result<()> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| is_engine_log(path))
        .collect();
    files.sort();
    while files.len() > keep {
        let oldest = files.remove(0);
        fs::remove_file(oldest).ok();
    }
    Ok(())
}

#[cfg(windows)]
fn grant_gui_read(path: &Path, sid: &str) {
    // Do not log through `tracing` here: this runs while the log lock is held
    // (rotation) and a warning would re-enter the writer.
    if let Err(error) = crate::platform::windows::grant_file_read(path, sid) {
        eprintln!("net-engine: could not grant GUI read access to the engine log: {error}");
    }
}

#[cfg(not(windows))]
fn grant_gui_read(_path: &Path, _sid: &str) {}

struct LogMakeWriter {
    logs: Arc<RotatingLogs>,
}

impl<'a> MakeWriter<'a> for LogMakeWriter {
    type Writer = LogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LogWriter {
            logs: Arc::clone(&self.logs),
        }
    }
}

struct LogWriter {
    logs: Arc<RotatingLogs>,
}

impl Write for LogWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.logs.write_all(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut state = self
            .logs
            .state
            .lock()
            .map_err(|_| io::Error::other("log lock poisoned"))?;
        state.file.flush()
    }
}

struct RedactingFormat {
    inner: Format<Full>,
    redaction: Redaction,
    failures: FailureLimiter,
}

impl<S, N> FormatEvent<S, N> for RedactingFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        context: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let metadata = event.metadata();
        if *metadata.level() <= tracing::Level::WARN {
            let Some(skipped) = self
                .failures
                .admit(metadata.name(), std::time::Instant::now())
            else {
                return Ok(());
            };
            if skipped > 0 {
                write!(writer, "suppressed={skipped} ")?;
            }
        }
        let mut buffer = String::new();
        {
            let inner_writer = Writer::new(&mut buffer);
            self.inner.format_event(context, inner_writer, event)?;
        }
        writer.write_str(&self.redaction.log_text(&buffer))
    }
}

/// Install the global engine subscriber writing to `dir`.
///
/// `gui_sid` grants the GUI caller read access on Windows. Failure to open the
/// log file is reported to the caller (the engine then exits 2); failure to
/// adjust the ACL is a warning because the directory ACL may already allow it.
pub fn init(dir: &Path, gui_sid: Option<&str>) -> io::Result<LogHandle> {
    let logs = Arc::new(RotatingLogs::open(dir, gui_sid)?);
    let make_writer = LogMakeWriter {
        logs: Arc::clone(&logs),
    };
    let inner = Format::default().with_target(false).with_thread_ids(false);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(LevelFilter::INFO)
        .with_ansi(false)
        .with_writer(make_writer)
        .event_format(RedactingFormat {
            inner,
            redaction: Redaction::new(false),
            failures: FailureLimiter::default(),
        })
        .finish();
    tracing::subscriber::set_global_default(subscriber)
        .map_err(|error| io::Error::other(error.to_string()))?;
    Ok(LogHandle { _logs: logs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-engine-log-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn log_count(dir: &Path) -> usize {
        fs::read_dir(dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|entry| is_engine_log(&entry.path()))
            .count()
    }

    #[test]
    fn writes_to_the_current_file() {
        let dir = temp_dir("write");
        let logs = RotatingLogs::with_limits(&dir, 1024, KEEP_LOGS, None).expect("open");
        logs.write_all(b"engine started\n").expect("write");
        let contents = fs::read_to_string(logs.base_path()).expect("read");
        assert_eq!(contents, "engine started\n");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rotates_and_keeps_only_the_configured_number_of_files() {
        let dir = temp_dir("rotate");
        fs::write(dir.join("engine-00000000000000000001-1.log"), "old").unwrap();
        let logs = RotatingLogs::with_limits(&dir, 8, 3, None).expect("open");
        for _ in 0..8 {
            logs.write_all(b"0123456789").expect("write");
        }
        assert!(logs.base_path().exists(), "current file exists");
        assert!(
            rotated_path(logs.base_path(), 1).exists(),
            "at least one rotated file exists"
        );
        assert_eq!(log_count(&dir), 3, "current plus two rotated files");
        assert!(fs::read_dir(&dir)
            .unwrap()
            .all(|entry| entry.unwrap().metadata().unwrap().len() <= 8));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pruning_keeps_the_newest_files_before_creating_a_new_one() {
        let dir = temp_dir("prune");
        for index in 1..=4 {
            fs::write(dir.join(format!("engine-{index:020}-1.log")), "old").expect("old log");
        }
        let logs = RotatingLogs::with_limits(&dir, 1024, 3, None).expect("open");
        assert!(logs.base_path().exists());
        assert_eq!(log_count(&dir), 3, "two old files plus the new one");
        // The oldest two files were pruned, the newest old file survived.
        assert!(dir.join("engine-00000000000000000003-1.log").exists());
        assert!(!dir.join("engine-00000000000000000001-1.log").exists());
        fs::remove_dir_all(&dir).ok();
    }
}
