// Shared test doubles for the GUI core tests.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::data_dir::{DataDirFs, PathMeta};
use crate::settings::GuiSettings;

/// In-memory filesystem for data-directory validation.
#[derive(Default)]
pub(crate) struct FakeFs {
    meta: Mutex<HashMap<PathBuf, PathMeta>>,
    create_error: Mutex<Option<io::ErrorKind>>,
    write_error: Mutex<Option<io::ErrorKind>>,
    meta_error: Mutex<Option<io::ErrorKind>>,
    created: Mutex<Vec<PathBuf>>,
}

impl FakeFs {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_dir(self, path: &str) -> Self {
        self.insert(
            path,
            PathMeta {
                is_dir: true,
                is_reparse: false,
            },
        );
        self
    }

    pub(crate) fn with_file(self, path: &str) -> Self {
        self.insert(
            path,
            PathMeta {
                is_dir: false,
                is_reparse: false,
            },
        );
        self
    }

    pub(crate) fn with_reparse(self, path: &str) -> Self {
        self.insert(
            path,
            PathMeta {
                is_dir: true,
                is_reparse: true,
            },
        );
        self
    }

    pub(crate) fn fail_create(self, kind: io::ErrorKind) -> Self {
        *self.create_error.lock().unwrap() = Some(kind);
        self
    }

    pub(crate) fn fail_write(self, kind: io::ErrorKind) -> Self {
        *self.write_error.lock().unwrap() = Some(kind);
        self
    }

    pub(crate) fn fail_metadata(self, kind: io::ErrorKind) -> Self {
        *self.meta_error.lock().unwrap() = Some(kind);
        self
    }

    pub(crate) fn created_dirs(&self) -> Vec<PathBuf> {
        self.created.lock().unwrap().clone()
    }

    fn insert(&self, path: &str, meta: PathMeta) {
        self.meta.lock().unwrap().insert(PathBuf::from(path), meta);
    }

    fn io_error(&self, kind: io::ErrorKind, action: &str, path: &Path) -> io::Error {
        io::Error::new(kind, format!("{action} {}", path.display()))
    }
}

impl DataDirFs for FakeFs {
    fn metadata(&self, path: &Path) -> io::Result<Option<PathMeta>> {
        if let Some(kind) = *self.meta_error.lock().unwrap() {
            return Err(io::Error::new(kind, "metadata failure"));
        }
        Ok(self.meta.lock().unwrap().get(path).copied())
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        if let Some(kind) = *self.create_error.lock().unwrap() {
            return Err(self.io_error(kind, "create", path));
        }
        self.created.lock().unwrap().push(path.to_path_buf());
        self.insert(
            path.to_str().expect("test path is UTF-8"),
            PathMeta {
                is_dir: true,
                is_reparse: false,
            },
        );
        Ok(())
    }

    fn probe_write(&self, dir: &Path) -> io::Result<()> {
        if let Some(kind) = *self.write_error.lock().unwrap() {
            return Err(self.io_error(kind, "probe", dir));
        }
        Ok(())
    }
}

/// In-memory replacement for `HKCU\Software\p2p-net`.
#[derive(Default)]
pub(crate) struct FakeSettings {
    inner: Mutex<FakeSettingsInner>,
}

#[derive(Default)]
struct FakeSettingsInner {
    data_dir: Option<PathBuf>,
    display_name: Option<String>,
    read_error: Option<io::ErrorKind>,
    write_error: Option<io::ErrorKind>,
}

impl FakeSettings {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_data_dir(self, path: &str) -> Self {
        self.inner.lock().unwrap().data_dir = Some(PathBuf::from(path));
        self
    }

    pub(crate) fn with_display_name(self, name: &str) -> Self {
        self.inner.lock().unwrap().display_name = Some(name.to_string());
        self
    }

    pub(crate) fn fail_read(self, kind: io::ErrorKind) -> Self {
        self.inner.lock().unwrap().read_error = Some(kind);
        self
    }

    pub(crate) fn fail_write(self, kind: io::ErrorKind) -> Self {
        self.inner.lock().unwrap().write_error = Some(kind);
        self
    }

    pub(crate) fn data_dir(&self) -> Option<PathBuf> {
        self.inner.lock().unwrap().data_dir.clone()
    }

    pub(crate) fn display_name(&self) -> Option<String> {
        self.inner.lock().unwrap().display_name.clone()
    }
}

impl GuiSettings for FakeSettings {
    fn read_data_dir(&self) -> io::Result<Option<PathBuf>> {
        let inner = self.inner.lock().unwrap();
        if let Some(kind) = inner.read_error {
            return Err(io::Error::new(kind, "read data dir"));
        }
        Ok(inner.data_dir.clone())
    }

    fn write_data_dir(&self, path: &Path) -> io::Result<()> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(kind) = inner.write_error {
            return Err(io::Error::new(kind, "write data dir"));
        }
        inner.data_dir = Some(path.to_path_buf());
        Ok(())
    }

    fn read_display_name(&self) -> io::Result<Option<String>> {
        let inner = self.inner.lock().unwrap();
        if let Some(kind) = inner.read_error {
            return Err(io::Error::new(kind, "read display name"));
        }
        Ok(inner.display_name.clone())
    }

    fn write_display_name(&self, name: Option<&str>) -> io::Result<()> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(kind) = inner.write_error {
            return Err(io::Error::new(kind, "write display name"));
        }
        inner.display_name = name.map(ToString::to_string);
        Ok(())
    }
}
