//! Application service behind the Tauri commands (ticket 057).
//!
//! Everything here is synchronous and Tauri-free; the command layer wraps each
//! call in `spawn_blocking`. The service owns the data-directory pointer,
//! configuration wizard policy and diagnostics (SPEC §18.6–§18.7).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use net_core::config::{read_config_file, NetworkConfig, VirtualIp};
use net_core::config_store::{create_local_network, update_local_settings};
use net_core::credential::{JoinCredential, JoinNonce};
use net_core::embedded::{ConfigApi, FileConfigApi};
use net_core::error::UiError;
use net_core::reservation::{Reservation, ReservationBook, ReserveMode};

use crate::data_dir::{validate_data_dir, DataDirError, DataDirFs};
use crate::engine::{EngineView, LaunchContext};
use crate::network_identity::{NetworkIdentityService, NetworkSummary};
use crate::pairing::ReservationRow;
use crate::settings::GuiSettings;

/// Configuration file name inside the chosen data directory.
pub const CONFIG_FILE: &str = "config.toml";
/// Reservation file name; never deleted with `config.toml` (SPEC §18.7.6).
pub const RESERVATIONS_FILE: &str = "reservations.toml";

/// Global GUI phase (SPEC §18.7.2), restricted to what ticket 057 can reach.
pub const PHASE_NEEDS_DATA_DIR: &str = "needs_data_dir";
/// No `config.toml` yet.
pub const PHASE_UNCONFIGURED: &str = "unconfigured";
/// `config.toml` exists and parses.
pub const PHASE_CONFIGURED: &str = "configured";
/// `config.toml` exists but cannot be loaded; fail closed.
pub const PHASE_CONFIG_INVALID: &str = "config_invalid";

/// Stable configuration summary for the configured console and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ConfigSummary {
    /// `[network] name`.
    pub network_name: String,
    /// Local virtual IP (`10.77.0.x`).
    pub virtual_ip: String,
    pub role: &'static str,
    /// Number of configured peers.
    pub peer_count: usize,
    /// Configured TUN MTU.
    pub mtu: u16,
    /// Configured TUN name.
    pub tun_name: String,
    /// Configured peers and their local labels (edit screen).
    pub peers: Vec<PeerSummary>,
}

/// One configured peer for the edit screen.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PeerSummary {
    /// Peer virtual IP.
    pub ip: String,
    /// Optional local display label.
    pub label: Option<String>,
}

/// One snapshot the frontend renders.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AppSnapshot {
    pub personal_note: String,
    /// One of the `PHASE_*` strings.
    pub phase: &'static str,
    /// Confirmed data directory; `None` while a selection/repair is required.
    pub data_dir: Option<String>,
    /// `<install>\data` candidate for the data-directory page.
    pub default_data_dir: String,
    /// Why the pointer is unusable; the page must ask for a new selection.
    pub data_dir_error: Option<UiError>,
    /// Configuration summary when `phase == "configured"`.
    pub config: Option<ConfigSummary>,
    /// Load error when `phase == "config_invalid"`.
    pub config_error: Option<UiError>,
    /// GUI-local display name (fed to `EngineOptions.hostname` by ticket 058).
    pub local_display_name: Option<String>,
    /// GUI version.
    pub version: String,
    /// `<install>\logs`.
    pub log_dir: String,
    /// Engine lifecycle view (ticket 058).
    pub engine: EngineView,
    /// Owner reservations read from `reservations.toml` while the engine is
    /// stopped (ticket 060). Always present; the engine snapshot is the
    /// authority while it is running.
    pub offline_reservations: Vec<ReservationRow>,
    /// A corrupt/unreadable `reservations.toml`; fail closed, never treat it as
    /// an empty book (SPEC §18.6.4).
    pub reservations_error: Option<UiError>,
    /// Version-2 network identities enumerated from `networks/` (ticket 14,
    /// SPEC §18.14.1). Always present; empty while the data directory is not
    /// ready.
    pub networks: Vec<NetworkSummary>,
    /// A corrupt or newer-version `networks/` record; fail closed, never treat
    /// it as "no networks".
    pub networks_error: Option<UiError>,
}

/// Result of validating a candidate data directory without persisting it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DataDirCheck {
    /// Path that was checked.
    pub path: String,
    /// Whether the path passed every check.
    pub valid: bool,
    /// Structured reason when invalid.
    pub error: Option<UiError>,
}

#[derive(serde::Serialize)]
pub struct JoinPreview {
    pub inviter: String,
    pub assigned: String,
}

/// Result of joining a network: the receipt is returned exactly once.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct JoinOutcome {
    /// Updated application snapshot.
    pub snapshot: AppSnapshot,
    /// One-time `p2pack1:` receipt for the inviter.
    pub receipt: String,
}

/// Result of an offline (engine stopped) reservation: the credential is
/// returned exactly once and never written to disk.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct OfflineReserveOutcome {
    /// Updated application snapshot, including the new reservation row.
    pub snapshot: AppSnapshot,
    /// Address assigned by the offline allocator.
    pub assigned: String,
    /// One-time `p2pjoin1:` credential.
    pub credential: String,
}

/// Read-only diagnostics overlay data (SPEC §18.7.6).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Diagnostics {
    /// GUI version.
    pub version: String,
    /// Current phase.
    pub phase: &'static str,
    /// Confirmed data directory.
    pub data_dir: Option<String>,
    /// `<data>\config.toml`.
    pub config_path: Option<String>,
    /// `<data>\reservations.toml`.
    pub reservations_path: Option<String>,
    /// Whether `reservations.toml` exists.
    pub reservations_present: bool,
    /// `<install>\logs`.
    pub log_dir: String,
    /// GUI-local display name.
    pub local_display_name: Option<String>,
    /// Configuration summary.
    pub config: Option<ConfigSummary>,
    /// Load error, if any.
    pub config_error: Option<UiError>,
    /// Data-directory pointer error, if any.
    pub data_dir_error: Option<UiError>,
    /// Engine lifecycle view (running panel / diagnostics).
    pub engine: EngineView,
    /// Reservation rows loaded from disk while the engine is stopped.
    pub local_reservations: Vec<ReservationRow>,
    /// Corrupt/unreadable `reservations.toml`, if any.
    pub reservations_error: Option<UiError>,
    /// Read-only tail of the newest `engine-*.log` (ticket 058; export is 060).
    pub engine_log_tail: Option<String>,
}

/// Data-directory resolution: ready, or a selection/repair is required.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DataDirStatus {
    Ready(PathBuf),
    NeedsSelection {
        candidate: PathBuf,
        reason: Option<UiError>,
    },
}

/// Synchronous application service.
pub struct AppService {
    settings: Arc<dyn GuiSettings>,
    fs: Arc<dyn DataDirFs>,
    api: Arc<dyn ConfigApi>,
    default_data_dir: PathBuf,
    log_dir: PathBuf,
    version: String,
}

impl AppService {
    /// Build the service from explicit paths (tests and the Tauri shell).
    pub fn new(
        settings: Arc<dyn GuiSettings>,
        fs: Arc<dyn DataDirFs>,
        api: Arc<dyn ConfigApi>,
        default_data_dir: PathBuf,
        log_dir: PathBuf,
        version: impl Into<String>,
    ) -> Self {
        Self {
            settings,
            fs,
            api,
            default_data_dir,
            log_dir,
            version: version.into(),
        }
    }

    /// Build from the executable location: `<install>\data` and
    /// `<install>\logs` (SPEC §18.6.2).
    pub fn for_executable(
        settings: Arc<dyn GuiSettings>,
        fs: Arc<dyn DataDirFs>,
        executable: &Path,
        version: impl Into<String>,
    ) -> Self {
        let install = install_dir_for_executable(executable);
        Self::new(
            settings,
            fs,
            Arc::new(FileConfigApi::new()),
            install.join("data"),
            install.join("logs"),
            version,
        )
    }

    pub fn first_open(&self) -> AppSnapshot {
        let mut snapshot = self.snapshot();
        if snapshot.phase == PHASE_NEEDS_DATA_DIR && snapshot.data_dir_error.is_none() {
            match self.confirm_data_dir(&snapshot.default_data_dir) {
                Ok(ready) => return ready,
                Err(error) => snapshot.data_dir_error = Some(error),
            }
        }
        snapshot
    }

