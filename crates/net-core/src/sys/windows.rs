//! Windows platform helpers (ticket 052).
//!
//! The equivalents here are real system calls, not stubs: the hostname comes
//! from `GetComputerNameExW` and randomness from `BCryptGenRandom` with the
//! system-preferred RNG. There is no `effective_uid` equivalent on Windows, so
//! that function stays Unix-only.

use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};

use super::sanitize_display_name;

/// Upper bound on a Windows computer name, including the terminating NUL.
const HOSTNAME_BUFFER_LEN: u32 = 32 * 1024;

/// Read this host's DNS hostname for display only (ticket 039).
///
/// `GetComputerNameExW` returns UTF-16; the value is trimmed by
/// [`sanitize_display_name`], which also rejects empty/control-character names
/// and caps the length at [`MAX_DISPLAY_NAME_CHARS`](super::MAX_DISPLAY_NAME_CHARS).
/// Any failure yields `None`; no fallback identity is invented.
pub fn local_hostname() -> Option<String> {
    let mut size = 256u32;
    loop {
        let mut buffer = vec![0u16; size as usize];
        let mut written = size;
        // SAFETY: `buffer` is writable for `written` UTF-16 code units and
        // `written` points to initialized stack storage.
        let ok = unsafe {
            GetComputerNameExW(ComputerNameDnsHostname, buffer.as_mut_ptr(), &mut written)
        };
        if ok == 0 {
            // `ERROR_MORE_DATA` reports the required size including the NUL.
            if written > size && written <= HOSTNAME_BUFFER_LEN {
                size = written;
                continue;
            }
            return None;
        }
        let name = String::from_utf16(&buffer[..written as usize]).ok()?;
        return sanitize_display_name(&name);
    }
}

/// Fill `bytes` from the Windows system-preferred CSPRNG.
pub(crate) fn fill_os_random(bytes: &mut [u8]) -> std::io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    let len = u32::try_from(bytes.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "random byte request exceeds u32::MAX",
        )
    })?;
    // SAFETY: the system-preferred RNG accepts a null algorithm handle; the
    // buffer is writable for `len` bytes and `len` matches its allocation.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            len,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status >= 0 {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "BCryptGenRandom failed with NTSTATUS 0x{:08x}",
            status as u32
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_hostname_is_sanitized() {
        if let Some(name) = local_hostname() {
            assert_eq!(name, name.trim());
            assert!(!name.is_empty());
            assert!(name.chars().count() <= super::super::MAX_DISPLAY_NAME_CHARS);
        }
    }

    #[test]
    fn random_bytes_are_drawn_from_the_os() {
        let mut first = [0u8; 16];
        let mut second = [0u8; 16];
        fill_os_random(&mut first).expect("OS randomness");
        fill_os_random(&mut second).expect("OS randomness");
        assert_ne!(first, second, "two OS draws must not repeat");
    }
}
