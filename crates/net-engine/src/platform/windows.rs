//! Windows system boundary for the engine (ticket 055, SPEC §18.2/§18.3).
//!
//! Everything unsafe or OS-specific lives here: elevation check, the
//! `Global\p2p-net-<tun_name>` mutex, the named pipe and its DACL/mandatory
//! label, GUI/client token identity, GUI process waiting and log file ACLs.
//!
//! The pipe DACL grants only the GUI caller's user SID and SYSTEM; the
//! mandatory label is Medium (`S:(ML;;NW;;;ME)`) so the medium-integrity GUI
//! can use a pipe created by the high-integrity engine.

use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::{null, null_mut};

use tokio::net::windows::named_pipe::{NamedPipeServer, PipeMode, ServerOptions};

use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, GetLastError, LocalFree, DUPLICATE_SAME_ACCESS,
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_NOT_ALL_ASSIGNED, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, DuplicateTokenEx, GetTokenInformation, LookupPrivilegeValueW,
    RevertToSelf, SecurityImpersonation, SetFileSecurityW, TokenElevation, TokenImpersonation,
    TokenSessionId, TokenUser, DACL_SECURITY_INFORMATION, LUID_AND_ATTRIBUTES, SECURITY_ATTRIBUTES,
    SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_DUPLICATE, TOKEN_ELEVATION,
    TOKEN_IMPERSONATE, TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_WRITE, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Pipes::{
    GetNamedPipeClientProcessId, ImpersonateNamedPipeClient, PeekNamedPipe,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetCurrentThread, OpenProcess, OpenProcessToken,
    OpenThreadToken, SetThreadToken, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};

use net_core::embedded::CallerIdentity;
use net_core::error::{ConfigError, NetError};
use net_core::sys::{hex_lower, wide};

use crate::session::ClientIdentity;

/// SID of `SYSTEM`, used in SDDL strings.
const SDDL_LOCAL_SYSTEM: &str = "SY";
/// SID of Builtin Administrators.
const SDDL_ADMINISTRATORS: &str = "BA";

fn last_os_error() -> io::Error {
    io::Error::last_os_error()
}

// ---------------------------------------------------------------------------
// Elevation and token identity
// ---------------------------------------------------------------------------

/// Whether the current process token is elevated (SPEC §18.2.2 exit 10).
pub fn is_elevated() -> io::Result<bool> {
    let token = open_current_token(TOKEN_QUERY)?;
    let result = token_is_elevated(token);
    unsafe { CloseHandle(token) };
    result
}

fn open_current_token(access: u32) -> io::Result<HANDLE> {
    let mut token: HANDLE = null_mut();
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `token` is a valid
    // out pointer.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut token) };
    if ok == 0 {
        return Err(last_os_error());
    }
    Ok(token)
}

fn token_is_elevated(token: HANDLE) -> io::Result<bool> {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    // SAFETY: the buffer matches TOKEN_ELEVATION and `returned` is valid.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut _ as *mut c_void,
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    if ok == 0 {
        Err(last_os_error())
    } else {
        Ok(elevation.TokenIsElevated != 0)
    }
}

/// Enable a named privilege on the current token (best effort).
///
/// `SeCreateGlobalPrivilege` is needed for the `Global\` mutex and
/// `SeSecurityPrivilege` for the pipe's mandatory label; elevated
/// administrator tokens normally hold both but may have them disabled.
pub fn enable_privilege(name: &str) -> io::Result<()> {
    let token = open_current_token(TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY)?;
    let name = wide(name);
    let mut luid = Default::default();
    // SAFETY: the name is NUL-terminated and `luid` is a valid out pointer.
    let ok = unsafe { LookupPrivilegeValueW(null(), name.as_ptr(), &mut luid) };
    if ok == 0 {
        unsafe { CloseHandle(token) };
        return Err(last_os_error());
    }
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: `privileges` describes exactly one LUID.
    let ok = unsafe { AdjustTokenPrivileges(token, 0, &privileges, 0, null_mut(), null_mut()) };
    let error = unsafe { GetLastError() };
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return Err(last_os_error());
    }
    if error == ERROR_NOT_ALL_ASSIGNED {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    Ok(())
}

