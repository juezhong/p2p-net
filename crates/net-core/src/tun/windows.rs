//! Windows Wintun L3 TUN backend (ticket 054, SPEC §18.5).
//!
//! The backend loads the official AMD64 `wintun.dll` from an absolute install
//! path, verifies its SHA256 (and, through `wintun-bindings`'
//! `verify_binary_signature` feature, its Authenticode signer), then owns one
//! adapter whose lifetime is scoped to the returned [`TunHandle`].
//!
//! This module is only compiled for `cfg(windows)`. All pure policy (GUID
//! derivation, route decisions, hash parsing, ownership scoping) lives in
//! [`super::wintun_policy`] and is unit-tested on Linux.
//!
//! Cleanup order (SPEC §18.5.4): the last packet-handle clone drops, then the
//! route is removed, the Wintun session ends and finally the adapter handle
//! closes (`WintunCloseAdapter`, which removes adapters this process created).
//! Sessions are never force-closed; a busy/ambiguous adapter fails with
//! [`TunError::DeviceBusy`] instead.
//!
//! Authenticode status: signature verification is delegated to
//! `wintun-bindings`' `verify_binary_signature` feature, which checks the
//! signer is WireGuard LLC. The SHA256 pin is always enforced by this module.
//! Neither check can be exercised on the Linux development host.

use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use sha2::{Digest, Sha256};
use tracing::warn;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiCallClassInstaller, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsExW, SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceRegistryPropertyW,
    SetupDiSetClassInstallParamsW, DIF_REMOVE, DI_REMOVEDEVICE_GLOBAL, GUID_DEVCLASS_NET, HDEVINFO,
    SPDRP_DEVICEDESC, SP_CLASSINSTALL_HEADER, SP_DEVINFO_DATA, SP_REMOVEDEVICE_PARAMS,
};
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_NOT_FOUND, ERROR_NO_MORE_ITEMS,
    ERROR_OBJECT_ALREADY_EXISTS, NO_ERROR,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    CreateIpForwardEntry2, CreateUnicastIpAddressEntry, DeleteIpForwardEntry2, GetIpForwardEntry2,
    GetIpInterfaceEntry, GetUnicastIpAddressEntry, InitializeIpForwardEntry,
    InitializeIpInterfaceEntry, InitializeUnicastIpAddressEntry, SetIpInterfaceEntry,
    MIB_IPFORWARD_ROW2, MIB_IPINTERFACE_ROW, MIB_UNICASTIPADDRESS_ROW,
};
use windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows_sys::Win32::Networking::WinSock::{
    IpDadStatePreferred, IpPrefixOriginManual, IpSuffixOriginManual, AF_INET, IN_ADDR, IN_ADDR_0,
    MIB_IPPROTO_NETMGMT, SOCKADDR_IN, SOCKADDR_INET,
};
use windows_sys::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, WinBuiltinAdministratorsSid, PSID,
    SECURITY_MAX_SID_SIZE,
};
use windows_sys::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
};
use wintun_bindings::{Adapter, AsyncSession, Wintun};

use crate::config::NetworkConfig;
use crate::embedded::{TunHandle, TunProvider};
use crate::error::{NetError, RouteError, TunError};
use crate::io::{PacketSink, PacketSource};
use crate::sys::{hex_lower, wide};
use crate::tun::wintun_policy::{
    count_other_wintun_devices, decode_sha256_hex, derive_adapter_guid, driver_cleanup_decision,
    existing_route_disposition, is_in_virtual_subnet, is_our_adapter, is_our_cleanup_device,
    parse_wintun_instance_guid, DriverCleanup, ExistingRoute, VIRTUAL_SUBNET_NETWORK,
    VIRTUAL_SUBNET_PREFIX_LEN, WINTUN_DLL_FILENAME, WINTUN_DLL_SHA256_HEX, WINTUN_RING_CAPACITY,
    WINTUN_TUNNEL_TYPE,
};

/// How long the address may take to reach `Preferred` (SPEC §18.5.3).
const ADDRESS_READY_TIMEOUT: Duration = Duration::from_secs(5);
/// Poll interval while waiting for DAD.
const ADDRESS_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Error text used when the configured virtual network is not the one this
/// backend installs a route for.
const UNSUPPORTED_SUBNET: &str =
    "Windows TUN backend only supports the 10.77.0.0/24 virtual network";

/// Validate config, the DLL path and its SHA256 without creating anything.
///
/// This is the free-function form `net-cli`-style callers can use; the engine
/// goes through [`WintunProvider::preflight`].
pub fn preflight(config: &NetworkConfig) -> Result<(), NetError> {
    let dll = default_dll_path()?;
    preflight_with_dll(config, &dll)
}

