//! Data-directory path validation (SPEC §18.6.2).
//!
//! Lexical rules are pure string functions so they run identically on Linux
//! tests and Windows. Filesystem checks (reparse points, directory creation,
//! trial write) go through [`DataDirFs`].

use std::path::{Path, PathBuf};

/// Stable UI error code: empty/relative/otherwise non-absolute path.
pub const CODE_NOT_ABSOLUTE: &str = "data_dir.not_absolute";
/// Stable UI error code: a drive/filesystem root was selected.
pub const CODE_DRIVE_ROOT: &str = "data_dir.drive_root";
/// Stable UI error code: a UNC path (`\\server\share`) was selected.
pub const CODE_UNC: &str = "data_dir.unc";
/// Stable UI error code: a reparse point/symlink was selected.
pub const CODE_REPARSE: &str = "data_dir.reparse_point";
/// Stable UI error code: the selected path is a file, not a directory.
pub const CODE_NOT_DIRECTORY: &str = "data_dir.not_a_directory";
/// Stable UI error code: the directory could not be created.
pub const CODE_CREATE_FAILED: &str = "data_dir.create_failed";
/// Stable UI error code: the metadata probe failed (permissions, I/O).
pub const CODE_INACCESSIBLE: &str = "data_dir.inaccessible";
/// Stable UI error code: the trial write failed.
pub const CODE_NOT_WRITABLE: &str = "data_dir.not_writable";

/// A user-facing data-directory error with a stable code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirError {
    code: &'static str,
    message: &'static str,
    detail: String,
}

impl DataDirError {
    fn new(code: &'static str, message: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            message,
            detail: detail.into(),
        }
    }

    /// Stable machine-readable code (SPEC §18.4.4 shape).
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// Chinese message safe to display.
    pub fn message(&self) -> &'static str {
        self.message
    }

    /// Folded, path-only detail.
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// Convert into the shared UI error type.
    pub fn ui(&self) -> net_core::error::UiError {
        net_core::error::UiError::new(self.code, "config", self.message, Some(self.detail.clone()))
    }
}

fn not_absolute(detail: impl Into<String>) -> DataDirError {
    DataDirError::new(CODE_NOT_ABSOLUTE, "必须选择绝对路径的数据目录", detail)
}

fn drive_root(detail: impl Into<String>) -> DataDirError {
    DataDirError::new(CODE_DRIVE_ROOT, "不能选择盘符或文件系统根目录", detail)
}

fn unc(detail: impl Into<String>) -> DataDirError {
    DataDirError::new(CODE_UNC, "不支持 UNC 网络路径", detail)
}

/// Lexical checks for a data-directory path.
///
/// Accepts a Windows drive-absolute path (`C:\data`, `C:/data`) or a Unix
/// absolute path. Rejects empty text, relative/drive-relative paths, drive and
/// filesystem roots, UNC prefixes and NUL bytes.
pub fn check_path_shape(raw: &str) -> Result<(), DataDirError> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(not_absolute("路径为空"));
    }
    if text.contains('\0') {
        return Err(not_absolute("路径包含 NUL 字节"));
    }
    if text.starts_with("\\\\") || text.starts_with("//") {
        return Err(unc(format!("不是本地绝对路径：{text}")));
    }

    let bytes = text.as_bytes();
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    // On Windows `/foo` is drive-relative, not absolute; only accept it on
    // Unix hosts (used by the Linux tests and future non-Windows frontends).
    let unix_absolute = !cfg!(windows) && text.starts_with('/');

    if drive_absolute {
        let rest = &text[3..];
        if rest.chars().all(|ch| ch == '\\' || ch == '/') {
            return Err(drive_root(format!("盘符根目录：{text}")));
        }
        return Ok(());
    }
    if unix_absolute {
        if text.chars().all(|ch| ch == '/') {
            return Err(drive_root(format!("文件系统根目录：{text}")));
        }
        return Ok(());
    }
    Err(not_absolute(format!("不是绝对路径：{text}")))
}

/// Minimal metadata the validator needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathMeta {
    /// Whether the path is a directory.
    pub is_dir: bool,
    /// Whether the path is a reparse point (Windows) or symlink (Unix).
    pub is_reparse: bool,
}

/// Filesystem seam for data-directory validation.
pub trait DataDirFs: Send + Sync {
    /// `symlink_metadata` equivalent; `None` means the path does not exist.
    fn metadata(&self, path: &Path) -> std::io::Result<Option<PathMeta>>;
    /// Create the directory and any missing ancestors.
    fn create_dir_all(&self, path: &Path) -> std::io::Result<()>;
    /// Write and remove a trial file inside `dir`.
    fn probe_write(&self, dir: &Path) -> std::io::Result<()>;
}

/// Real filesystem implementation.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealDataDirFs;