/// SID and session of a process token.
pub fn identity_for_process(pid: u32) -> io::Result<ClientIdentity> {
    // SAFETY: the PID comes from the caller; a null handle is checked.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(last_os_error());
    }
    let mut token: HANDLE = null_mut();
    // SAFETY: `process` is a valid handle and `token` is an out pointer.
    let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
    unsafe { CloseHandle(process) };
    if ok == 0 {
        return Err(last_os_error());
    }
    let result = token_identity(token, pid);
    unsafe { CloseHandle(token) };
    result
}

fn token_identity(token: HANDLE, pid: u32) -> io::Result<ClientIdentity> {
    let mut needed = 0u32;
    // First call discovers the buffer size; ERROR_INSUFFICIENT_BUFFER is the
    // documented outcome.
    unsafe {
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        return Err(last_os_error());
    }
    // `Vec<u64>` keeps the buffer 8-byte aligned for TOKEN_USER.
    let mut buffer = vec![0u64; (needed as usize).div_ceil(size_of::<u64>())];
    let mut returned = 0u32;
    // SAFETY: the buffer is at least `needed` bytes and suitably aligned.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr() as *mut c_void,
            (buffer.len() * size_of::<u64>()) as u32,
            &mut returned,
        )
    };
    if ok == 0 {
        return Err(last_os_error());
    }
    // SAFETY: GetTokenInformation succeeded with TOKEN_USER.
    let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    let sid = sid_to_string(user.User.Sid)?;

    let mut session: u32 = 0;
    let mut returned = 0u32;
    // SAFETY: a u32 out buffer is the documented shape for TokenSessionId.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenSessionId,
            &mut session as *mut _ as *mut c_void,
            size_of::<u32>() as u32,
            &mut returned,
        )
    };
    if ok == 0 {
        return Err(last_os_error());
    }
    Ok(ClientIdentity { pid, sid, session })
}

fn sid_to_string(sid: windows_sys::Win32::Security::PSID) -> io::Result<String> {
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    let mut text: *mut u16 = null_mut();
    // SAFETY: `sid` came from a valid TOKEN_USER buffer.
    let ok = unsafe { ConvertSidToStringSidW(sid, &mut text) };
    if ok == 0 {
        return Err(last_os_error());
    }
    let result = unsafe { wide_ptr_to_string(text) };
    unsafe { LocalFree(text as *mut c_void) };
    Ok(result)
}

/// Read a NUL-terminated UTF-16 string allocated by Win32.
unsafe fn wide_ptr_to_string(text: *const u16) -> String {
    let mut len = 0usize;
    while *text.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
}

// ---------------------------------------------------------------------------
// GUI process
// ---------------------------------------------------------------------------

/// Handle to the GUI process; closing/exit stops the engine.
pub struct GuiProcess {
    handle: HANDLE,
    pid: u32,
}

// SAFETY: a process HANDLE is a kernel handle usable from any thread; access is
// serialized by the Win32 API itself.
unsafe impl Send for GuiProcess {}
unsafe impl Sync for GuiProcess {}

impl GuiProcess {
    /// Open with `SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION` (SPEC §18.2.3).
    pub fn open(pid: u32) -> io::Result<Self> {
        // SAFETY: `pid` is validated non-zero; a null handle is checked.
        let handle = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if handle.is_null() {
            return Err(last_os_error());
        }
        Ok(Self { handle, pid })
    }

    /// SID and session of the GUI process token.
    pub fn identity(&self) -> io::Result<ClientIdentity> {
        identity_for_process(self.pid)
    }

