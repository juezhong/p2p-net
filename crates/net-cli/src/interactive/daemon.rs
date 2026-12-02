//! Engine attachment, spawning, signal handling and shutdown.

use std::fs;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use net_core::control::default_runtime_dir;
use net_core::sys::effective_uid;

use super::{ask_yes_no, NON_ROOT_HINT};

const SOCKET_WAIT: Duration = Duration::from_secs(8);
const SHUTDOWN_WAIT: Duration = Duration::from_secs(10);
const LOG_TAIL_BYTES: usize = 4000;

/// PID of a daemon started by this process, for the SIGINT/SIGTERM handler.
static DAEMON_PID: AtomicI32 = AtomicI32::new(0);

pub(super) fn socket_reachable() -> bool {
    net_core::control::default_socket_path()
        .is_some_and(|path| std::os::unix::net::UnixStream::connect(path).is_ok())
}

pub(super) fn spawn_daemon(config: &Path) -> Result<Child, String> {
    if effective_uid() != 0 {
        return Err(NON_ROOT_HINT.to_string());
    }
    let exe = std::env::current_exe().map_err(|error| format!("无法定位可执行文件: {error}"))?;
    let runtime = default_runtime_dir().ok_or_else(|| "无法确定运行时目录".to_string())?;
    let log_dir = runtime.join("p2p-net");
    fs::create_dir_all(&log_dir)
        .map_err(|error| format!("创建日志目录 {} 失败: {error}", log_dir.display()))?;
    let _ = fs::set_permissions(&log_dir, fs::Permissions::from_mode(0o700));
    let log_path = log_dir.join("interactive.log");
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(|error| format!("打开日志 {} 失败: {error}", log_path.display()))?;
    // `mode` only applies on creation; keep an existing log private too.
    let _ = fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600));
    let log_err = log
        .try_clone()
        .map_err(|error| format!("复制日志句柄失败: {error}"))?;

    let mut child = ProcessCommand::new(exe)
        .arg("run")
        .arg("--config")
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .spawn()
        .map_err(|error| format!("启动引擎失败: {error}"))?;

    // Publish the PID immediately: Ctrl+C during the wait must still stop the
    // engine this process started (SPEC §11).
    DAEMON_PID.store(child.id() as i32, Ordering::SeqCst);

    let deadline = Instant::now() + SOCKET_WAIT;
    loop {
        if socket_reachable() {
            return Ok(child);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                DAEMON_PID.store(0, Ordering::SeqCst);
                return Err(format!(
                    "引擎提前退出（{status}）。日志 {}：\n{}",
                    log_path.display(),
                    log_tail(&log_path)
                ));
            }
            Ok(None) => {}
            Err(error) => {
                DAEMON_PID.store(0, Ordering::SeqCst);
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("查询引擎状态失败: {error}"));
            }
        }
        if Instant::now() >= deadline {
            DAEMON_PID.store(0, Ordering::SeqCst);
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "等待控制 socket 超时。日志 {}：\n{}",
                log_path.display(),
                log_tail(&log_path)
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn log_tail(path: &Path) -> String {
    match fs::read_to_string(path) {
        Ok(text) => tail_utf8(&text, LOG_TAIL_BYTES).to_string(),
        Err(_) => "(无法读取日志)".to_string(),
    }
}

/// Keep the last `max_bytes` of `text`, moving forward to a UTF-8 boundary so
/// Chinese log lines are never split in the middle of a character.
fn tail_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let start = text.len() - max_bytes;
    let start = text
        .char_indices()
        .find_map(|(index, _)| (index >= start).then_some(index))
        .unwrap_or(text.len());
    &text[start..]
}

/// Ask whether to stop a daemon started by this process. Attached engines are
/// never touched (the handle is `None`).
pub(super) fn stop_owned_daemon(daemon: &mut Option<Child>) -> Result<(), String> {
    let Some(mut child) = daemon.take() else {
        return Ok(());
    };
    if !ask_yes_no("停止本次启动的引擎？[Y/n]: ", true)? {
        DAEMON_PID.store(0, Ordering::SeqCst);
        println!("引擎继续在后台运行。");
        return Ok(());
    }
    DAEMON_PID.store(0, Ordering::SeqCst);
    terminate_child(&mut child);
    println!("引擎已停止。");
    Ok(())
}

/// Stop a daemon without asking, used when the interactive session fails.
pub(super) fn stop_daemon_on_error(daemon: &mut Option<Child>) {
    let Some(mut child) = daemon.take() else {
        return;
    };
    DAEMON_PID.store(0, Ordering::SeqCst);
    terminate_child(&mut child);
}

/// Send SIGTERM and wait for the engine's RAII cleanup, escalating to SIGKILL
/// so a stuck engine cannot leave a TUN behind.
fn terminate_child(child: &mut Child) {
    // SAFETY: the pid belongs to an active child of this process; SIGTERM lets
    // the engine run its normal cleanup path.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    let deadline = Instant::now() + SHUTDOWN_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

pub(super) fn install_signal_handlers() {
    // SAFETY: the handler only calls async-signal-safe `kill`/`_exit`.
    unsafe {
        libc::signal(
            libc::SIGINT,
            handle_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            handle_signal as *const () as libc::sighandler_t,
        );
    }
}

extern "C" fn handle_signal(_: libc::c_int) {
    let pid = DAEMON_PID.load(Ordering::SeqCst);
    if pid > 0 {
        // SAFETY: async-signal-safe; stop only the engine this process started.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
    // SAFETY: async-signal-safe.
    unsafe {
        libc::_exit(130);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_tail_never_splits_a_utf8_character() {
        let text = "日志".repeat(3000);
        let tail = tail_utf8(&text, LOG_TAIL_BYTES);
        assert!(tail.len() <= LOG_TAIL_BYTES);
        assert!(text.ends_with(tail));
        assert!(tail.starts_with('日') || tail.starts_with('志'));
        assert_eq!(tail_utf8("short", LOG_TAIL_BYTES), "short");
    }
}