fn preflight_with_dll(config: &NetworkConfig, dll_path: &Path) -> Result<(), NetError> {
    config.validate()?;
    if !is_in_virtual_subnet(config.virtual_ip.get()) {
        return Err(NetError::Tun(TunError::Io(UNSUPPORTED_SUBNET.to_string())));
    }
    // SHA256 pins the file; `load_wintun` additionally forces the
    // `verify_binary_signature` Authenticode check without creating anything.
    verify_dll_path(dll_path)?;
    let wintun = load_wintun(dll_path)?;
    // A residual adapter we own is reapable; one that is ambiguous or has a
    // live session is `tun.device_busy` (SPEC §18.5.2). The actual create or
    // reap happens in `open`.
    probe_owned_adapter(&wintun, config)?;
    require_route_permission()?;
    Ok(())
}

/// Non-mutating route-permission proxy for the post-UAC preflight.
///
/// Creating the `10.77.0.0/24` route requires an elevated administrator token.
/// Probing by actually adding a route would mutate the machine before the
/// adapter exists, so this checks the effective token's Administrators
/// membership instead. The real `CreateIpForwardEntry2` call remains the
/// authoritative check and is exercised only on a real Windows host.
fn require_route_permission() -> Result<(), NetError> {
    let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut sid_len = SECURITY_MAX_SID_SIZE;
    // SAFETY: `sid` is at least SECURITY_MAX_SID_SIZE bytes and `sid_len` is
    // its size in bytes; both out pointers are valid for the call.
    let ok = unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            std::ptr::null_mut(),
            sid.as_mut_ptr() as PSID,
            &mut sid_len,
        )
    };
    if ok == 0 {
        return Err(NetError::Tun(TunError::Io(format!(
            "CreateWellKnownSid(Administrators) failed: {}",
            io::Error::last_os_error()
        ))));
    }
    let mut is_member = 0;
    // SAFETY: a null token handle means "the effective token of this process";
    // `sid` points at the well-known Administrators SID built above.
    let ok =
        unsafe { CheckTokenMembership(std::ptr::null_mut(), sid.as_ptr() as PSID, &mut is_member) };
    if ok == 0 {
        return Err(NetError::Tun(TunError::Permission));
    }
    if is_member == 0 {
        return Err(NetError::Tun(TunError::Permission));
    }
    Ok(())
}

/// Check for a residual adapter without creating, renaming or deleting one.
///
/// An open error is treated as "no adapter" because `wintun-bindings` folds
/// the not-found case into a generic error; that matches the existing
/// `adapter_exists` behaviour. A matching name+GUID adapter is probed with a
/// short session: success means it is idle residue that `open` may reap, while
/// a busy session fails with `tun.device_busy`.
fn probe_owned_adapter(wintun: &Wintun, config: &NetworkConfig) -> Result<(), NetError> {
    let expected_guid = derive_adapter_guid(&config.tun_name);
    let Ok(existing) = Adapter::open(wintun, &config.tun_name) else {
        return Ok(());
    };
    let actual_name = existing.get_name().unwrap_or_default();
    if !is_our_adapter(
        &actual_name,
        &config.tun_name,
        existing.get_guid(),
        expected_guid,
    ) {
        return Err(NetError::Tun(TunError::DeviceBusy));
    }
    match existing.start_session(WINTUN_RING_CAPACITY) {
        Ok(probe) => {
            drop(probe);
            Ok(())
        }
        Err(_) => Err(NetError::Tun(TunError::DeviceBusy)),
    }
}

/// Default location: `<engine.exe directory>\wintun.dll`.
pub fn default_dll_path() -> Result<PathBuf, NetError> {
    let exe = std::env::current_exe()
        .map_err(|err| TunError::Io(format!("failed to locate net-engine.exe: {err}")))?;
    let dir = exe.parent().ok_or_else(|| {
        TunError::Io("net-engine.exe has no parent directory; cannot locate wintun.dll".into())
    })?;
    Ok(dir.join(WINTUN_DLL_FILENAME))
}

/// Wintun-backed [`TunProvider`] used by the Windows engine (ticket 055).
///
/// Construct with the absolute path of the installed `wintun.dll`, normally
/// [`WintunProvider::from_current_exe`].
pub struct WintunProvider {
    dll_path: PathBuf,
}

impl WintunProvider {
    /// Provider that loads `dll_path` (must be absolute) at open time.
    pub fn new(dll_path: impl Into<PathBuf>) -> Self {
        Self {
            dll_path: dll_path.into(),
        }
    }

    /// Provider for `<dir>\wintun.dll`.
    pub fn from_install_dir(dir: impl AsRef<Path>) -> Self {
        Self::new(dir.as_ref().join(WINTUN_DLL_FILENAME))
    }

    /// Provider for the DLL beside the running executable.
    pub fn from_current_exe() -> Result<Self, NetError> {
        Ok(Self::new(default_dll_path()?))
    }

    /// The DLL path this provider will load.
    pub fn dll_path(&self) -> &Path {
        &self.dll_path
    }