    /// Non-blocking exit check.
    pub fn has_exited(&self) -> bool {
        // SAFETY: `handle` is a valid SYNCHRONIZE handle.
        unsafe { WaitForSingleObject(self.handle, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for GuiProcess {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value.
        unsafe { CloseHandle(self.handle) };
    }
}

// ---------------------------------------------------------------------------
// Single-instance mutex
// ---------------------------------------------------------------------------

/// Duplicated server handle used to detect a pipe disconnect.
///
/// Tokio's Windows named-pipe read does not always surface a client close as
/// EOF, so the engine polls `PeekNamedPipe`; the duplicate keeps the handle
/// valid even while the session's split halves are being dropped.
pub struct PipeLiveness {
    handle: HANDLE,
}

// SAFETY: a duplicated pipe HANDLE is a kernel handle usable from any thread.
unsafe impl Send for PipeLiveness {}
unsafe impl Sync for PipeLiveness {}

impl PipeLiveness {
    /// Duplicate the connected server handle.
    pub fn new(pipe: &NamedPipeServer) -> io::Result<Self> {
        let process = unsafe { GetCurrentProcess() };
        let mut duplicate: HANDLE = null_mut();
        // SAFETY: the source handle is live; `duplicate` is a valid out ptr.
        let ok = unsafe {
            DuplicateHandle(
                process,
                pipe.as_raw_handle() as HANDLE,
                process,
                &mut duplicate,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            return Err(last_os_error());
        }
        Ok(Self { handle: duplicate })
    }

    /// `false` only on the documented Windows disconnect errors.
    pub fn is_connected(&self) -> bool {
        let mut available = 0u32;
        // SAFETY: the handle is owned and the out pointer is valid.
        let ok = unsafe {
            PeekNamedPipe(
                self.handle,
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        };
        if ok != 0 {
            return true;
        }
        !matches!(
            io::Error::last_os_error().raw_os_error(),
            Some(109) | Some(232) | Some(233)
        )
    }
}

impl Drop for PipeLiveness {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Held `Global\p2p-net-<tun_name>` mutex; dropping closes the handle.
pub struct InstanceMutex {
    handle: HANDLE,
}

// SAFETY: see GuiProcess.
unsafe impl Send for InstanceMutex {}
unsafe impl Sync for InstanceMutex {}

/// Whether an [`acquire_instance_mutex`] failure means another engine holds it.
///
/// `--cleanup` uses this to refuse deletion while a network is running
/// (SPEC §18.8.5 step 1).
pub fn is_already_running(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32)
}

/// Acquire the global single-instance mutex. `ERROR_ALREADY_EXISTS` maps to
/// exit code 12 in the caller.
pub fn acquire_instance_mutex(tun_name: &str) -> io::Result<InstanceMutex> {
    let _ = enable_privilege("SeCreateGlobalPrivilege");
    let name = wide(&format!(r"Global\p2p-net-{tun_name}"));
    // SAFETY: the name is NUL-terminated; requesting initial ownership makes
    // the new object owned by this process.
    let handle = unsafe { CreateMutexW(null(), 1, name.as_ptr()) };
    if handle.is_null() {
        return Err(last_os_error());
    }
    let error = unsafe { GetLastError() };
    if error == ERROR_ALREADY_EXISTS {
        unsafe { CloseHandle(handle) };
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    Ok(InstanceMutex { handle })
}

impl Drop for InstanceMutex {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value.
        unsafe { CloseHandle(self.handle) };
    }
}

// ---------------------------------------------------------------------------
// Pipe security descriptor and server
// ---------------------------------------------------------------------------

/// `SECURITY_ATTRIBUTES` plus its owned descriptor.
pub struct PipeSecurity {
    attributes: SECURITY_ATTRIBUTES,
    descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
}

impl PipeSecurity {
    /// DACL limited to the GUI caller SID and SYSTEM, mandatory label Medium.
    pub fn for_gui_sid(gui_sid: &str) -> io::Result<Self> {
        let _ = enable_privilege("SeSecurityPrivilege");
        // The GUI gets read/write, not GENERIC_ALL: FILE_CREATE_PIPE_INSTANCE
        // must stay with the engine so the client cannot squat a second
        // instance of the same random pipe name.
        let sddl = format!("D:(A;;GA;;;{SDDL_LOCAL_SYSTEM})(A;;GRGW;;;{gui_sid})S:(ML;;NW;;;ME)");
        let descriptor = sddl_to_descriptor(&sddl)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        Ok(Self {
            attributes,
            descriptor,
        })
    }
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        if !self.descriptor.is_null() {
            // SAFETY: the descriptor was allocated by
            // ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe { LocalFree(self.descriptor) };
        }
    }
}

fn sddl_to_descriptor(
    sddl: &str,
) -> io::Result<windows_sys::Win32::Security::PSECURITY_DESCRIPTOR> {
    let text = wide(sddl);
    let mut descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the SDDL is NUL-terminated and `descriptor` is an out pointer.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(last_os_error());
    }
    Ok(descriptor)
}

/// Create the byte-mode server end with a single instance and remote clients
/// rejected.
pub fn create_pipe(name: &str, security: &PipeSecurity) -> io::Result<NamedPipeServer> {
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(true)
        .max_instances(1)
        .reject_remote_clients(true)
        .access_system_security(true)
        .pipe_mode(PipeMode::Byte);
    let attributes = &security.attributes as *const SECURITY_ATTRIBUTES as *mut c_void;
    // SAFETY: `attributes` points at a live SECURITY_ATTRIBUTES whose
    // descriptor outlives this call; tokio copies it into CreateNamedPipeW.
    unsafe { options.create_with_security_attributes_raw(name, attributes) }
}

/// OS identity of the connected pipe client (PID, SID, session).
pub fn client_identity(pipe: &NamedPipeServer) -> io::Result<ClientIdentity> {
    let mut pid = 0u32;
    // SAFETY: `pipe` holds a valid server handle.
    let ok = unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle() as HANDLE, &mut pid) };
    if ok == 0 {
        return Err(last_os_error());
    }
    identity_for_process(pid)
}

// ---------------------------------------------------------------------------
// Caller impersonation for user-file writes (SPEC §18.6.3)
// ---------------------------------------------------------------------------

/// A duplicate of the connected GUI's impersonation token.
///
/// Captured once during the pipe handshake. Each write installs it on the
/// calling thread with `SetThreadToken`, performs the synchronous atomic write
/// and always returns to the engine's administrator identity with
/// `RevertToSelf`. There is deliberately no fallback when impersonation fails:
/// the write must fail rather than touch user files as the admin.
pub struct ClientCallerIdentity {
    token: HANDLE,
}

// SAFETY: a token HANDLE is a kernel object usable from any thread; the
// impersonation itself is thread-scoped (`SetThreadToken`).
unsafe impl Send for ClientCallerIdentity {}
unsafe impl Sync for ClientCallerIdentity {}

impl ClientCallerIdentity {
    /// Impersonate the connected pipe client, duplicate its token and revert.
    ///
    /// Must run on one thread with no `.await` between the calls, because
    /// `ImpersonateNamedPipeClient` installs a thread token.
    pub fn capture(pipe: &NamedPipeServer) -> io::Result<Self> {
        Self::capture_handle(pipe.as_raw_handle())
    }