impl RealDataDirFs {
    /// Construct the real filesystem probe.
    pub fn new() -> Self {
        Self
    }
}

impl DataDirFs for RealDataDirFs {
    fn metadata(&self, path: &Path) -> std::io::Result<Option<PathMeta>> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(Some(PathMeta {
                is_dir: meta.is_dir(),
                is_reparse: is_reparse(&meta),
            })),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn create_dir_all(&self, path: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(path)
    }

    fn probe_write(&self, dir: &Path) -> std::io::Result<()> {
        use std::io::Write as _;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            ".p2p-net-write-probe-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let probe = dir.join(name);
        let result = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&probe)?;
            file.write_all(b"p2p-net")?;
            file.sync_all()?;
            drop(file);
            std::fs::remove_file(&probe)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&probe);
        }
        result
    }
}

#[cfg(windows)]
fn is_reparse(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Validate a selected data directory (SPEC §18.6.2).
///
/// Rejects non-absolute paths, drive/filesystem roots, UNC paths, reparse
/// points (including existing ancestors), files, unwritable directories and
/// directories that cannot be created. On success the directory exists and a
/// trial file was written and removed.
pub fn validate_data_dir(raw: &str, fs: &dyn DataDirFs) -> Result<PathBuf, DataDirError> {
    let text = raw.trim();
    check_path_shape(text)?;
    let path = PathBuf::from(text);

    let mut target = None;
    for ancestor in path.ancestors() {
        match fs.metadata(ancestor) {
            Ok(Some(meta)) => {
                if meta.is_reparse {
                    return Err(DataDirError::new(
                        CODE_REPARSE,
                        "数据目录不能是符号链接或重解析点",
                        format!("{}", ancestor.display()),
                    ));
                }
                if ancestor == path {
                    target = Some(meta);
                }
            }
            Ok(None) => {}
            Err(error) => {
                return Err(DataDirError::new(
                    CODE_INACCESSIBLE,
                    "无法读取数据目录的信息",
                    format!("{}: {error}", ancestor.display()),
                ));
            }
        }
    }

    if target.is_none() {
        fs.create_dir_all(&path).map_err(|error| {
            DataDirError::new(
                CODE_CREATE_FAILED,
                "无法创建数据目录",
                format!("{}: {error}", path.display()),
            )
        })?;
        match fs.metadata(&path) {
            Ok(Some(meta)) => {
                if meta.is_reparse {
                    return Err(DataDirError::new(
                        CODE_REPARSE,
                        "数据目录不能是符号链接或重解析点",
                        format!("{}", path.display()),
                    ));
                }
                if !meta.is_dir {
                    return Err(not_directory(path.display()));
                }
            }
            Ok(None) => {
                return Err(DataDirError::new(
                    CODE_CREATE_FAILED,
                    "数据目录创建后仍然不存在",
                    format!("{}", path.display()),
                ));
            }
            Err(error) => {
                return Err(DataDirError::new(
                    CODE_INACCESSIBLE,
                    "无法读取数据目录的信息",
                    format!("{}: {error}", path.display()),
                ));
            }
        }
    } else if let Some(meta) = target {
        if !meta.is_dir {
            return Err(not_directory(path.display()));
        }
    }

    fs.probe_write(&path).map_err(|error| {
        DataDirError::new(
            CODE_NOT_WRITABLE,
            "数据目录不可写",
            format!("{}: {error}", path.display()),
        )
    })?;
    Ok(path)
}

fn not_directory(detail: impl std::fmt::Display) -> DataDirError {
    DataDirError::new(CODE_NOT_DIRECTORY, "所选路径不是目录", detail.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeFs;
    use std::path::PathBuf;

    #[test]
    fn accepts_absolute_paths_for_the_host_platform() {
        for path in [r"C:\Users\alice\p2p-net data", "D:/数据 目录", r"c:\data"] {
            check_path_shape(path).unwrap_or_else(|error| panic!("{path}: {error:?}"));
        }
        #[cfg(not(windows))]
        for path in ["/tmp/p2p-net", "/home/用户/数据"] {
            check_path_shape(path).unwrap_or_else(|error| panic!("{path}: {error:?}"));
        }
        #[cfg(windows)]
        {
            let error = check_path_shape("/tmp/p2p-net").expect_err("drive-relative");
            assert_eq!(error.code(), CODE_NOT_ABSOLUTE);
        }
    }

    #[test]
    fn rejects_relative_empty_and_drive_relative_paths() {
        for path in [
            "", "   ", "data", r"..\data", "./data", "C:data", "1:\\data",
        ] {
            let error = check_path_shape(path).expect_err(path);
            assert_eq!(error.code(), CODE_NOT_ABSOLUTE, "{path}");
        }
    }

    #[test]
    fn rejects_drive_and_filesystem_roots() {
        for path in [r"C:\", "C:/", "C:\\\\"] {
            let error = check_path_shape(path).expect_err(path);
            assert_eq!(error.code(), CODE_DRIVE_ROOT, "{path}");
        }
        #[cfg(not(windows))]
        {
            let error = check_path_shape("/").expect_err("root");
            assert_eq!(error.code(), CODE_DRIVE_ROOT);
        }
    }

    #[test]
    fn rejects_unc_and_device_prefixes() {
        for path in [
            r"\\server\share",
            r"\\?\C:\data",
            "//server/share",
            "//?/C:/data",
        ] {
            let error = check_path_shape(path).expect_err(path);
            assert_eq!(error.code(), CODE_UNC, "{path}");
        }
    }

    #[test]
    fn rejects_nul_bytes() {
        let error = check_path_shape("C:\\data\0evil").expect_err("nul");
        assert_eq!(error.code(), CODE_NOT_ABSOLUTE);
    }

    #[test]
    fn accepts_an_existing_writable_directory() {
        let fs = FakeFs::new().with_dir(r"C:\data\p2p-net");
        let path = validate_data_dir(r"C:\data\p2p-net", &fs).expect("valid directory");
        assert_eq!(path, PathBuf::from(r"C:\data\p2p-net"));
        assert!(fs.created_dirs().is_empty(), "no directory was created");
    }

    #[test]
    fn creates_a_missing_directory_after_validation() {
        let fs = FakeFs::new().with_dir(r"C:\data");
        let path = validate_data_dir(r"C:\data\p2p-net", &fs).expect("created");
        assert_eq!(path, PathBuf::from(r"C:\data\p2p-net"));
        assert_eq!(fs.created_dirs(), vec![PathBuf::from(r"C:\data\p2p-net")]);
    }

    #[test]
    fn rejects_a_reparse_point() {
        let fs = FakeFs::new().with_reparse(r"C:\data\p2p-net");
        let error = validate_data_dir(r"C:\data\p2p-net", &fs).expect_err("reparse");
        assert_eq!(error.code(), CODE_REPARSE);
    }

    #[test]
    fn rejects_a_reparse_ancestor() {
        // Components so the ancestor walk is exercised on the host platform.
        let (parent, target) = ancestor_paths();
        let fs = FakeFs::new().with_reparse(parent).with_dir(target);
        let error = validate_data_dir(target, &fs).expect_err("ancestor reparse");
        assert_eq!(error.code(), CODE_REPARSE);
    }

    #[test]
    fn rejects_an_existing_file() {
        let fs = FakeFs::new().with_file(r"C:\data\p2p-net");
        let error = validate_data_dir(r"C:\data\p2p-net", &fs).expect_err("file");
        assert_eq!(error.code(), CODE_NOT_DIRECTORY);
    }

    #[test]
    fn reports_creation_and_write_failures() {
        let create = FakeFs::new().fail_create(std::io::ErrorKind::PermissionDenied);
        let error = validate_data_dir(r"C:\data\p2p-net", &create).expect_err("create");
        assert_eq!(error.code(), CODE_CREATE_FAILED);

        let write = FakeFs::new()
            .with_dir(r"C:\data\p2p-net")
            .fail_write(std::io::ErrorKind::PermissionDenied);
        let error = validate_data_dir(r"C:\data\p2p-net", &write).expect_err("write");
        assert_eq!(error.code(), CODE_NOT_WRITABLE);
    }

    #[test]
    fn reports_metadata_failures() {
        let fs = FakeFs::new().fail_metadata(std::io::ErrorKind::PermissionDenied);
        let error = validate_data_dir(r"C:\data\p2p-net", &fs).expect_err("metadata");
        assert_eq!(error.code(), CODE_INACCESSIBLE);
    }

    #[cfg(windows)]
    fn ancestor_paths() -> (&'static str, &'static str) {
        (r"C:\data", r"C:\data\p2p-net")
    }

    #[cfg(not(windows))]
    fn ancestor_paths() -> (&'static str, &'static str) {
        ("/data", "/data/p2p-net")
    }

    #[test]
    fn real_filesystem_accepts_a_fresh_temporary_directory() {
        let root =
            std::env::temp_dir().join(format!("p2p-net-gui-data-dir-{}", std::process::id()));
        let target = root.join("nested").join("data");
        let _ = std::fs::remove_dir_all(&root);
        let path = validate_data_dir(target.to_str().expect("UTF-8 temp path"), &RealDataDirFs)
            .expect("fresh directory validates");
        assert!(path.is_dir());
        let leftovers: Vec<_> = std::fs::read_dir(&path)
            .expect("read data dir")
            .collect::<Result<Vec<_>, _>>()
            .expect("entries");
        assert!(leftovers.is_empty(), "trial file must be removed");
        let _ = std::fs::remove_dir_all(&root);
    }
}
