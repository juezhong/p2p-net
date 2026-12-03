//! Platform implementations for the GUI engine boundary (ticket 058).
//!
//! The Windows half is the only place allowed to call `ShellExecuteExW` for the
//! privileged engine, `CreateProcessW` for the unprivileged `--version` probe,
//! the WebView2 registry probe, `BCryptGenRandom` and the named-pipe client.
//! Linux builds get explicit “unsupported” implementations so the core state
//! machine and tests compile everywhere.

use std::io;
use std::path::Path;
use std::sync::Arc;

use net_core::error::UiError;
#[cfg(windows)]
use net_core::sys::wide;

use crate::engine::{EngineLauncher, EngineProbe, EngineVersion, LaunchFs, WebViewProbe};

// ---------------------------------------------------------------------------
// Randomness (128-bit pipe suffix and nonce)
// ---------------------------------------------------------------------------

/// Source of cryptographic random bytes for the pipe name and nonce.
pub trait RandomSource: Send + Sync {
    /// Fill `buffer` completely.
    fn fill(&self, buffer: &mut [u8]) -> io::Result<()>;
}

/// Generate a 128-bit value as 32 lowercase hex characters.
pub fn generate_token(random: &dyn RandomSource) -> io::Result<String> {
    let mut bytes = [0u8; 16];
    random.fill(&mut bytes)?;
    Ok(net_core::sys::hex_lower(&bytes))
}

/// Generate `\\.\pipe\p2p-net-<32 hex>`.
pub fn generate_pipe_name(random: &dyn RandomSource) -> io::Result<String> {
    Ok(format!(
        "{}{}",
        net_core::ipc::PIPE_NAME_PREFIX,
        generate_token(random)?
    ))
}

/// Platform CSPRNG.
pub fn system_random() -> Arc<dyn RandomSource> {
    #[cfg(windows)]
    {
        Arc::new(WindowsRandom)
    }
    #[cfg(not(windows))]
    {
        Arc::new(UnixRandom)
    }
}

#[cfg(windows)]
struct WindowsRandom;