    /// Capture the token of a pipe whose client has already written data.
    ///
    /// Windows only lets the server impersonate after it has read the client's
    /// first message, so the handshake calls this after reading `hello`.
    pub fn capture_handle(pipe: std::os::windows::io::RawHandle) -> io::Result<Self> {
        // Impersonating a named-pipe client requires SeImpersonatePrivilege.
        // It is present but disabled on an elevated administrator token.
        let _ = enable_privilege("SeImpersonatePrivilege");
        // SAFETY: `pipe` is a live connected server handle owned by the caller.
        let ok = unsafe { ImpersonateNamedPipeClient(pipe as HANDLE) };
        if ok == 0 {
            return Err(last_os_error());
        }

        let mut thread_token: HANDLE = null_mut();
        // SAFETY: `GetCurrentThread` returns a pseudo-handle; `thread_token` is
        // a valid out pointer. TRUE allows opening the impersonation token.
        let opened = unsafe {
            OpenThreadToken(
                GetCurrentThread(),
                TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE,
                1,
                &mut thread_token,
            )
        };
        let duplicated = if opened == 0 {
            Err(last_os_error())
        } else {
            let mut token: HANDLE = null_mut();
            // SAFETY: `thread_token` is a live thread token and `token` is a
            // valid out pointer; no attributes are requested.
            let ok = unsafe {
                DuplicateTokenEx(
                    thread_token,
                    TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_DUPLICATE,
                    null(),
                    SecurityImpersonation,
                    TokenImpersonation,
                    &mut token,
                )
            };
            let error = if ok == 0 { Some(last_os_error()) } else { None };
            unsafe { CloseHandle(thread_token) };
            match error {
                Some(error) => Err(error),
                None => Ok(Self { token }),
            }
        };

        // Always restore the process identity, even when duplication failed.
        // SAFETY: RevertToSelf takes no pointers.
        let reverted = unsafe { RevertToSelf() };
        if reverted == 0 {
            let error = last_os_error();
            if let Ok(identity) = duplicated {
                drop(identity);
            }
            return Err(error);
        }
        duplicated
    }
}

impl Drop for ClientCallerIdentity {
    fn drop(&mut self) {
        // SAFETY: the token handle is owned by this value.
        unsafe { CloseHandle(self.token) };
    }
}

impl CallerIdentity for ClientCallerIdentity {
    fn with_caller_identity(
        &self,
        write: &mut dyn FnMut() -> Result<(), NetError>,
    ) -> Result<(), NetError> {
        // SAFETY: a null thread handle means "the calling thread"; the token is
        // a live duplicate with TOKEN_IMPERSONATE.
        let ok = unsafe { SetThreadToken(null(), self.token) };
        if ok == 0 {
            return Err(ConfigError::Persist(format!(
                "cannot impersonate the pipe client: {}",
                last_os_error()
            ))
            .into());
        }

        // No `.await` may occur here: the thread token is process-wide state
        // observed by every filesystem call on this thread. Catch a panic so
        // the thread always leaves the caller identity.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(write));

        // SAFETY: RevertToSelf takes no pointers and always restores the
        // process token.
        let reverted = unsafe { RevertToSelf() };
        let revert_error = if reverted == 0 {
            Some(last_os_error())
        } else {
            None
        };

        match outcome {
            Ok(result) => match revert_error {
                Some(error) => Err(ConfigError::Persist(format!(
                    "cannot revert after writing user files: {error}"
                ))
                .into()),
                None => result,
            },
            // Reverting already happened above; never swallow the panic.
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}

/// Random 128-bit engine instance id as 32 lowercase hex characters.
pub fn random_instance_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    // SAFETY: the buffer is writable for its length and the system-preferred
    // RNG accepts a null algorithm handle.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            16,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!(
            "BCryptGenRandom failed with NTSTATUS 0x{:08x}",
            status as u32
        )));
    }
    Ok(hex_lower(&bytes))
}

