//! HKCU-backed GUI settings (SPEC §18.6.2).
//!
//! The Windows GUI stores its data-directory pointer under
//! `HKCU\Software\p2p-net\DataDir` (REG_SZ). The local display-name override
//! (fed to the engine as `EngineOptions.hostname` when 058 lands) lives next to
//! it. Both are behind [`GuiSettings`] so Linux tests use the in-memory fake.

use std::io;
use std::path::{Path, PathBuf};

/// GUI-owned per-user settings.
pub trait GuiSettings: Send + Sync {
    /// Read `HKCU\Software\p2p-net\DataDir`; `None` means the value is absent.
    fn read_data_dir(&self) -> io::Result<Option<PathBuf>>;

    /// Write `HKCU\Software\p2p-net\DataDir` as REG_SZ.
    fn write_data_dir(&self, path: &Path) -> io::Result<()>;

    /// Read the optional local display-name override.
    fn read_display_name(&self) -> io::Result<Option<String>>;

    /// Write or clear the optional local display-name override.
    fn write_display_name(&self, name: Option<&str>) -> io::Result<()>;
}

/// Registry subkey shared by every GUI-owned value.
#[cfg(windows)]
const REG_SUBKEY: &str = r"Software\p2p-net";
/// Registry value name for the data-directory pointer.
#[cfg(windows)]
const REG_DATA_DIR: &str = "DataDir";
/// Registry value name for the local display-name override.
#[cfg(windows)]
const REG_DISPLAY_NAME: &str = "DisplayName";

/// Real HKCU-backed settings for Windows.
#[cfg(windows)]
pub struct WindowsSettings;

#[cfg(windows)]
impl WindowsSettings {
    /// Construct the Windows implementation.
    pub fn new() -> Self {
        Self
    }

    fn read_value(name: &str) -> io::Result<Option<String>> {
        use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        match hkcu.open_subkey_with_flags(REG_SUBKEY, KEY_READ) {
            Ok(key) => match key.get_value::<String, _>(name) {
                Ok(value) => Ok(Some(value)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn write_value(name: &str, value: Option<&str>) -> io::Result<()> {
        use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = match hkcu.create_subkey(REG_SUBKEY) {
            Ok((key, _)) => key,
            Err(_) => hkcu.open_subkey_with_flags(REG_SUBKEY, KEY_READ | KEY_WRITE)?,
        };
        match value {
            Some(value) => key.set_value(name, &value),
            None => match key.delete_value(name) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            },
        }
    }
}

#[cfg(windows)]
impl Default for WindowsSettings {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
impl GuiSettings for WindowsSettings {
    fn read_data_dir(&self) -> io::Result<Option<PathBuf>> {
        Ok(Self::read_value(REG_DATA_DIR)?.map(PathBuf::from))
    }

    fn write_data_dir(&self, path: &Path) -> io::Result<()> {
        let text = path.to_string_lossy();
        Self::write_value(REG_DATA_DIR, Some(&text))
    }

    fn read_display_name(&self) -> io::Result<Option<String>> {
        Self::read_value(REG_DISPLAY_NAME)
    }

    fn write_display_name(&self, name: Option<&str>) -> io::Result<()> {
        Self::write_value(REG_DISPLAY_NAME, name)
    }
}

/// Non-Windows placeholder so the workspace still type-checks on Linux.
///
/// The GUI is Windows-only; Linux unit tests use the in-memory fake instead.
#[cfg(not(windows))]
pub struct UnsupportedSettings;

#[cfg(not(windows))]
impl GuiSettings for UnsupportedSettings {
    fn read_data_dir(&self) -> io::Result<Option<PathBuf>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "HKCU settings are only available on Windows",
        ))
    }

    fn write_data_dir(&self, _path: &Path) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "HKCU settings are only available on Windows",
        ))
    }

    fn read_display_name(&self) -> io::Result<Option<String>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "HKCU settings are only available on Windows",
        ))
    }

    fn write_display_name(&self, _name: Option<&str>) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "HKCU settings are only available on Windows",
        ))
    }
}

/// App-private fixed settings (Android, and any shell with no registry).
///
/// The data directory is the app's private files directory and cannot be
/// changed by the user, so `read_data_dir` always answers. The GUI-local
/// display-name override lives in a small file next to the configuration
/// (SPEC §19.6); the engine-facing semantics are unchanged.
pub struct FilesSettings {
    root: PathBuf,
}

impl FilesSettings {
    /// Use `root` as the fixed data directory.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn display_name_path(&self) -> PathBuf {
        self.root.join("gui-display-name.txt")
    }
}

impl GuiSettings for FilesSettings {
    fn read_data_dir(&self) -> io::Result<Option<PathBuf>> {
        Ok(Some(self.root.clone()))
    }

    fn write_data_dir(&self, _path: &Path) -> io::Result<()> {
        // The location is fixed; there is nothing to persist.
        Ok(())
    }

    fn read_display_name(&self) -> io::Result<Option<String>> {
        match std::fs::read_to_string(self.display_name_path()) {
            Ok(text) => {
                let trimmed = text.trim();
                Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn write_display_name(&self, name: Option<&str>) -> io::Result<()> {
        let path = self.display_name_path();
        match name {
            Some(name) => {
                std::fs::create_dir_all(&self.root)?;
                std::fs::write(path, name)
            }
            None => match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            },
        }
    }
}

/// Choose the platform settings implementation.
pub fn system_settings() -> std::sync::Arc<dyn GuiSettings> {
    #[cfg(windows)]
    {
        std::sync::Arc::new(WindowsSettings::new())
    }
    #[cfg(not(windows))]
    {
        std::sync::Arc::new(UnsupportedSettings)
    }
}

/// Registry value names, exposed for diagnostics/tests without duplicating
/// them at call sites.
pub const DATA_DIR_VALUE_NAME: &str = "DataDir";
/// Registry value name for the local display-name override.
pub const DISPLAY_NAME_VALUE_NAME: &str = "DisplayName";
/// Registry subkey shared by all GUI-owned values.
pub const SETTINGS_SUBKEY: &str = r"Software\p2p-net";

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("p2p-net-settings-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn files_settings_use_a_fixed_directory_and_a_display_name_file() {
        let root = temp_root("display");
        let settings = FilesSettings::new(root.clone());

        assert_eq!(settings.read_data_dir().unwrap(), Some(root.clone()));
        assert_eq!(settings.read_display_name().unwrap(), None);

        settings.write_display_name(Some("  张三 ")).unwrap();
        assert_eq!(
            settings.read_display_name().unwrap().as_deref(),
            Some("张三")
        );

        settings.write_display_name(None).unwrap();
        assert_eq!(settings.read_display_name().unwrap(), None);

        // The directory is fixed, so a write is a no-op.
        settings.write_data_dir(Path::new("/elsewhere")).unwrap();
        assert_eq!(settings.read_data_dir().unwrap(), Some(root.clone()));

        let _ = std::fs::remove_dir_all(&root);
    }
}
