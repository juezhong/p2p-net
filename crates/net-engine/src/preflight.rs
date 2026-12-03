//! Post-UAC filesystem preflight (ticket 055, SPEC §18.3.3 step 4).
//!
//! The GUI checks the same directories before UAC; the engine repeats the
//! check after elevation because the elevated token may still lack write
//! access to a user-owned directory. Failure is reported as a `fatal` frame
//! and exit code 11.

use std::io;
use std::path::Path;

use net_core::error::UiError;

/// Check the three directories the engine writes to after elevation
/// (SPEC §18.3.3 step 4).
///
/// The GUI repeats the same probe before UAC; this post-UAC copy matters
/// because an elevated token can still lack write access to a directory owned
/// by the medium-integrity caller. Returned codes stay inside the stable
/// §18.4.4 list; the log directory reuses `data_dir.not_writable` because its
/// category is the same "required writable directory" and adding a new code
/// would require a pipe-protocol bump.
pub fn writable_directories(
    config_path: &Path,
    data_dir: &Path,
    log_dir: &Path,
) -> Result<(), UiError> {
    if !directory_is_writable(data_dir).unwrap_or(false) {
        return Err(UiError::new(
            "data_dir.not_writable",
            "data_dir",
            "数据目录不可写",
            Some(data_dir.to_string_lossy().into_owned()),
        ));
    }
    let config_dir = config_path
        .parent()
        .ok_or_else(|| UiError::new("config.io", "config", "配置文件没有父目录", None))?;
    if !directory_is_writable(config_dir).unwrap_or(false) {
        return Err(UiError::new(
            "config.io",
            "config",
            "配置目录不可写",
            Some(config_dir.to_string_lossy().into_owned()),
        ));
    }
    if !directory_is_writable(log_dir).unwrap_or(false) {
        return Err(UiError::new(
            "data_dir.not_writable",
            "data_dir",
            "日志目录不可写",
            Some(log_dir.to_string_lossy().into_owned()),
        ));
    }
    Ok(())
}

/// Whether the current token can create files in `path`.
///
/// On Windows this opens the directory for write access without changing it;
/// on Unix it inspects the permission bits (the engine only runs this check
/// in production on Windows).
pub fn directory_is_writable(path: &Path) -> io::Result<bool> {
    platform_directory_is_writable(path)
}

#[cfg(windows)]
fn platform_directory_is_writable(path: &Path) -> io::Result<bool> {
    crate::platform::windows::directory_is_writable(path)
}

#[cfg(not(windows))]
fn platform_directory_is_writable(path: &Path) -> io::Result<bool> {
    let metadata = std::fs::metadata(path)?;
    Ok(metadata.is_dir() && !metadata.permissions().readonly())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir() -> std::path::PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-engine-preflight-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn an_existing_directory_is_writable() {
        let dir = temp_dir();
        assert!(directory_is_writable(&dir).expect("probe"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_directory_is_an_error() {
        let missing = std::env::temp_dir().join(format!(
            "p2p-net-engine-preflight-missing-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&missing).ok();
        assert!(directory_is_writable(&missing).is_err());
    }

    #[test]
    fn writable_directories_accept_the_three_configured_paths() {
        let dir = temp_dir();
        let config = dir.join("config.toml");
        std::fs::write(&config, "").expect("config file");
        assert_eq!(writable_directories(&config, &dir, &dir), Ok(()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn writable_directories_name_the_failing_directory() {
        let dir = temp_dir();
        let config = dir.join("config.toml");
        std::fs::write(&config, "").expect("config file");

        let missing_data = dir.join("missing-data");
        let error = writable_directories(&config, &missing_data, &dir).expect_err("data");
        assert_eq!(error.code, "data_dir.not_writable");
        assert_eq!(error.category, "data_dir");
        assert!(error.message_zh.contains("数据目录"));
        assert!(error
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("missing-data"));

        let missing_log = dir.join("missing-logs");
        let error = writable_directories(&config, &dir, &missing_log).expect_err("log");
        assert_eq!(error.code, "data_dir.not_writable");
        assert!(error.message_zh.contains("日志目录"));
        assert!(error
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("missing-logs"));

        let missing_config = dir.join("missing-config").join("config.toml");
        let error = writable_directories(&missing_config, &dir, &dir).expect_err("config");
        assert_eq!(error.code, "config.io");
        assert!(error
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("missing-config"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