// ---------------------------------------------------------------------------
// Filesystem
// ---------------------------------------------------------------------------

/// Whether the current token can create files in `path` (post-UAC preflight).
pub fn directory_is_writable(path: &Path) -> io::Result<bool> {
    let path = wide(&path.to_string_lossy());
    // SAFETY: the path is NUL-terminated; a directory needs backup semantics.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let error = unsafe { GetLastError() };
        if error == ERROR_ACCESS_DENIED {
            return Ok(false);
        }
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    unsafe { CloseHandle(handle) };
    Ok(true)
}

/// Grant the GUI caller read access to an engine log file.
pub fn grant_file_read(path: &Path, gui_sid: &str) -> io::Result<()> {
    let sddl = format!(
        "D:(A;;GA;;;{SDDL_LOCAL_SYSTEM})(A;;GA;;;{SDDL_ADMINISTRATORS})(A;;GR;;;{gui_sid})"
    );
    let descriptor = sddl_to_descriptor(&sddl)?;
    let path = wide(&path.to_string_lossy());
    // SAFETY: the descriptor is valid; SetFileSecurityW copies the DACL.
    let ok = unsafe { SetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, descriptor) };
    unsafe { LocalFree(descriptor) };
    if ok == 0 {
        return Err(last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt;
    use tokio::net::windows::named_pipe::ClientOptions;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
        GetSecurityInfo, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetAce, GetSecurityDescriptorDacl, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
        LABEL_SECURITY_INFORMATION,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ALL_ACCESS, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    };

    /// SID of `SYSTEM`; SDDL calls it `SY`, so compare the parsed SID instead.
    const SYSTEM_SID: &str = "S-1-5-18";
    /// SID of `Everyone` and builtin `Users`; both must stay off every DACL.
    const EVERYONE_SID: &str = "S-1-1-0";
    const USERS_SID: &str = "S-1-5-32-545";

    fn unique_pipe_name() -> String {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        format!(
            r"\\.\pipe\p2p-net-{:032x}",
            (std::process::id() as usize)
                .wrapping_mul(0x9e37_79b9)
                .wrapping_add(NEXT.fetch_add(1, Ordering::SeqCst))
        )
    }

    fn unique_tun_name() -> String {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        format!(
            "p2p{:08x}",
            (std::process::id() as usize)
                .wrapping_mul(0x85eb_ca6b)
                .wrapping_add(NEXT.fetch_add(1, Ordering::SeqCst))
        )
    }

    #[test]
    fn token_identity_reports_this_process() {
        let identity = identity_for_process(std::process::id()).expect("identity");
        assert_eq!(identity.pid, std::process::id());
        assert!(identity.sid.starts_with("S-1-"), "{}", identity.sid);
    }

    #[test]
    fn elevation_check_runs() {
        // The value depends on the runner; only the call is asserted here.
        is_elevated().expect("token elevation query");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pipe_security_grants_only_the_gui_sid_system_and_medium_label() {
        let identity = identity_for_process(std::process::id()).expect("identity");
        let security = PipeSecurity::for_gui_sid(&identity.sid).expect("security");
        let name = unique_pipe_name();
        let pipe = create_pipe(&name, &security).expect("create pipe");
        let sddl = pipe_security_sddl(&pipe).expect("read pipe security");

        // Windows abbreviates well-known SIDs in SDDL (`SY`, `BA`, and often
        // the current local account as `LA`) and maps GENERIC_* to concrete
        // rights. Read the SIDs from the pipe's DACL itself instead of trying
        // to reverse an abbreviation in the text form.
        let aces = pipe_dacl_aces(&pipe).expect("read pipe DACL");
        let system: Vec<_> = aces.iter().filter(|(sid, _)| sid == SYSTEM_SID).collect();
        assert_eq!(system.len(), 1, "exactly one SYSTEM ACE: {sddl}");
        assert!(
            system[0].1 & FILE_ALL_ACCESS == FILE_ALL_ACCESS,
            "SYSTEM keeps full access: {sddl}"
        );

        // SYSTEM plus the GUI user is the whole DACL.
        assert_eq!(aces.len(), 2, "only SYSTEM and the GUI SID: {sddl}");
        let gui: Vec<_> = aces
            .iter()
            .filter(|(sid, _)| sid == &identity.sid)
            .collect();
        assert_eq!(gui.len(), 1, "exactly one ACE for the GUI SID: {sddl}");
        let expected = FILE_GENERIC_READ | FILE_GENERIC_WRITE;
        assert_eq!(
            gui[0].1, expected,
            "GUI gets read/write, not GENERIC_ALL: {sddl}"
        );

        assert!(
            !aces
                .iter()
                .any(|(sid, _)| sid == EVERYONE_SID || sid == USERS_SID),
            "Everyone/Users must not be granted: {sddl}"
        );
        assert!(
            sddl.contains("ML;;NW;;;ME"),
            "medium mandatory label: {sddl}"
        );
        drop(pipe);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pipe_liveness_detects_a_client_close() {
        let identity = identity_for_process(std::process::id()).expect("identity");
        let security = PipeSecurity::for_gui_sid(&identity.sid).expect("security");
        let name = unique_pipe_name();
        let server = create_pipe(&name, &security).expect("create pipe");
        let liveness = PipeLiveness::new(&server).expect("duplicate");
        let client = ClientOptions::new()
            .security_qos_flags(windows_sys::Win32::Storage::FileSystem::SECURITY_IMPERSONATION)
            .open(&name)
            .expect("client open");
        server.connect().await.expect("connect");
        assert!(liveness.is_connected(), "connected while the client lives");
        drop(client);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!liveness.is_connected(), "client close is observed");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn client_identity_matches_the_connecting_process() {
        let identity = identity_for_process(std::process::id()).expect("identity");
        let security = PipeSecurity::for_gui_sid(&identity.sid).expect("security");
        let name = unique_pipe_name();
        let server = create_pipe(&name, &security).expect("create pipe");
        let client = ClientOptions::new()
            .security_qos_flags(windows_sys::Win32::Storage::FileSystem::SECURITY_IMPERSONATION)
            .open(&name)
            .expect("client open");
        server.connect().await.expect("connect");
        let observed = client_identity(&server).expect("client identity");
        assert_eq!(observed.pid, std::process::id());
        assert_eq!(observed.sid, identity.sid);
        assert_eq!(observed.session, identity.session);
        drop(client);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn client_disconnect_is_observable() {
        let identity = identity_for_process(std::process::id()).expect("identity");
        let security = PipeSecurity::for_gui_sid(&identity.sid).expect("security");
        let name = unique_pipe_name();
        let mut server = create_pipe(&name, &security).expect("create pipe");
        let client = ClientOptions::new()
            .security_qos_flags(windows_sys::Win32::Storage::FileSystem::SECURITY_IMPERSONATION)
            .open(&name)
            .expect("client open");
        server.connect().await.expect("connect");
        drop(client);
        let mut buffer = [0u8; 1];
        let outcome =
            tokio::time::timeout(std::time::Duration::from_secs(2), server.read(&mut buffer))
                .await
                .expect("disconnect timeout");
        assert!(
            matches!(outcome, Ok(0) | Err(_)),
            "disconnect must surface as EOF or an error: {outcome:?}"
        );
    }

    #[test]
    fn a_second_instance_mutex_is_rejected() {
        let tun_name = unique_tun_name();
        let first = acquire_instance_mutex(&tun_name).expect("first mutex");
        let second = acquire_instance_mutex(&tun_name);
        let error = second.err().expect("second mutex must fail");
        assert_eq!(
            error.raw_os_error(),
            Some(ERROR_ALREADY_EXISTS as i32),
            "{error}"
        );
        drop(first);
        // After the first handle closes the name is free again.
        acquire_instance_mutex(&tun_name).expect("third mutex");
    }

    #[test]
    fn log_file_dacl_grants_the_gui_read() {
        let identity = identity_for_process(std::process::id()).expect("identity");
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-engine-acl-{}-{}",
            std::process::id(),
            unique_tun_name()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let file = dir.join("engine-test.log");
        std::fs::write(&file, "log").expect("file");
        grant_file_read(&file, &identity.sid).expect("grant");

        // Same SID-abbreviation issue as the pipe test: read the concrete SIDs
        // and masks from the file's DACL rather than matching `FR`/`LA` text.
        let aces = file_dacl_aces(&file).expect("read file DACL");
        let gui: Vec<_> = aces
            .iter()
            .filter(|(sid, _)| sid == &identity.sid)
            .collect();
        assert_eq!(gui.len(), 1, "exactly one ACE for the GUI SID: {aces:?}");
        assert_eq!(
            gui[0].1, FILE_GENERIC_READ,
            "GUI gets read access, not write/full: {aces:?}"
        );
        assert!(
            !aces
                .iter()
                .any(|(sid, _)| sid == EVERYONE_SID || sid == USERS_SID),
            "Everyone/Users must not be granted: {aces:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Parse a security descriptor's DACL into `(concrete SID, access mask)`.
    ///
    /// Reading the SIDs from the descriptor avoids the SDDL text form, which
    /// abbreviates well-known SIDs (`SY`, `BA`, `LA`, ...) and maps generic
    /// rights. The caller keeps ownership of `descriptor`.
    fn descriptor_dacl_aces(
        descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
    ) -> Vec<(String, u32)> {
        // ACCESS_ALLOWED_ACE_TYPE is 0 in Win32; the constant lives behind an
        // extra windows-sys feature we do not otherwise need.
        const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

        let mut present = 0;
        let mut dacl: *mut ACL = null_mut();
        let mut defaulted = 0;
        // SAFETY: the descriptor is valid and all out pointers are valid.
        let ok = unsafe {
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
        };
        assert!(
            ok != 0,
            "GetSecurityDescriptorDacl: {}",
            io::Error::last_os_error()
        );
        assert!(present != 0 && !dacl.is_null(), "DACL must be present");
        // SAFETY: GetSecurityDescriptorDacl returned a valid DACL.
        let count = unsafe { (*dacl).AceCount };

        let mut aces = Vec::new();
        for index in 0..count {
            let mut ace: *mut c_void = null_mut();
            // SAFETY: `index` is within `AceCount`.
            let ok = unsafe { GetAce(dacl, index as u32, &mut ace) };
            assert!(ok != 0, "GetAce({index}): {}", io::Error::last_os_error());
            // SAFETY: every ACE begins with an ACE_HEADER.
            let header = unsafe { &*(ace as *const ACE_HEADER) };
            if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
                continue;
            }
            // SAFETY: an ACCESS_ALLOWED_ACE starts at the returned pointer;
            // `SidStart` is the first byte of its trailing SID.
            let allowed = unsafe { &*(ace as *const ACCESS_ALLOWED_ACE) };
            let sid = &allowed.SidStart as *const u32 as windows_sys::Win32::Security::PSID;
            aces.push((sid_to_string(sid).expect("convert ACE SID"), allowed.Mask));
        }
        aces
    }

    fn pipe_dacl_aces(pipe: &NamedPipeServer) -> io::Result<Vec<(String, u32)>> {
        let mut descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: the pipe handle is valid and all out pointers are valid.
        let status = unsafe {
            GetSecurityInfo(
                pipe.as_raw_handle() as HANDLE,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let result = descriptor_dacl_aces(descriptor);
        unsafe { LocalFree(descriptor) };
        Ok(result)
    }

    fn pipe_security_sddl(pipe: &NamedPipeServer) -> io::Result<String> {
        // Reading the mandatory-label SACL needs SeSecurityPrivilege or a
        // handle opened with ACCESS_SYSTEM_SECURITY; `create_pipe` requests
        // the latter and this enables the former for the query.
        let _ = enable_privilege("SeSecurityPrivilege");
        let mut descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: the pipe handle is valid and all out pointers are valid.
        let status = unsafe {
            GetSecurityInfo(
                pipe.as_raw_handle() as HANDLE,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let result = descriptor_sddl(
            descriptor,
            DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
        );
        unsafe { LocalFree(descriptor) };
        result
    }

    fn file_dacl_aces(path: &Path) -> io::Result<Vec<(String, u32)>> {
        let path = wide(&path.to_string_lossy());
        let mut descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: the path is NUL-terminated and out pointers are valid.
        let status = unsafe {
            GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let result = descriptor_dacl_aces(descriptor);
        unsafe { LocalFree(descriptor) };
        Ok(result)
    }

    fn descriptor_sddl(
        descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
        information: windows_sys::Win32::Security::OBJECT_SECURITY_INFORMATION,
    ) -> io::Result<String> {
        let mut text: *mut u16 = null_mut();
        let mut length = 0u32;
        // SAFETY: the descriptor is valid and out pointers are valid.
        let ok = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                information,
                &mut text,
                &mut length,
            )
        };
        if ok == 0 {
            return Err(last_os_error());
        }
        let result = unsafe { wide_ptr_to_string(text) };
        unsafe { LocalFree(text as *mut c_void) };
        Ok(result)
    }
}