    /// Current application snapshot.
    pub fn snapshot(&self) -> AppSnapshot {
        let local_display_name = self.read_local_display_name();
        let log_dir = self.log_dir.to_string_lossy().into_owned();
        match self.resolve_data_dir() {
            DataDirStatus::NeedsSelection { reason, .. } => AppSnapshot {
                personal_note: String::new(),
                phase: PHASE_NEEDS_DATA_DIR,
                data_dir: None,
                default_data_dir: self.default_data_dir.to_string_lossy().into_owned(),
                data_dir_error: reason,
                config: None,
                config_error: None,
                local_display_name,
                version: self.version.clone(),
                log_dir,
                engine: EngineView::stopped(),
                offline_reservations: Vec::new(),
                reservations_error: None,
                networks: Vec::new(),
                networks_error: None,
            },
            DataDirStatus::Ready(dir) => {
                let config_path = dir.join(CONFIG_FILE);
                let mut local = net_core::config::LocalSettings::default();
                let (phase, config, config_error) = if config_path.exists() {
                    match read_config_file(&config_path)
                        .and_then(|file| {
                            local = file.local.clone();
                            file.into_network_config()
                        })
                        .map_err(config_error_ui)
                    {
                        Ok(config) => (PHASE_CONFIGURED, Some(summarize(&config, &local)), None),
                        Err(error) => (PHASE_CONFIG_INVALID, None, Some(error)),
                    }
                } else {
                    (PHASE_UNCONFIGURED, None, None)
                };
                let (offline_reservations, reservations_error) = local_reservation_rows(&dir);
                let (networks, networks_error) = local_network_identities(&dir);
                AppSnapshot {
                    personal_note: local.personal_note,
                    phase,
                    data_dir: Some(dir.to_string_lossy().into_owned()),
                    default_data_dir: self.default_data_dir.to_string_lossy().into_owned(),
                    data_dir_error: None,
                    config,
                    config_error,
                    local_display_name,
                    version: self.version.clone(),
                    log_dir,
                    engine: EngineView::stopped(),
                    offline_reservations,
                    reservations_error,
                    networks,
                    networks_error,
                }
            }
        }
    }

    /// Validate a candidate without writing the pointer.
    pub fn validate_candidate(&self, raw: &str) -> DataDirCheck {
        match validate_data_dir(raw, self.fs.as_ref()) {
            Ok(path) => DataDirCheck {
                path: path.to_string_lossy().into_owned(),
                valid: true,
                error: None,
            },
            Err(error) => DataDirCheck {
                path: raw.trim().to_string(),
                valid: false,
                error: Some(data_dir_error(&error)),
            },
        }
    }

    /// Validate, then persist `HKCU\Software\p2p-net\DataDir`.
    pub fn confirm_data_dir(&self, raw: &str) -> Result<AppSnapshot, UiError> {
        let path = validate_data_dir(raw, self.fs.as_ref()).map_err(|error| error.ui())?;
        self.settings.write_data_dir(&path).map_err(|error| {
            settings_error("settings.write_failed", "无法保存数据目录设置", error)
        })?;
        Ok(self.snapshot())
    }

    fn new_config_path(&self) -> Result<PathBuf, UiError> {
        let dir = self.confirmed_data_dir()?;
        let path = dir.join(CONFIG_FILE);
        if path.exists() {
            return Err(config_exists());
        }
        if dir.join(RESERVATIONS_FILE).try_exists().unwrap_or(true) {
            return Err(UiError::new(
                "config.leftover_reservations",
                "config",
                "目录中可能有旧预留，请换目录或在诊断中核对后清理",
                None,
            ));
        }
        Ok(path)
    }

    /// Create the initial `.1` configuration.
    pub fn create_network(
        &self,
        network_name: &str,
        display_name: &str,
    ) -> Result<AppSnapshot, UiError> {
        self.create_network_at(network_name, display_name, "")
    }

    pub fn create_network_at(
        &self,
        network_name: &str,
        display_name: &str,
        address: &str,
    ) -> Result<AppSnapshot, UiError> {
        let config_path = self.new_config_path()?;
        let name = validate_network_name(network_name)?;
        let display_name = normalize_display_name(display_name)?;
        let mut config = if address.trim().is_empty() {
            self.api.creator()
        } else {
            address
                .trim()
                .parse()
                .ok()
                .and_then(|ip| net_core::config_init::config_for_creator_at(ip).ok())
                .ok_or_else(|| {
                    UiError::new(
                        "config.invalid_address",
                        "config",
                        "本机地址须为 10.77.0.1–254",
                        None,
                    )
                })?
        };
        config.name = name;
        self.api.validate(&config)?;
        self.save_with_display(&display_name, || {
            create_local_network(&config_path, &config).map_err(config_error_ui)
        })?;
        Ok(self.snapshot())
    }

    pub fn save_settings(
        &self,
        name: &str,
        display: &str,
        note: &str,
    ) -> Result<AppSnapshot, UiError> {
        let path = self.confirmed_data_dir()?.join(CONFIG_FILE);
        let config = self.api.load(&path)?;
        let name = validate_network_name(name)?;
        let display = normalize_display_name(display)?;
        if note.chars().count() > 256 || note.chars().any(char::is_control) {
            return Err(UiError::new(
                "config.invalid_note",
                "config",
                "个人备注最多 256 个字符，不能包含控制字符",
                None,
            ));
        }
        let local = read_config_file(&path).map_err(config_error_ui)?.local;
        if config.name != name && local.created_here != Some(true) {
            return Err(UiError::new(
                "config.rename_denied",
                "config",
                "只有本机创建的网络可改名",
                None,
            ));
        }
        self.save_with_display(&display, || {
            update_local_settings(&path, &name, note.trim()).map_err(config_error_ui)
        })?;
        Ok(self.snapshot())
    }

    fn decode_join(&self, text: &str) -> Result<(NetworkConfig, JoinCredential), UiError> {
        let config = self.api.joiner(text.trim())?;
        let credential = JoinCredential::decode(text.trim())
            .map_err(|_| UiError::new("config.invalid", "config", "入网凭证无效", None))?;
        Ok((config, credential))
    }

    pub fn preview_join(&self, text: &str) -> Result<JoinPreview, UiError> {
        let (config, credential) = self.decode_join(text)?;
        Ok(JoinPreview {
            inviter: credential.inviter().to_string(),
            assigned: config.virtual_ip.to_string(),
        })
    }

    /// Join with a `p2pjoin1:` credential and return the one-time receipt.
    pub fn join_network(
        &self,
        credential: &str,
        display_name: &str,
    ) -> Result<JoinOutcome, UiError> {
        let config_path = self.new_config_path()?;
        let (config, credential) = self.decode_join(credential)?;
        // Generate the joiner nonce before writing, so a randomness failure
        // cannot leave a config that cannot be acknowledged.
        let joiner_nonce = JoinNonce::generate().map_err(|error| {
            UiError::new(
                "credential.random_failed",
                "config",
                "无法生成入网回执",
                Some(error.to_string()),
            )
        })?;
        let display_name = normalize_display_name(display_name)?;
        self.save_with_display(&display_name, || {
            net_core::config_store::join_local_network(&config_path, &config)
                .map_err(config_error_ui)
        })?;
        let receipt = credential.receipt(joiner_nonce).encode();
        Ok(JoinOutcome {
            snapshot: self.snapshot(),
            receipt,
        })
    }

    /// Set or clear the GUI-local display name.
    pub fn set_local_display_name(&self, name: &str) -> Result<AppSnapshot, UiError> {
        let display_name = normalize_display_name(name)?;
        self.write_display_name(&display_name)?;
        Ok(self.snapshot())
    }

    /// Create a version-2 network identity with default editable names
    /// (ticket 14). Independent of the legacy `config.toml` flow and of the
    /// engine lifecycle.
    pub fn create_network_identity(&self) -> Result<NetworkSummary, UiError> {
        let service = NetworkIdentityService::new(&self.confirmed_data_dir()?);
        service.create()
    }