    /// Whether an adapter with `config.tun_name` currently exists.
    ///
    /// Used by `net-engine --self-test-tun` to verify cleanup. It opens the
    /// adapter read-only and never deletes or renames anything.
    pub fn adapter_exists(&self, config: &NetworkConfig) -> Result<bool, NetError> {
        let wintun = load_wintun(&self.dll_path)?;
        match Adapter::open(&wintun, &config.tun_name) {
            Ok(adapter) => {
                drop(adapter);
                Ok(true)
            }
            Err(_) => Ok(false),
        }
    }
}

impl TunProvider for WintunProvider {
    fn preflight(&self, config: &NetworkConfig) -> Result<(), NetError> {
        preflight_with_dll(config, &self.dll_path)
    }

    fn open(&self, config: &NetworkConfig) -> Result<TunHandle, NetError> {
        self.preflight(config)?;

        let wintun = load_wintun(&self.dll_path)?;
        let adapter = open_owned_adapter(&wintun, config)?;
        let luid = adapter.get_luid();

        // Wintun brings the link up only while a session is open. Start it
        // before adding the address, otherwise DAD never leaves `Tentative`
        // and `configure_address` times out (SPEC §18.5.3 step 1).
        let session = adapter
            .start_session(WINTUN_RING_CAPACITY)
            .map_err(map_session_error)?;

        // Any failure before the handle is returned drops `session` and
        // `adapter` (closing/removing a created adapter); the route guard
        // removes a route that was already installed.
        configure_address(luid, config.virtual_ip.get())?;
        configure_mtu(luid, config.mtu)?;
        let route = RouteGuard::install(luid)?;

        let shared = Arc::new(WintunShared {
            route: Some(route),
            session: AsyncSession::from(session),
            adapter: Some(adapter),
        });
        let source: Box<dyn PacketSource> = Box::new(WintunSource {
            shared: Arc::clone(&shared),
            buffer: vec![0; usize::from(config.mtu)],
        });
        let sink: Arc<dyn PacketSink> = Arc::new(WintunSink { shared });
        Ok(TunHandle { source, sink })
    }
}

/// Handles shared by the read and write halves; dropping the last clone runs
/// the SPEC §18.5.4 cleanup order.
struct WintunShared {
    route: Option<RouteGuard>,
    session: AsyncSession,
    adapter: Option<Arc<Adapter>>,
}

impl Drop for WintunShared {
    fn drop(&mut self) {
        // 1. Data plane is already stopped: the last source/sink clone is the
        //    one being dropped. 2. Delete the subnet route.
        if let Some(route) = self.route.take() {
            drop(route);
        }
        // 3. End the session (signals any blocked reader; `Session::drop`
        //    performs `WintunEndSession`). Never force-close as a normal path.
        if let Err(err) = self.session.shutdown() {
            warn!(error = %err, "failed to signal Wintun session shutdown");
        }
        // 4. Close the adapter handle. `WintunCloseAdapter` removes adapters
        //    created through `WintunCreateAdapter`.
        drop(self.adapter.take());
    }
}

struct WintunSource {
    shared: Arc<WintunShared>,
    buffer: Vec<u8>,
}

#[async_trait]
impl PacketSource for WintunSource {
    async fn read_packet(&mut self) -> io::Result<Bytes> {
        let len = self.shared.session.recv(&mut self.buffer).await?;
        Ok(Bytes::copy_from_slice(&self.buffer[..len]))
    }
}

struct WintunSink {
    shared: Arc<WintunShared>,
}

#[async_trait]
impl PacketSink for WintunSink {
    async fn write_packet(&self, packet: &[u8]) -> io::Result<()> {
        self.shared
            .session
            .send(packet)
            .await
            .map(|_written| ())
            .map_err(|err| io::Error::other(format!("Wintun send failed: {err}")))
    }
}

/// Owns the `10.77.0.0/24` route and removes it on drop.
struct RouteGuard {
    luid: NET_LUID_LH,
}

impl RouteGuard {
    fn install(luid: NET_LUID_LH) -> Result<Self, NetError> {
        let row = forward_row(luid);
        let status = unsafe { CreateIpForwardEntry2(&row) };
        match status {
            NO_ERROR => Ok(Self { luid }),
            ERROR_OBJECT_ALREADY_EXISTS => {
                let mut existing = forward_row(luid);
                let status = unsafe { GetIpForwardEntry2(&mut existing) };
                if status != NO_ERROR {
                    return Err(NetError::Route(RouteError::Conflict(format!(
                        "10.77.0.0/24 exists but could not be read back (error {status})"
                    ))));
                }
                let same_interface = unsafe { existing.InterfaceLuid.Value == luid.Value };
                let next_hop =
                    unsafe { sockaddr_ipv4(&existing.NextHop) }.unwrap_or(Ipv4Addr::UNSPECIFIED);
                match existing_route_disposition(same_interface, next_hop) {
                    ExistingRoute::Reuse => Ok(Self { luid }),
                    ExistingRoute::Conflict => Err(NetError::Route(RouteError::Conflict(
                        "10.77.0.0/24 already points at another interface or next hop".into(),
                    ))),
                }
            }
            ERROR_ACCESS_DENIED => Err(NetError::Tun(TunError::Permission)),
            other => Err(NetError::Route(RouteError::AddFailed(format!(
                "CreateIpForwardEntry2 failed with error {other}"
            )))),
        }
    }
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        let row = forward_row(self.luid);
        let status = unsafe { DeleteIpForwardEntry2(&row) };
        if status != NO_ERROR && status != ERROR_NOT_FOUND {
            warn!(
                error = status,
                "failed to delete the 10.77.0.0/24 route; it will be retried on next start"
            );
        }
    }
}

