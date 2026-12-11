//! Android JNI bridge and TUN fd provider (tickets 068/069, SPEC §19.3).
//!
//! Kotlin owns the Android VPN lifecycle (`VpnService`, consent, foreground
//! notification) and calls these functions once the fd is established. Rust
//! owns the fd after `detachFd()` and runs the embedded engine on it.
//!
//! Every blocking JNI call runs off the UI thread; the only Activity methods
//! invoked are `startVpnService`/`stopVpnService`, which are safe to call from
//! a background thread (Kotlin posts the actual start to the UI thread).

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex, OnceLock};

use bytes::Bytes;
use jni::objects::{GlobalRef, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use net_core::config::NetworkConfig;
use net_core::embedded::{TunHandle, TunProvider};
use net_core::error::{NetError, UiError};
use net_core::io::{PacketSink, PacketSource};
use tokio::io::unix::AsyncFd;

use p2p_net_gui_core::engine::EngineView;
use p2p_net_gui_core::runtime::RuntimeEvents;
use tauri::{AppHandle, Emitter};

use crate::android_runtime::AndroidRuntime;

/// Fields emitted by the Android runtime, identical to the Windows names so
/// `gui/src` needs no platform branch (SPEC §19.7).
const ENGINE_CHANGED: &str = "engine-changed";
const ENGINE_EVENT: &str = "engine-event";
const ENGINE_GAP: &str = "engine-gap";
const ENGINE_INSTANCE_CHANGED: &str = "engine-instance-changed";
const LOCAL_NETWORK_CHANGED: &str = "local-network-changed";

/// The Activity captured in `MainActivity.onCreate`.
static ACTIVITY: OnceLock<Arc<Mutex<GlobalRef>>> = OnceLock::new();
/// The JVM used to re-attach background threads.
static VM: OnceLock<Arc<JavaVM>> = OnceLock::new();
/// The one runtime the service callbacks drive.
static RUNTIME: OnceLock<Arc<AndroidRuntime>> = OnceLock::new();

/// Tauri event sink for the Android runtime.
pub struct AndroidEvents {
    app: AppHandle,
}

impl AndroidEvents {
    /// Wrap the application handle that receives engine events.
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

impl RuntimeEvents for AndroidEvents {
    fn engine_changed(&self, view: &EngineView) {
        let _ = self.app.emit(ENGINE_CHANGED, view.clone());
    }

    fn engine_event(&self, event: &net_core::embedded::SequencedEvent) {
        let _ = self.app.emit(ENGINE_EVENT, event.clone());
    }

    fn engine_gap(&self, expected: net_core::embedded::Seq, got: net_core::embedded::Seq) {
        let _ = self.app.emit(
            ENGINE_GAP,
            (expected.get().to_string(), got.get().to_string()),
        );
    }

    fn engine_instance_changed(&self, instance_id: &str, event_seq: net_core::embedded::Seq) {
        let _ = self.app.emit(
            ENGINE_INSTANCE_CHANGED,
            (instance_id.to_string(), event_seq.get().to_string()),
        );
    }

    fn local_network_changed(&self, granted: bool) {
        let _ = self.app.emit(LOCAL_NETWORK_CHANGED, granted);
    }
}

/// Store the runtime built in `setup`, so service callbacks can reach it.
///
/// Activity recreation can run `setup` again; the first runtime wins and the
/// engine is never duplicated (SPEC §19.2 "单实例").
pub fn install_runtime(runtime: Arc<AndroidRuntime>) -> Arc<AndroidRuntime> {
    Arc::clone(RUNTIME.get_or_init(|| runtime))
}

/// The runtime installed by the first `setup`, if any.
pub fn runtime_handle() -> Option<Arc<AndroidRuntime>> {
    RUNTIME.get().map(Arc::clone)
}

/// The Activity and JVM captured by `nativeAttach`, if available.
pub fn endpoint() -> Option<(Arc<JavaVM>, Arc<Mutex<GlobalRef>>)> {
    Some((Arc::clone(VM.get()?), Arc::clone(ACTIVITY.get()?)))
}

fn runtime() -> Option<Arc<AndroidRuntime>> {
    runtime_handle()
}

fn read_string(env: &mut JNIEnv<'_>, value: &JString<'_>) -> String {
    match env.get_string(value) {
        Ok(text) => std::borrow::Cow::from(&*text).into_owned(),
        Err(_) => String::new(),
    }
}

/// `MainActivity.onCreate` registers the Activity and JVM.
#[no_mangle]
pub extern "system" fn Java_com_p2pnet_android_MainActivity_nativeAttach(
    env: JNIEnv,
    this: JObject,
) {
    if ACTIVITY.get().is_some() {
        return;
    }
    let Ok(vm) = env.get_java_vm() else { return };
    let Ok(reference) = env.new_global_ref(&this) else {
        return;
    };
    let _ = VM.set(Arc::new(vm));
    let _ = ACTIVITY.set(Arc::new(Mutex::new(reference)));
}

/// VPN consent was denied or the user revoked it from the system dialog.
#[no_mangle]
pub extern "system" fn Java_com_p2pnet_android_MainActivity_nativeVpnDenied(
    mut env: JNIEnv,
    _this: JObject,
    code: JString,
    message: JString,
) {
    let code = read_string(&mut env, &code);
    let message = read_string(&mut env, &message);
    if let Some(runtime) = runtime() {
        runtime.fail_with(&code, &message);
    }
}

/// The `VpnService` established the interface and detached the fd.
#[no_mangle]
pub extern "system" fn Java_com_p2pnet_android_P2pVpnService_nativeEngineStart(
    mut env: JNIEnv,
    _this: JObject,
    fd: jni::sys::jint,
    data_dir: JString,
    hostname: JString,
) {
    let data_dir = read_string(&mut env, &data_dir);
    let hostname = read_string(&mut env, &hostname);
    if let Some(runtime) = runtime() {
        tauri::async_runtime::spawn(async move {
            runtime.start_engine(fd, data_dir, hostname).await;
        });
    }
}

/// The service could not establish the interface.
#[no_mangle]
pub extern "system" fn Java_com_p2pnet_android_P2pVpnService_nativeEngineFailed(
    mut env: JNIEnv,
    _this: JObject,
    code: JString,
    message: JString,
) {
    let code = read_string(&mut env, &code);
    let message = read_string(&mut env, &message);
    if let Some(runtime) = runtime() {
        runtime.fail_with(&code, &message);
    }
}

/// Android 17 same-LAN permission state (granted or revoked).
#[no_mangle]
pub extern "system" fn Java_com_p2pnet_android_MainActivity_nativeLocalNetwork(
    _env: JNIEnv,
    _this: JObject,
    granted: jni::sys::jboolean,
) {
    if let Some(runtime) = runtime() {
        runtime.set_local_network(granted != 0);
    }
}

/// The notification action asked to stop the tunnel.
#[no_mangle]
pub extern "system" fn Java_com_p2pnet_android_P2pVpnService_nativeDisconnectRequested(
    _env: JNIEnv,
    _this: JObject,
) {
    if let Some(runtime) = runtime() {
        runtime.disconnect_requested();
    }
}

/// The default network changed (Wi-Fi↔cellular). The link layer reconnects;
/// this only re-baselines the UI so peer rows never stay stale (SPEC §19.5).
#[no_mangle]
pub extern "system" fn Java_com_p2pnet_android_P2pVpnService_nativeNetworkChanged(
    _env: JNIEnv,
    _this: JObject,
) {
    if let Some(runtime) = runtime() {
        runtime.network_changed();
    }
}

/// The system revoked the VPN or another VPN took over (`onRevoke`).
#[no_mangle]
pub extern "system" fn Java_com_p2pnet_android_P2pVpnService_nativeRevoked(
    _env: JNIEnv,
    _this: JObject,
) {
    if let Some(runtime) = runtime() {
        runtime.revoked();
    }
}

/// Ask the Activity to open the system share sheet for an app-private file.
pub fn share_file(path: &str) -> Result<(), UiError> {
    let (vm, activity) = endpoint().ok_or_else(|| {
        UiError::new(
            "vpn.no_activity",
            "engine",
            "Android 界面尚未就绪，请重试",
            None,
        )
    })?;
    let mut env = vm.attach_current_thread().map_err(|error| {
        UiError::new(
            "vpn.jni",
            "engine",
            "无法连接 Android 运行时",
            Some(error.to_string()),
        )
    })?;
    let path = env.new_string(path).map_err(|error| {
        UiError::new(
            "vpn.jni",
            "engine",
            "无法传递诊断包路径",
            Some(error.to_string()),
        )
    })?;
    let argument = JObject::from(path);
    let activity = activity
        .lock()
        .map_err(|_| UiError::new("vpn.jni", "engine", "Android 运行时已失效", None))?;
    env.call_method(
        activity.as_obj(),
        "shareFile",
        "(Ljava/lang/String;)V",
        &[JValue::Object(&argument)],
    )
    .map_err(|error| {
        UiError::new(
            "diagnostics.share_failed",
            "data_dir",
            "无法打开系统分享面板",
            Some(error.to_string()),
        )
    })?;
    Ok(())
}

/// TUN provider over the `VpnService` fd (SPEC §19.3).
pub struct FdTunProvider {
    fd: i32,
}

impl FdTunProvider {
    /// Own `fd` (already detached by Kotlin).
    pub fn new(fd: i32) -> Self {
        Self { fd }
    }
}

impl TunProvider for FdTunProvider {
    fn preflight(&self, _config: &NetworkConfig) -> Result<(), NetError> {
        // The fd comes from an established VpnService; nothing else to check.
        Ok(())
    }

    fn open(&self, _config: &NetworkConfig) -> Result<TunHandle, NetError> {
        // SAFETY: `detachFd()` transferred ownership to Rust; this is the only
        // `OwnedFd` created from it.
        let owned = unsafe { OwnedFd::from_raw_fd(self.fd) };
        // SAFETY: `owned` owns the descriptor for the whole registration and
        // the AsyncFd is dropped before the fd is closed.
        let async_fd = unsafe { AsyncFd::register(owned) }.map_err(|error| {
            NetError::Internal(format!("register VpnService fd with AsyncFd: {error}"))
        })?;
        let shared = Arc::new(async_fd);
        Ok(TunHandle {
            source: Box::new(FdSource {
                fd: Arc::clone(&shared),
            }),
            sink: Arc::new(FdSink { fd: shared }),
        })
    }
}

struct FdSource {
    fd: Arc<AsyncFd<OwnedFd>>,
}

#[async_trait::async_trait]
impl PacketSource for FdSource {
    async fn read_packet(&mut self) -> std::io::Result<Bytes> {
        let mut buffer = vec![0u8; 65_536];
        loop {
            let mut guard = self.fd.readable().await?;
            match guard.try_io(|inner| {
                let count = unsafe {
                    libc::read(
                        inner.get_ref().as_raw_fd(),
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                    )
                };
                if count < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(count as usize)
                }
            }) {
                Ok(Ok(count)) => return Ok(Bytes::copy_from_slice(&buffer[..count])),
                Ok(Err(error)) => return Err(error),
                Err(_would_block) => continue,
            }
        }
    }
}

struct FdSink {
    fd: Arc<AsyncFd<OwnedFd>>,
}

#[async_trait::async_trait]
impl PacketSink for FdSink {
    async fn write_packet(&self, packet: &[u8]) -> std::io::Result<()> {
        loop {
            let mut guard = self.fd.writable().await?;
            match guard.try_io(|inner| {
                let count = unsafe {
                    libc::write(
                        inner.get_ref().as_raw_fd(),
                        packet.as_ptr().cast(),
                        packet.len(),
                    )
                };
                if count < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(count as usize)
                }
            }) {
                // Packet semantics: a short write is an error, never a loop.
                Ok(Ok(count)) if count == packet.len() => return Ok(()),
                Ok(Ok(count)) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        format!("short TUN write: {count}/{}", packet.len()),
                    ))
                }
                Ok(Err(error)) => return Err(error),
                Err(_would_block) => continue,
            }
        }
    }
}