    /// Rename a version-2 network identity's network name and creator device
    /// name; the network id is never changed.
    pub fn rename_network_identity(
        &self,
        id: &str,
        name: &str,
        device: &str,
    ) -> Result<NetworkSummary, UiError> {
        let service = NetworkIdentityService::new(&self.confirmed_data_dir()?);
        service.rename(id, name, device)
    }

    /// Enumerate every version-2 network identity.
    pub fn list_network_identities(&self) -> Result<Vec<NetworkSummary>, UiError> {
        let service = NetworkIdentityService::new(&self.confirmed_data_dir()?);
        service.list()
    }

    /// Delete `config.toml`, keeping `reservations.toml`.
    pub fn delete_config(&self) -> Result<AppSnapshot, UiError> {
        let data_dir = self.confirmed_data_dir()?;
        self.api.delete(&data_dir.join(CONFIG_FILE))?;
        Ok(self.snapshot())
    }

    /// Whether the engine-stopped configuration face may reserve/acknowledge
    /// (SPEC §18.13.1): initial creator with an empty peer table.
    pub fn offline_reservation_eligible(&self) -> Result<(), UiError> {
        let data_dir = self.confirmed_data_dir()?;
        let config_path = data_dir.join(CONFIG_FILE);
        if !config_path.exists() {
            return Err(not_configured());
        }
        let config = self.api.load(&config_path)?;
        self.api.validate(&config)?;
        if !config.peers.is_empty() {
            return Err(engine_required(format!(
                "已有 {} 个成员，预留与回执必须由运行中的引擎同步",
                config.peers.len()
            )));
        }
        let local = read_config_file(&config_path)
            .map_err(config_error_ui)?
            .local;
        if !net_core::config::allows_initial_allocation(&config, local.created_here) {
            return Err(engine_required("离线预留仅限尚无成员的创建者"));
        }
        Ok(())
    }

    /// Offline config-stage reservation (ordinary permission, no UAC).
    pub fn offline_reserve(&self, mode: ReserveMode) -> Result<OfflineReserveOutcome, UiError> {
        self.offline_reservation_eligible()?;
        let data_dir = self.confirmed_data_dir()?;
        let config_path = data_dir.join(CONFIG_FILE);
        let offered = self.api.reserve_offline(&config_path, mode)?;
        Ok(OfflineReserveOutcome {
            snapshot: self.snapshot(),
            assigned: offered.reservation.assigned.to_string(),
            credential: offered.credential,
        })
    }

    pub fn review_receipt(&self, text: &str, peer: VirtualIp) -> Result<String, UiError> {
        let local = self.local_virtual_ip()?;
        let receipt = crate::pairing::validate_receipt_for_reservation(text, peer, local)?;
        let path = self.confirmed_data_dir()?.join(RESERVATIONS_FILE);
        let book = ReservationBook::load(&path).map_err(|_| {
            UiError::new(
                "config.reservation_store",
                "config",
                "无法查询预留，请检查数据目录后重试",
                None,
            )
        })?;
        book.find_local(peer)
            .filter(|entry| entry.inviter == local && entry.nonce == receipt.nonce())
            .map(|entry| entry.state.as_str().to_owned())
            .ok_or_else(|| {
                UiError::new(
                    "pairing.receipt_mismatch",
                    "pairing",
                    "回执不属于本次邀请，请核对后重新粘贴",
                    None,
                )
            })
    }

    /// Offline acknowledgement of a returned `p2pack1:` receipt. The caller
    /// must first verify the receipt belongs to the explicitly selected
    /// reservation.
    pub fn offline_acknowledge(&self, receipt: &str) -> Result<AppSnapshot, UiError> {
        self.offline_reservation_eligible()?;
        let data_dir = self.confirmed_data_dir()?;
        self.api
            .acknowledge_offline(&data_dir.join(CONFIG_FILE), receipt)?;
        Ok(self.snapshot())
    }