/// Load and verify `wintun.dll`, then open or create our adapter.
fn load_wintun(dll_path: &Path) -> Result<Wintun, NetError> {
    verify_dll_path(dll_path)?;
    // SAFETY: the path is absolute and its SHA256 matches the pinned official
    // AMD64 build; `verify_binary_signature` additionally checks Authenticode
    // and the WireGuard LLC signer.
    match unsafe { wintun_bindings::load_from_path(dll_path) } {
        Ok(wintun) => Ok(wintun),
        Err(first) => {
            // Fallback only: register the application directory for dependency
            // resolution when the direct absolute load failed. This is
            // process-wide, so it is never the first choice.
            let flags = LOAD_LIBRARY_SEARCH_DEFAULT_DIRS | LOAD_LIBRARY_SEARCH_APPLICATION_DIR;
            // SAFETY: plain Win32 call with a bitmask.
            if unsafe { SetDefaultDllDirectories(flags) } == 0 {
                return Err(map_wintun_load("load wintun.dll", &first));
            }
            // SAFETY: same verified absolute path as above.
            unsafe { wintun_bindings::load_from_path(dll_path) }
                .map_err(|second| map_wintun_load("load wintun.dll after loader fallback", &second))
        }
    }
}

fn verify_dll_path(dll_path: &Path) -> Result<(), NetError> {
    if !dll_path.is_absolute() {
        return Err(NetError::Tun(TunError::Io(format!(
            "wintun.dll path must be absolute: {}",
            dll_path.display()
        ))));
    }
    let bytes = std::fs::read(dll_path)
        .map_err(|err| TunError::Io(format!("failed to read {}: {err}", dll_path.display())))?;
    let expected = decode_sha256_hex(WINTUN_DLL_SHA256_HEX)
        .expect("SPEC §18.5.1 SHA256 constant is valid hex");
    let actual = Sha256::digest(&bytes);
    if actual.as_slice() != expected {
        return Err(NetError::Tun(TunError::Io(format!(
            "wintun.dll SHA256 mismatch at {}: expected {}, got {}",
            dll_path.display(),
            WINTUN_DLL_SHA256_HEX,
            hex_lower(&actual)
        ))));
    }
    Ok(())
}

/// Open-first adapter lifecycle (SPEC §18.5.2).
///
/// 1. `Adapter::open(name)`: if it exists and name+GUID match ours, treat it as
///    crash residue, prove no session is active, delete the device instance and
///    recreate it (`WintunCloseAdapter` alone does not remove an *opened*
///    adapter, so the name would stay occupied).
/// 2. Otherwise fail with `tun.device_busy`; never enumerate, rename or delete
///    another product's Wintun adapter.
/// 3. After create, verify the actual name and GUID; if Wintun renamed the
///    adapter anyway, drop the just-created adapter and fail.
fn open_owned_adapter(wintun: &Wintun, config: &NetworkConfig) -> Result<Arc<Adapter>, NetError> {
    let expected_guid = derive_adapter_guid(&config.tun_name);

    if let Ok(existing) = Adapter::open(wintun, &config.tun_name) {
        let actual_name = existing.get_name().unwrap_or_default();
        let actual_guid = existing.get_guid();
        // `wintun-bindings` 0.7 exposes no tunnel-type getter, so ownership is
        // scoped by name + deterministic GUID; a same-name/same-GUID adapter
        // that another product created cannot exist in practice.
        if !is_our_adapter(&actual_name, &config.tun_name, actual_guid, expected_guid) {
            return Err(NetError::Tun(TunError::DeviceBusy));
        }
        // Our own residual adapter. A live session means another engine is
        // running; a successful probe proves the adapter is idle before we
        // delete and recreate it. Deleting the confirmed device instance (not
        // merely closing the opened handle) is required: otherwise
        // `WintunCreateAdapter` still sees the name as occupied.
        match existing.start_session(WINTUN_RING_CAPACITY) {
            Ok(probe) => drop(probe),
            Err(_) => return Err(NetError::Tun(TunError::DeviceBusy)),
        }
        drop(existing);
        delete_residual_adapter(wintun, &config.tun_name, expected_guid)?;
    }

    let adapter = match Adapter::create(
        wintun,
        &config.tun_name,
        WINTUN_TUNNEL_TYPE,
        Some(expected_guid),
    ) {
        Ok(adapter) => adapter,
        Err(err) => return Err(map_adapter_create_error(err)),
    };

    let actual_name = adapter
        .get_name()
        .map_err(|err| TunError::Io(format!("failed to read adapter name: {err}")))?;
    if !is_our_adapter(
        &actual_name,
        &config.tun_name,
        adapter.get_guid(),
        expected_guid,
    ) {
        // Dropping removes the adapter we just created; never leave "name 1".
        drop(adapter);
        return Err(NetError::Tun(TunError::DeviceBusy));
    }
    Ok(adapter)
}