#[cfg(windows)]
impl RandomSource for WindowsRandom {
    fn fill(&self, buffer: &mut [u8]) -> io::Result<()> {
        use std::ptr::null_mut;
        use windows_sys::Win32::Security::Cryptography::{
            BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        };
        let status = unsafe {
            BCryptGenRandom(
                null_mut(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(io::Error::other(format!(
                "BCryptGenRandom failed with status {status:#x}"
            )));
        }
        Ok(())
    }
}

#[cfg(not(windows))]
struct UnixRandom;

#[cfg(not(windows))]
impl RandomSource for UnixRandom {
    fn fill(&self, buffer: &mut [u8]) -> io::Result<()> {
        use std::io::Read as _;
        std::fs::File::open("/dev/urandom")?.read_exact(buffer)
    }
}

// ---------------------------------------------------------------------------
// Pre-UAC filesystem checks
// ---------------------------------------------------------------------------

/// Real filesystem probe used by the UAC-preflight.
pub struct RealLaunchFs;

impl LaunchFs for RealLaunchFs {
    fn is_file(&self, path: &Path) -> bool {
        std::fs::metadata(path)
            .map(|metadata| metadata.is_file())
            .unwrap_or(false)
    }

    fn ensure_writable_dir(&self, path: &Path) -> Result<(), UiError> {
        use std::io::Write as _;
        std::fs::create_dir_all(path).map_err(|error| {
            UiError::new(
                "data_dir.not_writable",
                "data_dir",
                "数据目录不可写",
                Some(format!("{}: {error}", path.display())),
            )
        })?;
        let probe = path.join(format!(".p2p-net-write-test-{}", std::process::id()));
        let result = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&probe)
            .and_then(|mut file| file.write_all(b"p2p-net"));
        let _ = std::fs::remove_file(&probe);
        result.map_err(|error| {
            UiError::new(
                "data_dir.not_writable",
                "data_dir",
                "数据目录不可写",
                Some(format!("{}: {error}", path.display())),
            )
        })
    }
}

/// Real filesystem checks.
pub fn real_launch_fs() -> Arc<dyn LaunchFs> {
    Arc::new(RealLaunchFs)
}

/// Default engine launcher.
pub fn system_launcher() -> Arc<dyn EngineLauncher> {
    #[cfg(windows)]
    {
        Arc::new(WindowsLauncher)
    }
    #[cfg(not(windows))]
    {
        Arc::new(UnsupportedLauncher)
    }
}

/// Default `--version` probe.
pub fn system_probe() -> Arc<dyn EngineProbe> {
    #[cfg(windows)]
    {
        Arc::new(WindowsProbe)
    }
    #[cfg(not(windows))]
    {
        Arc::new(UnsupportedProbe)
    }
}

/// Default WebView2 probe.
pub fn system_webview() -> Arc<dyn WebViewProbe> {
    #[cfg(windows)]
    {
        Arc::new(WindowsWebView)
    }
    #[cfg(not(windows))]
    {
        Arc::new(UnsupportedWebView)
    }
}

#[cfg(not(windows))]
struct UnsupportedLauncher;

#[cfg(not(windows))]
impl EngineLauncher for UnsupportedLauncher {
    fn launch(&self, _context: &crate::engine::LaunchContext) -> crate::engine::LaunchOutcome {
        crate::engine::LaunchOutcome::Failed(UiError::new(
            "engine.preflight_failed",
            "engine",
            "启动引擎仅支持 Windows",
            None,
        ))
    }
}

#[cfg(not(windows))]
struct UnsupportedProbe;

#[cfg(not(windows))]
impl EngineProbe for UnsupportedProbe {
    fn version(&self, _engine_path: &Path) -> Result<EngineVersion, UiError> {
        Err(UiError::new(
            "engine.preflight_failed",
            "engine",
            "引擎版本检查仅支持 Windows",
            None,
        ))
    }
}

#[cfg(not(windows))]
struct UnsupportedWebView;

#[cfg(not(windows))]
impl WebViewProbe for UnsupportedWebView {
    fn available(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Windows: ShellExecuteExW launch and process handle
// ---------------------------------------------------------------------------

#[cfg(windows)]
struct WindowsLauncher;

#[cfg(windows)]
impl EngineLauncher for WindowsLauncher {
    fn launch(&self, context: &crate::engine::LaunchContext) -> crate::engine::LaunchOutcome {
        use std::mem::{size_of, zeroed};
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_CANCELLED};
        use windows_sys::Win32::System::Threading::GetProcessId;
        use windows_sys::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

        let verb = wide("runas");
        let file = wide(&context.engine_path.to_string_lossy());
        let parameters = wide(&context.parameters());
        let mut info: SHELLEXECUTEINFOW = unsafe { zeroed() };
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = parameters.as_ptr();
        info.lpDirectory = null_mut();
        info.nShow = SW_HIDE;

        // SAFETY: `info` is a valid, NUL-terminated set of pointers that
        // outlive the call; `ShellExecuteExW` fills `hProcess`.
        let started = unsafe { ShellExecuteExW(&mut info) };
        if started == 0 {
            let code = unsafe { GetLastError() };
            return if code == ERROR_CANCELLED {
                crate::engine::LaunchOutcome::Cancelled
            } else {
                crate::engine::LaunchOutcome::Failed(UiError::new(
                    "engine.launch_failed",
                    "engine",
                    "无法启动提权引擎",
                    Some(format!("ShellExecuteExW 失败，Win32 错误 {code}")),
                ))
            };
        }
        if info.hProcess.is_null() {
            return crate::engine::LaunchOutcome::Failed(UiError::new(
                "engine.launch_failed",
                "engine",
                "提权引擎已启动但没有进程句柄",
                None,
            ));
        }
        let pid = unsafe { GetProcessId(info.hProcess) };
        crate::engine::LaunchOutcome::Launched(Arc::new(WindowsProcess {
            handle: info.hProcess,
            pid,
        }))
    }
}

#[cfg(windows)]
struct WindowsProcess {
    handle: windows_sys::Win32::Foundation::HANDLE,
    pid: u32,
}

// SAFETY: a process handle is a kernel object reference; `WaitForSingleObject`
// and `GetExitCodeProcess` are safe to call from multiple threads.
#[cfg(windows)]
unsafe impl Send for WindowsProcess {}
#[cfg(windows)]
unsafe impl Sync for WindowsProcess {}

#[cfg(windows)]
impl Drop for WindowsProcess {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
impl crate::engine::LaunchedProcess for WindowsProcess {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn wait(&self, timeout: Option<std::time::Duration>) -> crate::engine::WaitOutcome {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, WaitForSingleObject, INFINITE,
        };
        let milliseconds = match timeout {
            Some(duration) => duration.as_millis().min(u32::MAX as u128) as u32,
            None => INFINITE,
        };
        let result = unsafe { WaitForSingleObject(self.handle, milliseconds) };
        match result {
            WAIT_OBJECT_0 => {
                let mut code = 0u32;
                let ok = unsafe { GetExitCodeProcess(self.handle, &mut code) };
                if ok == 0 {
                    crate::engine::WaitOutcome::Exited(u32::MAX)
                } else {
                    crate::engine::WaitOutcome::Exited(code)
                }
            }
            WAIT_TIMEOUT => crate::engine::WaitOutcome::TimedOut,
            _ => crate::engine::WaitOutcome::TimedOut,
        }
    }
}

// ---------------------------------------------------------------------------
// Windows: `net-engine --version` probe via CreateProcessW
// ---------------------------------------------------------------------------

#[cfg(windows)]
struct WindowsProbe;

#[cfg(windows)]
impl EngineProbe for WindowsProbe {
    fn version(&self, engine_path: &Path) -> Result<EngineVersion, UiError> {
        let output = run_version_probe(engine_path).map_err(|error| {
            UiError::new(
                "engine.preflight_failed",
                "engine",
                "无法读取引擎版本",
                Some(error.to_string()),
            )
        })?;
        crate::engine::parse_version_output(&output).ok_or_else(|| {
            UiError::new(
                "engine.preflight_failed",
                "engine",
                "引擎版本输出无法识别",
                Some(output.trim().to_string()),
            )
        })
    }
}

#[cfg(windows)]
fn run_version_probe(engine_path: &Path) -> io::Result<String> {
    use std::mem::{size_of, zeroed};
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, GetExitCodeProcess, WaitForSingleObject, CREATE_NO_WINDOW,
        PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
    };