    /// Remove a leftover `reservations.toml`. The caller must be in a state
    /// where the engine is stopped and the user has confirmed the deletion.
    pub fn clear_reservations(&self) -> Result<AppSnapshot, UiError> {
        let data_dir = self.confirmed_data_dir()?;
        match std::fs::remove_file(data_dir.join(RESERVATIONS_FILE)) {
            Ok(()) => Ok(self.snapshot()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(self.snapshot()),
            Err(error) => Err(UiError::new(
                "config.reservation_store",
                "config",
                "无法删除预留文件",
                Some(error.to_string()),
            )),
        }
    }

    /// Build a redacted diagnostics ZIP at the user-selected destination.
    pub fn export_diagnostics(
        &self,
        destination: &Path,
        engine: &EngineView,
    ) -> Result<crate::diagnostics::ExportReport, UiError> {
        let data_dir = match self.resolve_data_dir() {
            DataDirStatus::Ready(dir) => Some(dir),
            DataDirStatus::NeedsSelection { .. } => None,
        };
        crate::diagnostics::export_package(
            destination,
            data_dir.as_deref(),
            &self.log_dir,
            &self.version,
            engine,
        )
    }

    /// Read-only diagnostics for the overlay.
    pub fn diagnostics(&self) -> Diagnostics {
        let snapshot = self.snapshot();
        let (config_path, reservations_path, reservations_present) = match self.resolve_data_dir() {
            DataDirStatus::Ready(dir) => {
                let config = dir.join(CONFIG_FILE);
                let reservations = dir.join(RESERVATIONS_FILE);
                (
                    Some(config.to_string_lossy().into_owned()),
                    Some(reservations.to_string_lossy().into_owned()),
                    reservations.exists(),
                )
            }
            DataDirStatus::NeedsSelection { .. } => (None, None, false),
        };
        Diagnostics {
            version: snapshot.version,
            phase: snapshot.phase,
            data_dir: snapshot.data_dir,
            config_path,
            reservations_path,
            reservations_present,
            log_dir: snapshot.log_dir,
            local_display_name: snapshot.local_display_name,
            config: snapshot.config,
            config_error: snapshot.config_error,
            data_dir_error: snapshot.data_dir_error,
            engine: EngineView::stopped(),
            local_reservations: snapshot.offline_reservations,
            reservations_error: snapshot.reservations_error,
            engine_log_tail: crate::gui_log::read_engine_log_tail(
                &self.log_dir,
                crate::gui_log::ENGINE_LOG_TAIL_BYTES,
            ),
        }
    }

    /// The configured local virtual IP, loaded from the confirmed data
    /// directory. Used by the joiner flow to reject an INVITE for another
    /// address before sending anything (ticket 059).
    pub fn local_virtual_ip(&self) -> Result<VirtualIp, UiError> {
        let data_dir = self.confirmed_data_dir()?;
        let config_path = data_dir.join(CONFIG_FILE);
        if !config_path.exists() {
            return Err(not_configured());
        }
        Ok(self.api.load(&config_path)?.virtual_ip)
    }

    /// Build the engine launch context from the confirmed configuration
    /// (ticket 058). Fails without a data directory or a readable config.
    pub fn launch_context(
        &self,
        engine_path: PathBuf,
        gui_pid: u32,
        pipe_name: String,
        nonce: String,
    ) -> Result<LaunchContext, UiError> {
        let data_dir = self.confirmed_data_dir()?;
        let config_path = data_dir.join(CONFIG_FILE);
        if !config_path.exists() {
            return Err(not_configured());
        }
        let config = self.api.load(&config_path)?;
        self.api.validate(&config)?;
        Ok(LaunchContext {
            engine_path,
            config_path,
            data_dir,
            log_dir: self.log_dir.clone(),
            config,
            display_name: self.read_local_display_name(),
            gui_pid,
            pipe_name,
            nonce,
        })
    }

    /// `<install>\logs`, also used by the GUI log writer.
    pub fn log_dir(&self) -> &Path {
        &self.log_dir
    }

    /// GUI version, as reported in diagnostics.
    pub fn version(&self) -> &str {
        &self.version
    }

    fn resolve_data_dir(&self) -> DataDirStatus {
        match self.settings.read_data_dir() {
            Ok(Some(path)) => match validate_data_dir(&path.to_string_lossy(), self.fs.as_ref()) {
                Ok(valid) => DataDirStatus::Ready(valid),
                Err(error) => DataDirStatus::NeedsSelection {
                    candidate: path,
                    reason: Some(error.ui()),
                },
            },
            Ok(None) => DataDirStatus::NeedsSelection {
                candidate: self.default_data_dir.clone(),
                reason: None,
            },
            Err(error) => DataDirStatus::NeedsSelection {
                candidate: self.default_data_dir.clone(),
                reason: Some(settings_error(
                    "settings.read_failed",
                    "无法读取数据目录设置",
                    error,
                )),
            },
        }
    }

    fn confirmed_data_dir(&self) -> Result<PathBuf, UiError> {
        match self.resolve_data_dir() {
            DataDirStatus::Ready(dir) => Ok(dir),
            DataDirStatus::NeedsSelection { .. } => Err(data_dir_required()),
        }
    }

    fn read_local_display_name(&self) -> Option<String> {
        match self.settings.read_display_name() {
            Ok(Some(name)) => net_core::sys::sanitize_display_name(&name),
            _ => None,
        }
    }

    fn save_with_display(
        &self,
        display: &Option<String>,
        save: impl FnOnce() -> Result<(), UiError>,
    ) -> Result<(), UiError> {
        let previous = self
            .settings
            .read_display_name()
            .map_err(|error| settings_error("settings.read_failed", "无法读取设备名设置", error))?;
        self.write_display_name(display)?;
        if let Err(error) = save() {
            self.write_display_name(&previous)?;
            return Err(error);
        }
        Ok(())
    }

    fn write_display_name(&self, name: &Option<String>) -> Result<(), UiError> {
        self.settings
            .write_display_name(name.as_deref())
            .map_err(|error| settings_error("settings.write_failed", "无法保存显示名设置", error))
    }
}

/// `<install>` directory from the executable path.
pub fn install_dir_for_executable(executable: &Path) -> PathBuf {
    executable
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Validate and normalize a network name for the creator wizard.
pub fn validate_network_name(raw: &str) -> Result<String, UiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(UiError::new(
            "config.invalid_network_name",
            "config",
            "网络名不能为空",
            None,
        ));
    }
    if trimmed.chars().count() > 64 {
        return Err(UiError::new(
            "config.invalid_network_name",
            "config",
            "网络名最多 64 个字符",
            None,
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(UiError::new(
            "config.invalid_network_name",
            "config",
            "网络名不能包含控制字符",
            None,
        ));
    }
    Ok(trimmed.to_string())
}

/// Validate/sanitize an optional display name; empty clears it.
pub fn normalize_display_name(raw: &str) -> Result<Option<String>, UiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match net_core::sys::sanitize_display_name(trimmed) {
        Some(name) => Ok(Some(name)),
        None => Err(UiError::new(
            "config.invalid_display_name",
            "config",
            "显示名不能包含控制字符",
            None,
        )),
    }
}

fn config_error_ui(error: net_core::error::ConfigError) -> UiError {
    net_core::error::NetError::from(error).ui()
}

fn summarize(config: &NetworkConfig, local: &net_core::config::LocalSettings) -> ConfigSummary {
    let role = match local.created_here {
        Some(true) => "creator",
        None if net_core::config::allows_initial_allocation(config, None) => "legacy",
        _ => "joiner",
    };
    ConfigSummary {
        network_name: config.name.clone(),
        virtual_ip: config.virtual_ip.to_string(),
        role,
        peer_count: config.peers.len(),
        mtu: config.mtu,
        tun_name: config.tun_name.clone(),
        peers: config
            .peers
            .iter()
            .map(|peer| PeerSummary {
                ip: peer.virtual_ip.to_string(),
                label: peer.label.clone(),
            })
            .collect(),
    }
}

/// Version-2 network identities for an engine-independent console, loaded from
/// `networks/` (ticket 14, SPEC §18.14.1).
///
/// A missing directory is an empty list; a corrupt or newer-version record is
/// reported and yields no rows so the UI can fail closed.
fn local_network_identities(dir: &Path) -> (Vec<NetworkSummary>, Option<UiError>) {
    match NetworkIdentityService::new(dir).list() {
        Ok(networks) => (networks, None),
        Err(error) => (Vec::new(), Some(error)),
    }
}

/// Rows for an engine-stopped console, loaded from `reservations.toml`.
///
/// A missing file is an empty book; a corrupt file is reported and yields no
/// rows so the UI can fail closed instead of offering a new allocation.
fn local_reservation_rows(dir: &Path) -> (Vec<ReservationRow>, Option<UiError>) {
    let path = dir.join(RESERVATIONS_FILE);
    if !path.exists() {
        return (Vec::new(), None);
    }
    match ReservationBook::load(&path) {
        Ok(book) => (book.entries().iter().map(reservation_row).collect(), None),
        Err(error) => (
            Vec::new(),
            Some(UiError::new(
                "config.reservation_store",
                "config",
                "预留文件无法读取，已停止新的地址分配",
                Some(error.to_string()),
            )),
        ),
    }
}

fn reservation_row(entry: &Reservation) -> ReservationRow {
    ReservationRow {
        epoch: entry.epoch.to_string(),
        assigned: entry.assigned.to_string(),
        inviter: entry.inviter.to_string(),
        state: entry.state.as_str().to_string(),
        session: "idle".to_string(),
        owner: entry.owner,
        persisted: true,
        pending_broadcast: entry.pending_broadcast,
    }
}

fn engine_required(detail: impl Into<String>) -> UiError {
    UiError::new(
        "pairing.engine_required",
        "pairing",
        "该节点需要先启动网络（引擎）才能预留或确认回执",
        Some(detail.into()),
    )
}

fn config_exists() -> UiError {
    UiError::new(
        "config.exists",
        "config",
        "配置已存在，本版本不覆盖现有配置",
        None,
    )
}

fn not_configured() -> UiError {
    UiError::new("config.not_configured", "config", "尚未配置网络", None)
}

fn data_dir_required() -> UiError {
    UiError::new("data_dir.required", "config", "请先确认数据目录", None)
}

fn settings_error(
    code: &'static str,
    message: &'static str,
    error: impl std::fmt::Display,
) -> UiError {
    UiError::new(code, "config", message, Some(error.to_string()))
}

fn data_dir_error(error: &DataDirError) -> UiError {
    error.ui()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_dir::RealDataDirFs;
    use crate::testing::{FakeFs, FakeSettings};
    use net_core::config::load_config;
    use net_core::embedded::ConfigApi;
    use net_core::reservation::ReserveMode;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Fixture {
        root: PathBuf,
        settings: Arc<FakeSettings>,
        service: AppService,
        default_data_dir: PathBuf,
        log_dir: PathBuf,
    }

    fn temp_root(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-gui-app-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create test root");
        path
    }

    fn fixture(tag: &str) -> Fixture {
        let root = temp_root(tag);
        let settings = Arc::new(FakeSettings::new());
        let default_data_dir = root.join("install").join("data");
        let log_dir = root.join("install").join("logs");
        let service = AppService::new(
            settings.clone(),
            Arc::new(RealDataDirFs),
            Arc::new(FileConfigApi::new()),
            default_data_dir.clone(),
            log_dir.clone(),
            "0.2.0-test",
        );
        Fixture {
            root,
            settings,
            service,
            default_data_dir,
            log_dir,
        }
    }

    impl Fixture {
        fn data_dir(&self) -> PathBuf {
            self.root.join("data")
        }

        fn config_path(&self) -> PathBuf {
            self.data_dir().join(CONFIG_FILE)
        }

        fn reservations_path(&self) -> PathBuf {
            self.data_dir().join(RESERVATIONS_FILE)
        }

        fn confirm(&self) -> AppSnapshot {
            let dir = self.data_dir();
            self.service
                .confirm_data_dir(dir.to_str().expect("UTF-8"))
                .expect("confirm data dir")
        }

        fn create(&self) -> AppSnapshot {
            self.confirm();
            self.service
                .create_network("home", "Alice")
                .expect("create network")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn credential() -> JoinCredential {
        JoinCredential::new(
            "10.77.0.1".parse().unwrap(),
            "10.77.0.3".parse().unwrap(),
            vec![
                "10.77.0.1".parse().unwrap(),
                "10.77.0.2".parse().unwrap(),
                "10.77.0.3".parse().unwrap(),
            ],
            JoinNonce::from_bytes([7; 8]),
        )
        .expect("valid credential")
    }

    fn directory_contains_text(dir: &Path, needle: &str) -> bool {
        std::fs::read_dir(dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_file())
            .any(|entry| {
                std::fs::read_to_string(entry.path())
                    .map(|text| text.contains(needle))
                    .unwrap_or(false)
            })
    }

    #[test]
    fn install_dirs_are_derived_from_the_executable() {
        let (executable, install, data, logs) = platform_paths();
        assert_eq!(
            install_dir_for_executable(Path::new(executable)),
            PathBuf::from(install)
        );
        let service = AppService::for_executable(
            Arc::new(FakeSettings::new()),
            Arc::new(RealDataDirFs),
            Path::new(executable),
            "0.2.0",
        );
        assert_eq!(service.default_data_dir, PathBuf::from(data));
        assert_eq!(service.log_dir, PathBuf::from(logs));
    }

    #[cfg(windows)]
    fn platform_paths() -> (&'static str, &'static str, &'static str, &'static str) {
        (
            r"C:\Program Files\p2p-net\p2p-net.exe",
            r"C:\Program Files\p2p-net",
            r"C:\Program Files\p2p-net\data",
            r"C:\Program Files\p2p-net\logs",
        )
    }

    #[cfg(not(windows))]
    fn platform_paths() -> (&'static str, &'static str, &'static str, &'static str) {
        (
            "/opt/p2p-net/bin/p2p-net",
            "/opt/p2p-net/bin",
            "/opt/p2p-net/bin/data",
            "/opt/p2p-net/bin/logs",
        )
    }

    #[test]
    fn first_open_uses_default_without_creating_network() {
        let fixture = fixture("first");
        let opened = fixture.service.first_open();
        assert_eq!(opened.phase, PHASE_UNCONFIGURED);
        assert_eq!(
            fixture.settings.data_dir(),
            Some(fixture.default_data_dir.clone())
        );
        assert!(!fixture.default_data_dir.join(CONFIG_FILE).exists());
        fixture.confirm();
        assert_eq!(
            fixture.service.first_open().data_dir,
            fixture.service.snapshot().data_dir
        );
    }

    #[test]
    fn unusable_default_allows_custom_directory_without_touching_the_file() {
        let fixture = fixture("bad-default");
        std::fs::create_dir_all(fixture.default_data_dir.parent().unwrap()).unwrap();
        std::fs::write(&fixture.default_data_dir, "occupied").unwrap();
        let first = fixture.service.first_open();
        assert_eq!(first.phase, PHASE_NEEDS_DATA_DIR);
        assert!(first.data_dir_error.is_some());
        assert!(fixture.settings.data_dir().is_none());
        assert_eq!(fixture.confirm().phase, PHASE_UNCONFIGURED);
        assert_eq!(fixture.settings.data_dir(), Some(fixture.data_dir()));
        assert_eq!(
            std::fs::read_to_string(&fixture.default_data_dir).unwrap(),
            "occupied"
        );
    }

    #[test]
    fn missing_pointer_requires_selection_and_creates_nothing() {
        let fixture = fixture("missing-pointer");
        let snapshot = fixture.service.snapshot();
        assert_eq!(snapshot.phase, PHASE_NEEDS_DATA_DIR);
        assert_eq!(snapshot.data_dir, None);
        assert_eq!(snapshot.data_dir_error, None);
        assert_eq!(
            snapshot.default_data_dir,
            fixture.default_data_dir.to_string_lossy()
        );
        assert!(!fixture.default_data_dir.exists(), "no silent default");
        assert_eq!(fixture.settings.data_dir(), None);
    }

    #[test]
    fn invalid_pointer_requires_reselection_without_falling_back() {
        let root = temp_root("invalid-pointer");
        let settings = Arc::new(FakeSettings::new().with_data_dir(r"relative\data"));
        let service = AppService::new(
            settings.clone(),
            Arc::new(RealDataDirFs),
            Arc::new(FileConfigApi::new()),
            root.join("install").join("data"),
            root.join("install").join("logs"),
            "0.2.0-test",
        );
        let snapshot = service.first_open();
        assert_eq!(snapshot.phase, PHASE_NEEDS_DATA_DIR);
        assert_eq!(snapshot.data_dir, None);
        let error = snapshot.data_dir_error.expect("reselect reason");
        assert_eq!(error.code, "data_dir.not_absolute");
        assert_eq!(
            settings.data_dir(),
            Some(PathBuf::from(r"relative\data")),
            "the invalid pointer is never rewritten"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reparse_pointer_requires_reselection() {
        let root = temp_root("reparse-pointer");
        // Build the pointer from the platform temp root: `/data/p2p-net` is
        // drive-relative on Windows, so the validator would reject it as
        // not-absolute before it ever checks for a reparse point.
        let pointer = root.join("data").to_string_lossy().into_owned();
        let settings = Arc::new(FakeSettings::new().with_data_dir(&pointer));
        let service = AppService::new(
            settings,
            Arc::new(FakeFs::new().with_reparse(&pointer)),
            Arc::new(FileConfigApi::new()),
            root.join("install").join("data"),
            root.join("install").join("logs"),
            "0.2.0-test",
        );
        let snapshot = service.snapshot();
        assert_eq!(snapshot.phase, PHASE_NEEDS_DATA_DIR);
        assert_eq!(
            snapshot.data_dir_error.expect("reason").code,
            "data_dir.reparse_point"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn settings_read_failure_requires_selection() {
        let root = temp_root("settings-read-error");
        let settings =
            Arc::new(FakeSettings::new().fail_read(std::io::ErrorKind::PermissionDenied));
        let service = AppService::new(
            settings,
            Arc::new(RealDataDirFs),
            Arc::new(FileConfigApi::new()),
            root.join("install").join("data"),
            root.join("install").join("logs"),
            "0.2.0-test",
        );
        let snapshot = service.snapshot();
        assert_eq!(snapshot.phase, PHASE_NEEDS_DATA_DIR);
        assert_eq!(
            snapshot.data_dir_error.expect("reason").code,
            "settings.read_failed"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn confirm_writes_the_pointer_and_reports_unconfigured() {
        let fixture = fixture("confirm");
        let snapshot = fixture.confirm();
        assert_eq!(snapshot.phase, PHASE_UNCONFIGURED);
        assert_eq!(
            snapshot.data_dir,
            Some(fixture.data_dir().to_string_lossy().into_owned())
        );
        assert_eq!(fixture.settings.data_dir(), Some(fixture.data_dir()));
        assert!(fixture.data_dir().is_dir());
    }

    #[test]
    fn snapshot_exposes_the_stored_local_display_name() {
        let root = temp_root("stored-display-name");
        let settings = Arc::new(FakeSettings::new().with_display_name("Alice"));
        let service = AppService::new(
            settings,
            Arc::new(RealDataDirFs),
            Arc::new(FileConfigApi::new()),
            root.join("install").join("data"),
            root.join("install").join("logs"),
            "0.2.0-test",
        );
        assert_eq!(
            service.snapshot().local_display_name.as_deref(),
            Some("Alice")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn confirm_reports_pointer_write_failure() {
        let root = temp_root("pointer-write-failure");
        let settings =
            Arc::new(FakeSettings::new().fail_write(std::io::ErrorKind::PermissionDenied));
        let service = AppService::new(
            settings.clone(),
            Arc::new(RealDataDirFs),
            Arc::new(FileConfigApi::new()),
            root.join("install").join("data"),
            root.join("install").join("logs"),
            "0.2.0-test",
        );
        let dir = root.join("data");
        let error = service
            .confirm_data_dir(dir.to_str().expect("UTF-8"))
            .expect_err("write failure");
        assert_eq!(error.code, "settings.write_failed");
        assert_eq!(settings.data_dir(), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn confirm_rejects_invalid_paths_without_writing_the_pointer() {
        let fixture = fixture("confirm-invalid");
        let error = fixture
            .service
            .confirm_data_dir(r"relative\data")
            .expect_err("invalid path");
        assert_eq!(error.code, "data_dir.not_absolute");
        assert_eq!(fixture.settings.data_dir(), None);
    }

    #[test]
    fn validate_candidate_does_not_persist() {
        let fixture = fixture("validate-candidate");
        let dir = fixture.data_dir();
        let check = fixture
            .service
            .validate_candidate(dir.to_str().expect("UTF-8"));
        assert!(check.valid);
        assert_eq!(check.error, None);
        assert!(dir.is_dir(), "validation may create the directory");
        assert_eq!(fixture.settings.data_dir(), None, "not persisted");
    }

    #[test]
    fn explicit_creator_address_survives_reload_and_rejects_invalid_hosts() {
        let creator = fixture("creator-address");
        creator.confirm();
        for invalid in ["10.77.0.0", "10.77.0.255", "10.88.0.5", "bad"] {
            assert!(creator
                .service
                .create_network_at("home", "", invalid)
                .is_err());
            assert!(!creator.config_path().exists());
        }
        creator
            .service
            .create_network_at("home", "", "10.77.0.5")
            .unwrap();
        let config = creator.service.snapshot().config.unwrap();
        assert_eq!(config.virtual_ip, "10.77.0.5");
        assert_eq!(config.role, "creator");
        creator.service.offline_reservation_eligible().unwrap();
    }

    #[test]
    fn create_network_writes_a_parseable_config_without_starting_anything() {
        let fixture = fixture("create");
        let snapshot = fixture.create();

        assert_eq!(snapshot.phase, PHASE_CONFIGURED);
        assert_eq!(snapshot.config_error, None);
        assert_eq!(snapshot.local_display_name.as_deref(), Some("Alice"));
        let summary = snapshot.config.expect("summary");
        assert_eq!(summary.network_name, "home");
        assert_eq!(summary.virtual_ip, "10.77.0.1");
        assert_eq!(summary.role, "creator");
        assert_eq!(summary.peer_count, 0);
        assert_eq!(summary.mtu, 1160);
        assert_eq!(summary.tun_name, "p2pnet0");

        let config = load_config(&fixture.config_path()).expect("config parses");
        assert_eq!(config.name, "home");
        assert_eq!(config.virtual_ip, "10.77.0.1".parse().unwrap());
        assert!(config.peers.is_empty());
        assert!(!fixture.reservations_path().exists());
        assert_eq!(fixture.settings.display_name().as_deref(), Some("Alice"));
    }

    #[test]
    fn settings_round_trip_without_changing_members_or_address() {
        let creator = fixture("settings-creator");
        creator.create();
        creator
            .service
            .save_settings("新网络", "台式机", "个人备注")
            .unwrap();
        let saved = creator.service.snapshot();
        assert_eq!(saved.local_display_name.as_deref(), Some("台式机"));
        assert_eq!(saved.personal_note, "个人备注");
        let config = load_config(&creator.config_path()).unwrap();
        assert_eq!(config.name, "新网络");
        assert_eq!(config.virtual_ip.to_string(), "10.77.0.1");

        let member = fixture("settings-joiner");
        member.confirm();
        member
            .service
            .join_network(&credential().encode(), "Bob")
            .unwrap();
        let before = load_config(&member.config_path()).unwrap();
        assert!(member
            .service
            .save_settings("越权", "Alice", "备注")
            .is_err());
        assert_eq!(
            member.service.snapshot().local_display_name.as_deref(),
            Some("Bob")
        );
        member
            .service
            .save_settings(&before.name, "手机", "备注")
            .unwrap();
        assert_eq!(member.service.snapshot().personal_note, "备注");
        assert_eq!(load_config(&member.config_path()).unwrap(), before);
    }

    #[test]
    #[cfg(unix)]
    fn failed_new_file_write_preserves_device_name() {
        let fixture = fixture("write-failure");
        fixture.confirm();
        fixture.service.set_local_display_name("原设备").unwrap();
        std::os::unix::fs::symlink(fixture.root.join("missing"), fixture.config_path()).unwrap();
        assert!(fixture.service.create_network("home", "新设备").is_err());
        assert_eq!(fixture.settings.display_name().as_deref(), Some("原设备"));
        assert!(fixture
            .service
            .join_network(&credential().encode(), "新设备")
            .is_err());
        assert_eq!(fixture.settings.display_name().as_deref(), Some("原设备"));
    }

    #[test]
    fn create_network_refuses_to_overwrite_an_existing_config() {
        let fixture = fixture("create-existing");
        fixture.create();
        let before = std::fs::read(fixture.config_path()).expect("read config");
        let error = fixture
            .service
            .create_network("other", "Bob")
            .expect_err("already configured");
        assert_eq!(error.code, "config.exists");
        assert_eq!(
            std::fs::read(fixture.config_path()).expect("read config"),
            before
        );
    }

    #[test]
    fn create_requires_a_confirmed_data_directory() {
        let fixture = fixture("create-no-dir");
        let error = fixture
            .service
            .create_network("home", "Alice")
            .expect_err("no data dir");
        assert_eq!(error.code, "data_dir.required");
        assert!(!fixture.config_path().exists());
    }

    #[test]
    fn preview_validates_without_committing_and_join_refuses_overwrite() {
        let fixture = fixture("preview");
        fixture.confirm();
        let text = credential().encode();
        assert!(fixture.service.preview_join("p2pjoin1:AAAA").is_err());
        let preview = fixture.service.preview_join(&text).unwrap();
        assert_eq!(preview.inviter, "10.77.0.1");
        assert_eq!(preview.assigned, "10.77.0.3");
        assert!(!fixture.config_path().exists());
        fixture.create();
        assert!(fixture.service.join_network(&text, "Bob").is_err());
        assert_eq!(
            fixture.service.snapshot().config.unwrap().network_name,
            "home"
        );
    }

    #[test]
    fn join_writes_the_assigned_address_and_a_one_time_receipt() {
        let fixture = fixture("join");
        fixture.confirm();
        let credential = credential();
        let credential_text = credential.encode();

        let outcome = fixture
            .service
            .join_network(&credential_text, "Bob")
            .expect("join");
        assert_eq!(outcome.snapshot.phase, PHASE_CONFIGURED);
        assert!(outcome.receipt.starts_with("p2pack1:"));
        let receipt =
            net_core::credential::JoinReceipt::decode(&outcome.receipt).expect("receipt decodes");
        assert!(receipt.matches(&credential));
        assert_eq!(fixture.settings.display_name().as_deref(), Some("Bob"));

        let config = load_config(&fixture.config_path()).expect("config parses");
        assert_eq!(config.virtual_ip, "10.77.0.3".parse().unwrap());
        let peers: Vec<String> = config
            .peers
            .iter()
            .map(|peer| peer.virtual_ip.to_string())
            .collect();
        assert_eq!(peers, vec!["10.77.0.1", "10.77.0.2"]);

        assert!(
            !directory_contains_text(&fixture.data_dir(), "p2pack1:"),
            "the receipt must never be written to disk"
        );
        assert!(
            !directory_contains_text(&fixture.data_dir(), &credential_text),
            "the credential must never be written to disk"
        );
    }

    #[test]
    fn join_rejects_an_invalid_credential_without_writing_config() {
        let fixture = fixture("join-invalid");
        fixture.confirm();
        let error = fixture
            .service
            .join_network("not-a-credential", "Bob")
            .expect_err("invalid credential");
        assert_eq!(error.code, "config.invalid");
        assert!(!fixture.config_path().exists());
    }

    #[test]
    fn local_display_name_is_trimmed_rejected_when_invalid_and_clearable() {
        let fixture = fixture("display-name");
        fixture.confirm();

        let snapshot = fixture
            .service
            .set_local_display_name("  Alice  ")
            .expect("set name");
        assert_eq!(snapshot.local_display_name.as_deref(), Some("Alice"));
        assert_eq!(fixture.settings.display_name().as_deref(), Some("Alice"));

        let error = fixture
            .service
            .set_local_display_name("bad\nname")
            .expect_err("control character");
        assert_eq!(error.code, "config.invalid_display_name");
        assert_eq!(fixture.settings.display_name().as_deref(), Some("Alice"));

        let snapshot = fixture
            .service
            .set_local_display_name("   ")
            .expect("clear");
        assert_eq!(snapshot.local_display_name, None);
        assert_eq!(fixture.settings.display_name(), None);
    }

    #[test]
    fn leftover_reservations_block_both_new_network_paths() {
        let fixture = fixture("leftovers");
        fixture.create();
        fixture.service.offline_reserve(ReserveMode::Bare).unwrap();
        fixture.service.delete_config().unwrap();
        assert!(fixture.service.create_network("other", "").is_err());
        assert!(fixture
            .service
            .join_network(&credential().encode(), "")
            .is_err());
        assert!(!fixture.config_path().exists());
    }

    #[test]
    fn delete_removes_config_but_keeps_reservations() {
        let fixture = fixture("delete");
        fixture.create();
        let api = FileConfigApi::new();
        api.reserve_offline(&fixture.config_path(), ReserveMode::Bare)
            .expect("seed reservation");
        assert!(fixture.reservations_path().exists());

        let snapshot = fixture.service.delete_config().expect("delete");
        assert_eq!(snapshot.phase, PHASE_UNCONFIGURED);
        assert!(!fixture.config_path().exists());
        assert!(
            fixture.reservations_path().exists(),
            "reservations.toml must survive delete"
        );
    }

    #[test]
    fn offline_reserve_only_for_the_initial_creator_without_peers() {
        let fixture = fixture("offline-reserve");
        fixture.create();

        assert!(fixture.service.offline_reservation_eligible().is_ok());
        let outcome = fixture
            .service
            .offline_reserve(ReserveMode::Bare)
            .expect("offline reserve");

        assert_eq!(outcome.assigned, "10.77.0.2");
        assert!(outcome.credential.starts_with("p2pjoin1:"));
        assert!(fixture.reservations_path().exists());
        let book = ReservationBook::load(&fixture.reservations_path()).expect("book");
        let entry = book
            .find_local("10.77.0.2".parse().unwrap())
            .expect("entry");
        assert_eq!(
            entry.state,
            net_core::reservation::ReservationState::Offered
        );
        assert!(entry.pending_broadcast, "offline writes stay pending");
        assert!(
            !directory_contains_text(&fixture.data_dir(), &outcome.credential),
            "the one-time credential must never reach disk"
        );
        let row = outcome
            .snapshot
            .offline_reservations
            .iter()
            .find(|row| row.assigned == "10.77.0.2")
            .expect("offline reservation row");
        assert!(row.pending_broadcast);
        assert_eq!(row.state, "offered");
        assert_eq!(row.session, "idle");
        assert!(outcome.snapshot.reservations_error.is_none());
    }

    #[test]
    fn offline_reserve_refuses_joiners_and_creators_with_peers() {
        let joiner = fixture("offline-joiner");
        joiner.confirm();
        joiner
            .service
            .join_network(&credential().encode(), "Bob")
            .expect("join");
        let error = joiner
            .service
            .offline_reserve(ReserveMode::Bare)
            .expect_err("joiner requires the engine");
        assert_eq!(error.code, "pairing.engine_required");
        assert!(error.detail.unwrap().contains("已有"));
        assert!(!joiner.reservations_path().exists());

        let creator = fixture("offline-creator-peer");
        creator.create();
        let mut config = load_config(&creator.config_path()).expect("config");
        config.peers.push(net_core::config::PeerConfig {
            virtual_ip: "10.77.0.2".parse().unwrap(),
            label: None,
        });
        net_core::config_store::write_peers_atomic(&creator.config_path(), &config.peers, None)
            .expect("seed peer");
        let error = creator
            .service
            .offline_reserve(ReserveMode::Bare)
            .expect_err("creator with a peer requires the engine");
        assert_eq!(error.code, "pairing.engine_required");
        assert!(error.detail.unwrap().contains("成员"));
        assert!(!creator.reservations_path().exists());
    }

    #[test]
    fn receipt_review_checks_original_invitation_without_writing() {
        let fixture = fixture("review");
        fixture.create();
        let service = &fixture.service;
        let outcome = service.offline_reserve(ReserveMode::Bare).unwrap();
        let credential = JoinCredential::decode(&outcome.credential).unwrap();
        let receipt = credential.receipt(JoinNonce::from_bytes([9; 8])).encode();
        let peer = outcome.assigned.parse().unwrap();
        let wrong = net_core::credential::JoinReceipt::new(
            credential.inviter(),
            peer,
            JoinNonce::from_bytes([2; 8]),
            JoinNonce::from_bytes([3; 8]),
        )
        .unwrap();
        assert!(service.review_receipt(&wrong.encode(), peer).is_err());
        assert_eq!(service.review_receipt(&receipt, peer).unwrap(), "offered");
        assert_eq!(service.snapshot().offline_reservations[0].state, "offered");
        service.offline_acknowledge(&receipt).unwrap();
        assert_eq!(
            service.review_receipt(&receipt, peer).unwrap(),
            "acknowledged"
        );
    }

    #[test]
    fn legacy_one_keeps_bootstrap_but_cannot_rename_even_after_saving_a_note() {
        let legacy = fixture("legacy-one");
        legacy.confirm();
        let config = net_core::config_init::config_for_creator();
        net_core::config_store::write_config_atomic_new(&legacy.config_path(), &config, None)
            .unwrap();
        let service = &legacy.service;
        service.save_settings(&config.name, "", "备注").unwrap();
        assert_eq!(service.snapshot().config.unwrap().role, "legacy");
        assert!(service.save_settings("改名", "", "").is_err());
        let offered = service.offline_reserve(ReserveMode::Bare).unwrap();
        assert_eq!(offered.assigned, "10.77.0.2");
        let receipt = JoinCredential::decode(&offered.credential)
            .unwrap()
            .receipt(JoinNonce::from_bytes([3; 8]));
        service.offline_acknowledge(&receipt.encode()).unwrap();
    }

    #[test]
    fn last_host_creator_wraps_around_and_skips_reserved_hosts() {
        let owner = fixture("last-host");
        owner.confirm();
        owner
            .service
            .create_network_at("home", "", "10.77.0.254")
            .unwrap();
        for expected in ["10.77.0.1", "10.77.0.2"] {
            assert_eq!(
                owner
                    .service
                    .offline_reserve(ReserveMode::New)
                    .unwrap()
                    .assigned,
                expected
            );
        }
    }

    #[test]
    fn five_invites_one_and_reloads_the_ack_without_granting_creator_rights() {
        let owner = fixture("five");
        owner.confirm();
        owner
            .service
            .create_network_at("home", "", "10.77.0.5")
            .unwrap();
        let first = ReserveMode::At("10.77.0.1".parse().unwrap());
        let offered = owner.service.offline_reserve(first).unwrap();
        assert_eq!(offered.assigned, "10.77.0.1");
        for address in ["10.77.0.1", "10.77.0.5", "10.78.0.2"] {
            assert!(owner
                .service
                .offline_reserve(ReserveMode::At(address.parse().unwrap()))
                .is_err());
        }
        let member = fixture("one");
        member.confirm();
        let preview = member.service.preview_join(&offered.credential).unwrap();
        assert_eq!(preview.inviter, "10.77.0.5");
        assert_eq!(preview.assigned, "10.77.0.1");
        let joined = member
            .service
            .join_network(&offered.credential, "手机")
            .unwrap();
        assert!(owner
            .service
            .review_receipt(&joined.receipt, "10.77.0.2".parse().unwrap())
            .is_err());
        assert_eq!(
            owner
                .service
                .review_receipt(&joined.receipt, "10.77.0.1".parse().unwrap())
                .unwrap(),
            "offered"
        );
        owner.service.offline_acknowledge(&joined.receipt).unwrap();
        let saved = owner.service.snapshot();
        assert_eq!(saved.offline_reservations.len(), 1);
        assert_eq!(saved.config.unwrap().virtual_ip, "10.77.0.5");
        assert_eq!(saved.offline_reservations[0].assigned, "10.77.0.1");
        assert_eq!(saved.offline_reservations[0].state, "acknowledged");
        let config = member.service.snapshot().config.unwrap();
        assert_eq!(config.role, "joiner");
        assert_eq!(config.virtual_ip, "10.77.0.1");
        assert_eq!(config.peers[0].ip, "10.77.0.5");
        assert!(member.service.save_settings("改名", "", "").is_err());
        net_core::config_store::write_peers_atomic(&member.config_path(), &[], None).unwrap();
        assert!(member.service.offline_reserve(ReserveMode::Bare).is_err());
    }

    #[test]
    fn offline_ack_advances_the_reservation_and_keeps_pending_broadcast() {
        let fixture = fixture("offline-ack");
        fixture.create();
        let outcome = fixture
            .service
            .offline_reserve(ReserveMode::Bare)
            .expect("offline reserve");
        let credential = JoinCredential::decode(&outcome.credential).expect("credential decodes");
        let receipt = credential.receipt(JoinNonce::from_bytes([9; 8])).encode();

        let snapshot = fixture
            .service
            .offline_acknowledge(&receipt)
            .expect("offline ack");
        assert_eq!(snapshot.phase, PHASE_CONFIGURED);
        let book = ReservationBook::load(&fixture.reservations_path()).expect("book");
        let entry = book
            .find_local("10.77.0.2".parse().unwrap())
            .expect("entry");
        assert_eq!(
            entry.state,
            net_core::reservation::ReservationState::Acknowledged
        );
        assert!(entry.pending_broadcast);
        assert!(
            load_config(&fixture.config_path())
                .expect("config")
                .peers
                .is_empty(),
            "acknowledgement does not create a member"
        );
        assert_eq!(
            snapshot
                .offline_reservations
                .iter()
                .find(|row| row.assigned == "10.77.0.2")
                .expect("row")
                .state,
            "acknowledged"
        );
    }

    #[test]
    fn offline_reservation_fails_closed_on_a_corrupt_file() {
        let fixture = fixture("offline-corrupt");
        fixture.create();
        std::fs::write(fixture.reservations_path(), "not toml").expect("corrupt file");

        let snapshot = fixture.service.snapshot();
        assert_eq!(
            snapshot.reservations_error.expect("error").code,
            "config.reservation_store"
        );
        assert!(snapshot.offline_reservations.is_empty());

        let error = fixture
            .service
            .offline_reserve(ReserveMode::Bare)
            .expect_err("must fail closed");
        assert_eq!(error.code, "config.reservation_store");
        assert_eq!(
            std::fs::read_to_string(fixture.reservations_path()).unwrap(),
            "not toml",
            "a corrupt file is never silently replaced"
        );
    }

    #[test]
    fn clearing_reservations_keeps_the_configuration_and_logs() {
        let fixture = fixture("clear-reservations");
        fixture.create();
        fixture
            .service
            .offline_reserve(ReserveMode::Bare)
            .expect("reserve");
        std::fs::create_dir_all(&fixture.log_dir).expect("log dir");
        std::fs::write(fixture.log_dir.join("engine-test.log"), "keep").expect("log");

        let snapshot = fixture.service.clear_reservations().expect("clear");
        assert!(!fixture.reservations_path().exists());
        assert!(fixture.config_path().exists());
        assert!(fixture.log_dir.join("engine-test.log").exists());
        assert!(snapshot.offline_reservations.is_empty());
        assert!(snapshot.reservations_error.is_none());
        // Idempotent when the file is already gone.
        fixture.service.clear_reservations().expect("clear again");
    }

    #[test]
    fn invalid_config_is_reported_fail_closed_not_as_unconfigured() {
        let fixture = fixture("invalid-config");
        fixture.confirm();
        std::fs::create_dir_all(fixture.data_dir()).expect("data dir");
        std::fs::write(fixture.config_path(), "not toml").expect("write invalid config");

        let snapshot = fixture.service.snapshot();
        assert_eq!(snapshot.phase, PHASE_CONFIG_INVALID);
        assert_eq!(snapshot.config, None);
        assert_eq!(
            snapshot.config_error.expect("config error").code,
            "config.invalid"
        );

        let snapshot = fixture.service.delete_config().expect("delete invalid");
        assert_eq!(snapshot.phase, PHASE_UNCONFIGURED);
    }

    #[test]
    fn local_virtual_ip_requires_a_configured_network() {
        let fixture = fixture("local-ip");
        fixture.confirm();
        assert_eq!(
            fixture
                .service
                .local_virtual_ip()
                .expect_err("no config")
                .code,
            "config.not_configured"
        );
        fixture
            .service
            .create_network("home", "Alice")
            .expect("create");
        assert_eq!(
            fixture.service.local_virtual_ip().expect("local ip"),
            "10.77.0.1".parse().unwrap()
        );
    }

    #[test]
    fn diagnostics_reports_version_paths_and_summary() {
        let fixture = fixture("diagnostics");
        fixture.create();
        let diagnostics = fixture.service.diagnostics();
        assert_eq!(diagnostics.version, "0.2.0-test");
        assert_eq!(diagnostics.phase, PHASE_CONFIGURED);
        assert_eq!(
            diagnostics.data_dir.as_deref(),
            Some(fixture.data_dir().to_string_lossy().as_ref())
        );
        assert_eq!(
            diagnostics.config_path.as_deref(),
            Some(fixture.config_path().to_string_lossy().as_ref())
        );
        assert_eq!(
            diagnostics.reservations_path.as_deref(),
            Some(fixture.reservations_path().to_string_lossy().as_ref())
        );
        assert!(!diagnostics.reservations_present);
        assert_eq!(diagnostics.log_dir, fixture.log_dir.to_string_lossy());
        assert_eq!(diagnostics.config.expect("summary").network_name, "home");
    }

    #[test]
    fn network_name_and_display_name_rules_are_explicit() {
        assert_eq!(validate_network_name("  home  ").unwrap(), "home");
        for invalid in ["", "   ", "bad\nname"] {
            assert_eq!(
                validate_network_name(invalid).expect_err(invalid).code,
                "config.invalid_network_name"
            );
        }
        assert_eq!(
            normalize_display_name(" Alice ").unwrap().as_deref(),
            Some("Alice")
        );
        assert_eq!(normalize_display_name("  ").unwrap(), None);
        assert_eq!(
            normalize_display_name("bad\nname")
                .expect_err("control")
                .code,
            "config.invalid_display_name"
        );
        let long = "a".repeat(80);
        assert_eq!(
            normalize_display_name(&long)
                .unwrap()
                .unwrap()
                .chars()
                .count(),
            net_core::sys::MAX_DISPLAY_NAME_CHARS
        );
    }

    #[test]
    fn network_identity_snapshot_lists_creators_and_names() {
        let fixture = fixture("identity-snapshot");
        fixture.confirm();
        let created = fixture
            .service
            .create_network_identity()
            .expect("create identity");
        assert!(!created.id.is_empty());
        assert!(!created.creator_id.is_empty());
        assert!(!created.name.is_empty());
        assert!(!created.creator_device.is_empty());

        let snapshot = fixture.service.snapshot();
        assert_eq!(snapshot.networks.len(), 1);
        assert_eq!(snapshot.networks[0].id, created.id);
        assert_eq!(snapshot.networks[0].creator_id, created.creator_id);
        assert_eq!(snapshot.networks[0].name, created.name);
        assert!(snapshot.networks_error.is_none());
    }

    #[test]
    fn network_identity_rename_updates_snapshot_without_changing_id() {
        let fixture = fixture("identity-rename");
        fixture.confirm();
        let created = fixture
            .service
            .create_network_identity()
            .expect("create identity");
        let renamed = fixture
            .service
            .rename_network_identity(&created.id, "新网络", "台式机")
            .expect("rename identity");
        assert_eq!(renamed.id, created.id);
        assert_eq!(renamed.creator_id, created.creator_id);
        assert_eq!(renamed.name, "新网络");
        assert_eq!(renamed.creator_device, "台式机");
        assert_eq!(fixture.service.snapshot().networks[0].name, "新网络");
    }

    #[test]
    fn network_identity_requires_a_confirmed_data_directory() {
        let fixture = fixture("identity-no-dir");
        let error = fixture
            .service
            .create_network_identity()
            .expect_err("no data dir");
        assert_eq!(error.code, "data_dir.required");
        assert!(fixture
            .service
            .list_network_identities()
            .expect_err("no data dir")
            .code
            .starts_with("data_dir."));
    }
}