/// Delete one confirmed residual adapter so its name can be reused.
///
/// The caller has already proven name + GUID; this re-checks the frozen
/// `P2PNet Tunnel` description and that no session is active before removing
/// the device instance through the same SetupAPI path as `--cleanup`. Any
/// ambiguity (missing device entry, description mismatch, live session) is
/// `tun.device_busy`; another product's adapter is never touched.
fn delete_residual_adapter(
    wintun: &Wintun,
    tun_name: &str,
    expected_guid: u128,
) -> Result<(), NetError> {
    let devices = WintunDeviceSet::enumerate()?;
    let Some(device) = devices.find(expected_guid) else {
        // The opened adapter is ours, but the device enumerator does not list
        // it; we cannot prove what we would delete. Stay conservative.
        return Err(NetError::Tun(TunError::DeviceBusy));
    };
    if !is_our_cleanup_device(device.guid, expected_guid, &device.description) {
        return Err(NetError::Tun(TunError::DeviceBusy));
    }
    let adapter =
        Adapter::open(wintun, tun_name).map_err(|_| NetError::Tun(TunError::DeviceBusy))?;
    let actual_name = adapter.get_name().unwrap_or_default();
    if !is_our_adapter(&actual_name, tun_name, adapter.get_guid(), expected_guid) {
        drop(adapter);
        return Err(NetError::Tun(TunError::DeviceBusy));
    }
    match adapter.start_session(WINTUN_RING_CAPACITY) {
        Ok(probe) => drop(probe),
        Err(_) => {
            drop(adapter);
            return Err(NetError::Tun(TunError::DeviceBusy));
        }
    }
    drop(adapter);
    devices.remove(expected_guid)?;
    if WintunDeviceSet::enumerate()?.find(expected_guid).is_some() {
        return Err(NetError::Tun(TunError::Io(format!(
            "residual p2p-net adapter {tun_name} survived removal"
        ))));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Uninstall thorough cleanup (ticket 062, SPEC §18.8.5)
// ---------------------------------------------------------------------------

/// Software-device enumerator Wintun uses on Windows 10/11.
///
/// Wintun also supports `ROOT\Wintun` on Windows 7, which v0.2 does not
/// support; cleanup deliberately enumerates only the modern enumerator.
const WINTUN_DEVICE_ENUMERATOR: &str = r"SWD\Wintun";

/// Outcome for p2p-net's own adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterCleanupOutcome {
    /// No adapter with the configured TUN name and deterministic GUID exists.
    Absent,
    /// The adapter was removed.
    Removed,
}

/// What one `--cleanup` run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanupReport {
    /// Whether p2p-net's adapter was absent or removed.
    pub adapter: AdapterCleanupOutcome,
    /// Wintun devices left behind for other products.
    pub other_wintun_adapters: usize,
    /// Whether the shared Wintun driver package was uninstalled.
    pub driver_removed: bool,
}