    let pipe_security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    };
    let mut read_handle = INVALID_HANDLE_VALUE;
    let mut write_handle = INVALID_HANDLE_VALUE;
    // SAFETY: both out-pointers are valid; the handles inherit into the child.
    let created = unsafe { CreatePipe(&mut read_handle, &mut write_handle, &pipe_security, 0) };
    if created == 0 {
        return Err(io::Error::last_os_error());
    }

    let application = wide(&engine_path.to_string_lossy());
    let mut command_line = wide(&format!("\"{}\" --version", engine_path.display()));
    let mut startup: STARTUPINFOW = unsafe { zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    startup.dwFlags = STARTF_USESTDHANDLES;
    startup.hStdInput = null_mut();
    startup.hStdOutput = write_handle;
    startup.hStdError = write_handle;
    let mut process: PROCESS_INFORMATION = unsafe { zeroed() };

    // SAFETY: all pointers reference live buffers for the duration of the call.
    let started = unsafe {
        CreateProcessW(
            application.as_ptr(),
            command_line.as_mut_ptr(),
            null_mut(),
            null_mut(),
            1,
            CREATE_NO_WINDOW,
            null_mut(),
            null_mut(),
            &startup,
            &mut process,
        )
    };
    // The child owns the write end now.
    unsafe { CloseHandle(write_handle) };
    if started == 0 {
        let error = io::Error::last_os_error();
        unsafe { CloseHandle(read_handle) };
        return Err(error);
    }

    let mut output = Vec::new();
    let mut buffer = [0u8; 512];
    loop {
        let mut read = 0u32;
        // SAFETY: `read_handle` is open and `buffer` is a valid destination.
        let ok = unsafe {
            ReadFile(
                read_handle,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
                null_mut(),
            )
        };
        if ok == 0 || read == 0 {
            break;
        }
        output.extend_from_slice(&buffer[..read as usize]);
    }
    unsafe {
        CloseHandle(read_handle);
        WaitForSingleObject(process.hProcess, 10_000);
        let mut code = 0u32;
        GetExitCodeProcess(process.hProcess, &mut code);
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    Ok(String::from_utf8_lossy(&output).into_owned())
}

// ---------------------------------------------------------------------------
// Windows: WebView2 registry probe
// ---------------------------------------------------------------------------

#[cfg(windows)]
const WEBVIEW2_CLIENT_ID: &str = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";

#[cfg(windows)]
struct WindowsWebView;

#[cfg(windows)]
impl WebViewProbe for WindowsWebView {
    fn available(&self) -> bool {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;

        let machine =
            format!(r"SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{WEBVIEW2_CLIENT_ID}");
        let user = format!(r"Software\Microsoft\EdgeUpdate\Clients\{WEBVIEW2_CLIENT_ID}");
        version_is_installed(RegKey::predef(HKEY_LOCAL_MACHINE), &machine)
            || version_is_installed(RegKey::predef(HKEY_CURRENT_USER), &user)
    }
}

#[cfg(windows)]
fn version_is_installed(root: winreg::RegKey, subkey: &str) -> bool {
    use winreg::RegKey;
    let key: RegKey = match root.open_subkey(subkey) {
        Ok(key) => key,
        Err(_) => return false,
    };
    match key.get_value::<String, _>("pv") {
        Ok(version) => !version.trim().is_empty() && version != "0.0.0.0",
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// Windows: named-pipe client
// ---------------------------------------------------------------------------

/// Default pipe connector.
pub fn system_pipe_connector() -> Arc<dyn crate::ipc_client::PipeConnector> {
    #[cfg(windows)]
    {
        Arc::new(WindowsPipeConnector)
    }
    #[cfg(not(windows))]
    {
        Arc::new(UnsupportedPipeConnector)
    }
}

#[cfg(windows)]
struct WindowsPipeConnector;

#[cfg(windows)]
#[async_trait::async_trait]
impl crate::ipc_client::PipeConnector for WindowsPipeConnector {
    async fn connect(&self, pipe_name: &str) -> io::Result<crate::ipc_client::BoxPipe> {
        use tokio::net::windows::named_pipe::ClientOptions;
        use windows_sys::Win32::Storage::FileSystem::SECURITY_IMPERSONATION;
        // The engine writes user files as this process (SPEC §18.6.3), which
        // requires the client to allow impersonation; tokio's default is
        // identification only.
        let client = ClientOptions::new()
            .security_qos_flags(SECURITY_IMPERSONATION)
            .open(pipe_name)?;
        Ok(Box::new(client))
    }
}

#[cfg(not(windows))]
struct UnsupportedPipeConnector;

#[cfg(not(windows))]
#[async_trait::async_trait]
impl crate::ipc_client::PipeConnector for UnsupportedPipeConnector {
    async fn connect(&self, _pipe_name: &str) -> io::Result<crate::ipc_client::BoxPipe> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "named pipes are only available on Windows",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixedRandom;

    impl RandomSource for FixedRandom {
        fn fill(&self, buffer: &mut [u8]) -> io::Result<()> {
            for (index, byte) in buffer.iter_mut().enumerate() {
                *byte = index as u8;
            }
            Ok(())
        }
    }

    #[test]
    fn tokens_are_128_bit_lowercase_hex() {
        let token = generate_token(&FixedRandom).expect("token");
        assert_eq!(token.len(), 32);
        assert_eq!(token, "000102030405060708090a0b0c0d0e0f");
        assert!(token
            .chars()
            .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()));
    }

    #[test]
    fn pipe_names_use_the_engine_namespace() {
        let name = generate_pipe_name(&FixedRandom).expect("pipe");
        assert_eq!(name, r"\\.\pipe\p2p-net-000102030405060708090a0b0c0d0e0f");
        // The engine's own argument validator accepts what the GUI generates.
        assert_eq!(
            net_engine_pipe_validation(&name),
            Some(()),
            "shared namespace must stay compatible"
        );
    }

    // The GUI crate cannot depend on the binary-only `net-engine` crate, so
    // mirror only the structural rule (namespace + 32 hex) here.
    fn net_engine_pipe_validation(name: &str) -> Option<()> {
        let suffix = name.strip_prefix(net_core::ipc::PIPE_NAME_PREFIX)?;
        (suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(())
    }

    #[test]
    fn real_launch_fs_creates_and_probes_a_directory() {
        let dir =
            std::env::temp_dir().join(format!("p2p-net-gui-launch-fs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let target = dir.join("nested");
        let fs = RealLaunchFs;
        fs.ensure_writable_dir(&target).expect("writable");
        assert!(target.is_dir());
        assert!(!fs.is_file(&target));
        std::fs::remove_dir_all(&dir).ok();
    }
}