/// Remove p2p-net's adapter and, only when no other Wintun adapters exist,
/// uninstall the shared driver (SPEC §18.8.5).
///
/// This never enumerates-and-deletes all Wintun adapters: a device is removed
/// only when the deterministic GUID and the `P2PNet Tunnel` description both
/// match, and the live adapter can be opened by the configured name with no
/// active session. Anything ambiguous fails without deleting.
pub fn cleanup_installation(tun_name: &str) -> Result<CleanupReport, NetError> {
    let expected_guid = derive_adapter_guid(tun_name);
    let dll_path = default_dll_path()?;
    let wintun = load_wintun(&dll_path)?;

    let devices = WintunDeviceSet::enumerate()?;
    let other_wintun_adapters = count_other_wintun_devices(
        devices.devices.iter().map(|device| device.guid),
        expected_guid,
    );

    let adapter = match devices.find(expected_guid) {
        Some(device) => {
            let description = device.description.clone();
            if !is_our_cleanup_device(device.guid, expected_guid, &description) {
                return Err(cleanup_refused(format!(
                    "Wintun device {{{:032x}}} has unexpected tunnel description {description:?}; \
                     refusing to delete it. Remove it manually in Device Manager if it is p2p-net's.",
                    expected_guid
                )));
            }
            // The GUID+description pair proves this is the device; opening by
            // name additionally proves the configured name still matches and
            // lets us prove no session is active before removal.
            let adapter = Adapter::open(&wintun, tun_name).map_err(|error| {
                cleanup_refused(format!(
                    "p2p-net adapter {tun_name} exists but could not be opened ({error}); \
                     run --cleanup elevated and stop any engine first"
                ))
            })?;
            let actual_name = adapter.get_name().unwrap_or_default();
            if !is_our_adapter(&actual_name, tun_name, adapter.get_guid(), expected_guid) {
                drop(adapter);
                return Err(NetError::Tun(TunError::DeviceBusy));
            }
            match adapter.start_session(WINTUN_RING_CAPACITY) {
                Ok(probe) => drop(probe),
                Err(_) => {
                    drop(adapter);
                    return Err(NetError::Tun(TunError::DeviceBusy));
                }
            }
            // Dropping an *opened* Wintun handle does not delete the device,
            // so remove the device instance explicitly with SetupAPI.
            drop(adapter);
            devices.remove(expected_guid)?;
            if WintunDeviceSet::enumerate()?.find(expected_guid).is_some() {
                return Err(cleanup_refused(format!(
                    "p2p-net adapter {tun_name} survived removal; remove it in Device Manager"
                )));
            }
            AdapterCleanupOutcome::Removed
        }
        None => {
            // No device with our deterministic GUID. If an adapter with the
            // configured name still opens it belongs to something else (or a
            // different GUID) and is left untouched.
            if let Ok(adapter) = Adapter::open(&wintun, tun_name) {
                let actual_guid = adapter.get_guid();
                drop(adapter);
                if actual_guid == expected_guid {
                    return Err(cleanup_refused(format!(
                        "adapter {tun_name} has the expected GUID but was not found in the \
                         Wintun device set; refusing to delete"
                    )));
                }
            }
            AdapterCleanupOutcome::Absent
        }
    };

    let driver_removed = match driver_cleanup_decision(other_wintun_adapters) {
        DriverCleanup::KeepSharedDriver { .. } => false,
        DriverCleanup::RemoveDriver => {
            // SAFETY: `wintun` is the SHA256/Authenticode-verified official DLL
            // loaded above, and `WintunDeleteDriver` takes no pointers.
            let ok = unsafe { wintun.WintunDeleteDriver() };
            if ok == 0 {
                return Err(cleanup_io("WintunDeleteDriver"));
            }
            true
        }
    };

    Ok(CleanupReport {
        adapter,
        other_wintun_adapters,
        driver_removed,
    })
}

/// One device in the Wintun software-device enumerator.
struct WintunDevice {
    guid: u128,
    description: String,
    info: SP_DEVINFO_DATA,
}

/// Owns the SetupAPI device-information set used for enumeration and removal.
struct WintunDeviceSet {
    handle: HDEVINFO,
    devices: Vec<WintunDevice>,
}

impl WintunDeviceSet {
    fn enumerate() -> Result<Self, NetError> {
        let enumerator = wide(WINTUN_DEVICE_ENUMERATOR);
        // SAFETY: plain SetupAPI call; all pointers are valid for the call and
        // the class GUID is the static network class.
        let handle = unsafe {
            SetupDiGetClassDevsExW(
                &GUID_DEVCLASS_NET,
                enumerator.as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if handle == -1isize {
            return Err(cleanup_io("SetupDiGetClassDevsExW"));
        }
        let mut devices = Vec::new();
        let mut index = 0u32;
        loop {
            let mut info = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            // SAFETY: `info` is the documented out structure and `handle` is a
            // live device-information set.
            let ok = unsafe { SetupDiEnumDeviceInfo(handle, index, &mut info) };
            index += 1;
            if ok == 0 {
                // SAFETY: plain GetLastError.
                let error = unsafe { GetLastError() };
                if error == ERROR_NO_MORE_ITEMS {
                    break;
                }
                continue;
            }
            let Some(instance_id) = device_instance_id(handle, &info) else {
                continue;
            };
            let Some(guid) = parse_wintun_instance_guid(&instance_id) else {
                continue;
            };
            let description = device_description(handle, &info).unwrap_or_default();
            devices.push(WintunDevice {
                guid,
                description,
                info,
            });
        }
        Ok(Self { handle, devices })
    }

    fn find(&self, guid: u128) -> Option<&WintunDevice> {
        self.devices.iter().find(|device| device.guid == guid)
    }

    /// Remove one device instance with `DIF_REMOVE` (the same operation
    /// Wintun's `WintunCloseAdapter` uses for adapters it created).
    fn remove(&self, guid: u128) -> Result<(), NetError> {
        let device = self.find(guid).ok_or_else(|| {
            cleanup_refused(format!(
                "Wintun device {{{guid:032x}}} disappeared before removal"
            ))
        })?;
        let params = SP_REMOVEDEVICE_PARAMS {
            ClassInstallHeader: SP_CLASSINSTALL_HEADER {
                // Wintun's own `AdapterRemoveInstance` sets the header size,
                // not the size of the enclosing params structure.
                cbSize: std::mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32,
                InstallFunction: DIF_REMOVE,
            },
            Scope: DI_REMOVEDEVICE_GLOBAL,
            HwProfile: 0,
        };
        // SAFETY: `params` matches the declared size and `device.info` belongs
        // to `self.handle`.
        let ok = unsafe {
            SetupDiSetClassInstallParamsW(
                self.handle,
                &device.info,
                &params.ClassInstallHeader,
                std::mem::size_of::<SP_REMOVEDEVICE_PARAMS>() as u32,
            )
        };
        if ok == 0 {
            return Err(cleanup_io("SetupDiSetClassInstallParamsW(DIF_REMOVE)"));
        }
        // SAFETY: same handle/device pair as above.
        let ok = unsafe { SetupDiCallClassInstaller(DIF_REMOVE, self.handle, &device.info) };
        if ok == 0 {
            return Err(cleanup_io("SetupDiCallClassInstaller(DIF_REMOVE)"));
        }
        Ok(())
    }
}

impl Drop for WintunDeviceSet {
    fn drop(&mut self) {
        // SAFETY: `handle` was returned by SetupDiGetClassDevsExW and is owned
        // by this set.
        unsafe {
            SetupDiDestroyDeviceInfoList(self.handle);
        }
    }
}

fn device_instance_id(handle: HDEVINFO, info: &SP_DEVINFO_DATA) -> Option<String> {
    let mut required = 0u32;
    // SAFETY: an empty buffer is the documented way to query the size; the
    // call returns FALSE and sets `required`.
    unsafe {
        SetupDiGetDeviceInstanceIdW(handle, info, std::ptr::null_mut(), 0, &mut required);
    }
    if required == 0 {
        return None;
    }
    let mut buffer = vec![0u16; required as usize];
    // SAFETY: the buffer is at least `required` UTF-16 units.
    let ok = unsafe {
        SetupDiGetDeviceInstanceIdW(handle, info, buffer.as_mut_ptr(), required, &mut required)
    };
    if ok == 0 {
        return None;
    }
    Some(utf16_units(&buffer))
}

fn device_description(handle: HDEVINFO, info: &SP_DEVINFO_DATA) -> Option<String> {
    let mut buffer = [0u8; 1024];
    let mut property_type = 0u32;
    let mut required = 0u32;
    // SAFETY: the buffer is writable for its length and `info` belongs to the
    // set; SPDRP_DEVICEDESC is a REG_SZ.
    let ok = unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            handle,
            info,
            SPDRP_DEVICEDESC,
            &mut property_type,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            &mut required,
        )
    };
    if ok == 0 {
        return None;
    }
    let units: Vec<u16> = buffer
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn utf16_units(units: &[u16]) -> String {
    let len = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..len])
}

fn cleanup_io(operation: &str) -> NetError {
    let error = std::io::Error::last_os_error();
    cleanup_refused(format!(
        "{operation} failed: {error}; if an adapter remains, remove it in Device Manager \
         or with pnputil"
    ))
}

fn cleanup_refused(message: impl Into<String>) -> NetError {
    NetError::Tun(TunError::Io(message.into()))
}

/// Disable duplicate address detection for the interface, then add the address
/// and wait for `Preferred` (SPEC §18.5.3 step 1).
fn configure_address(luid: NET_LUID_LH, address: Ipv4Addr) -> Result<(), NetError> {
    // `MIB_UNICASTIPADDRESS_ROW` has no DadTransmits field; Windows takes it
    // from the interface row, so set it before creating the address.
    let mut interface = get_interface_row(luid)?;
    interface.DadTransmits = 0;
    interface.SitePrefixLength = 0;
    let status = unsafe { SetIpInterfaceEntry(&mut interface) };
    if status != NO_ERROR {
        return Err(map_tun_status(
            "SetIpInterfaceEntry(DadTransmits=0)",
            status,
        ));
    }

    let row = unicast_row(luid, address);
    let status = unsafe { CreateUnicastIpAddressEntry(&row) };
    if status != NO_ERROR && status != ERROR_OBJECT_ALREADY_EXISTS {
        return Err(map_tun_status("CreateUnicastIpAddressEntry", status));
    }

    let deadline = Instant::now() + ADDRESS_READY_TIMEOUT;
    loop {
        let mut probe = unicast_row(luid, address);
        let status = unsafe { GetUnicastIpAddressEntry(&mut probe) };
        if status == NO_ERROR {
            if probe.DadState == IpDadStatePreferred {
                return Ok(());
            }
        } else if status != ERROR_NOT_FOUND {
            return Err(map_tun_status("GetUnicastIpAddressEntry", status));
        }
        if Instant::now() >= deadline {
            tracing::error!(
                event = "tun_address_not_ready",
                dad_state = probe.DadState,
                "virtual address did not reach Preferred within the timeout"
            );
            return Err(NetError::Tun(TunError::AddressNotReady));
        }
        std::thread::sleep(ADDRESS_POLL_INTERVAL);
    }
}

/// Write `NlMtu`, then read it back and require an exact match
/// (SPEC §18.5.3 step 2).
fn configure_mtu(luid: NET_LUID_LH, mtu: u16) -> Result<(), NetError> {
    let expected = u32::from(mtu);
    let mut row = get_interface_row(luid)?;
    row.NlMtu = expected;
    row.SitePrefixLength = 0;
    let status = unsafe { SetIpInterfaceEntry(&mut row) };
    if status != NO_ERROR {
        return Err(map_tun_status("SetIpInterfaceEntry(NlMtu)", status));
    }

    let read_back = get_interface_row(luid)?;
    if read_back.NlMtu != expected {
        return Err(NetError::Tun(TunError::MtuMismatch {
            expected,
            actual: read_back.NlMtu,
        }));
    }
    Ok(())
}

fn get_interface_row(luid: NET_LUID_LH) -> Result<MIB_IPINTERFACE_ROW, NetError> {
    let mut row = MIB_IPINTERFACE_ROW::default();
    unsafe { InitializeIpInterfaceEntry(&mut row) };
    row.Family = AF_INET;
    row.InterfaceLuid = luid;
    let status = unsafe { GetIpInterfaceEntry(&mut row) };
    if status != NO_ERROR {
        return Err(map_tun_status("GetIpInterfaceEntry", status));
    }
    Ok(row)
}

fn unicast_row(luid: NET_LUID_LH, address: Ipv4Addr) -> MIB_UNICASTIPADDRESS_ROW {
    let mut row = MIB_UNICASTIPADDRESS_ROW::default();
    unsafe { InitializeUnicastIpAddressEntry(&mut row) };
    row.InterfaceLuid = luid;
    row.Address = ipv4_sockaddr(address);
    row.OnLinkPrefixLength = VIRTUAL_SUBNET_PREFIX_LEN;
    row.PrefixOrigin = IpPrefixOriginManual;
    row.SuffixOrigin = IpSuffixOriginManual;
    row.ValidLifetime = u32::MAX;
    row.PreferredLifetime = u32::MAX;
    // Some Windows builds keep a manually-created address `Tentative` until
    // DAD completes even with DadTransmits=0; seeding Preferred makes the
    // virtual subnet usable immediately.
    row.DadState = IpDadStatePreferred;
    row
}

fn forward_row(luid: NET_LUID_LH) -> MIB_IPFORWARD_ROW2 {
    let mut row = MIB_IPFORWARD_ROW2::default();
    unsafe { InitializeIpForwardEntry(&mut row) };
    row.InterfaceLuid = luid;
    row.DestinationPrefix.Prefix = ipv4_sockaddr(VIRTUAL_SUBNET_NETWORK);
    row.DestinationPrefix.PrefixLength = VIRTUAL_SUBNET_PREFIX_LEN;
    row.NextHop = ipv4_sockaddr(Ipv4Addr::UNSPECIFIED);
    row.Metric = 0;
    row.Protocol = MIB_IPPROTO_NETMGMT;
    row
}

fn ipv4_sockaddr(address: Ipv4Addr) -> SOCKADDR_INET {
    SOCKADDR_INET {
        Ipv4: SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: 0,
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 {
                    // Network byte order in memory.
                    S_addr: u32::from_ne_bytes(address.octets()),
                },
            },
            sin_zero: [0; 8],
        },
    }
}

/// Read an IPv4 `SOCKADDR_INET`; `None` when the family is not AF_INET.
///
/// # Safety
/// The caller guarantees `sock` is an initialized `SOCKADDR_INET`.
unsafe fn sockaddr_ipv4(sock: &SOCKADDR_INET) -> Option<Ipv4Addr> {
    if unsafe { sock.si_family } != AF_INET {
        return None;
    }
    let raw = unsafe { sock.Ipv4.sin_addr.S_un.S_addr };
    Some(Ipv4Addr::from(raw.to_ne_bytes()))
}

fn map_tun_status(operation: &str, status: u32) -> NetError {
    match status {
        ERROR_ACCESS_DENIED => NetError::Tun(TunError::Permission),
        ERROR_OBJECT_ALREADY_EXISTS | ERROR_ALREADY_EXISTS => NetError::Tun(TunError::DeviceBusy),
        other => NetError::Tun(TunError::Io(format!(
            "{operation} failed with error {other}"
        ))),
    }
}

fn map_adapter_create_error(err: wintun_bindings::Error) -> NetError {
    match &err {
        wintun_bindings::Error::Io(io) => match io.raw_os_error() {
            Some(code) if code == ERROR_ACCESS_DENIED as i32 => NetError::Tun(TunError::Permission),
            Some(code)
                if code == ERROR_OBJECT_ALREADY_EXISTS as i32
                    || code == ERROR_ALREADY_EXISTS as i32 =>
            {
                NetError::Tun(TunError::DeviceBusy)
            }
            _ => NetError::Tun(TunError::Io(format!("WintunCreateAdapter failed: {err}"))),
        },
        _ => NetError::Tun(TunError::Io(format!("WintunCreateAdapter failed: {err}"))),
    }
}

fn map_session_error(err: wintun_bindings::Error) -> NetError {
    NetError::Tun(TunError::Io(format!("WintunStartSession failed: {err}")))
}

fn map_wintun_load(operation: &str, err: &wintun_bindings::Error) -> NetError {
    NetError::Tun(TunError::Io(format!("{operation} failed: {err}")))
}
