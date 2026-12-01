//! Linux TUN lifecycle: creation, addressing, routing and cleanup
//! (SPEC §5, §6.3.1, §7 and §12.1).
//!
//! [`TunDevice`] creates a non-persistent `IFF_TUN | IFF_NO_PI` interface,
//! assigns the virtual address and MTU, brings the link up and installs the
//! virtual-subnet route. Every change is owned by the device and undone on
//! drop: the route is removed, `rp_filter` is restored and finally the fd is
//! closed, which makes the kernel delete the interface.
//!
//! This module is Linux-only; v0.1 does not run on other platforms.

use std::io;
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use tokio::io::unix::AsyncFd;

use crate::config::NetworkConfig;
use crate::error::{NetError, RouteError, TunError};
use crate::io::{PacketSink, PacketSource};

/// The Linux TUN clone device.
pub const TUN_DEV_PATH: &str = "/dev/net/tun";

/// `CAP_NET_ADMIN` capability number (SPEC §7.2).
pub const CAP_NET_ADMIN: u32 = 12;

/// Whether a `CapEff` bit mask includes `CAP_NET_ADMIN`.
pub fn caps_have_net_admin(caps: u64) -> bool {
    caps & (1u64 << CAP_NET_ADMIN) != 0
}

/// Read a `/proc/<pid>/status`-shaped file and return its `CapEff` mask.
///
/// `Ok(None)` means the file was readable but `CapEff` was missing or
/// malformed; `Err` is an I/O failure. Exposed so `doctor` can inject a
/// fixture path instead of duplicating the parser.
pub fn read_cap_eff(path: &Path) -> io::Result<Option<u64>> {
    let text = std::fs::read_to_string(path)?;
    Ok(parse_cap_eff(&text))
}

/// Check everything needed to start a TUN device without creating one
/// (SPEC §7.1, §7.2 and §10.3): config validity, `/dev/net/tun`, the
/// `CAP_NET_ADMIN` capability and a free interface name.
pub fn preflight(config: &NetworkConfig) -> Result<(), NetError> {
    config.validate()?;

    if !Path::new(TUN_DEV_PATH).exists() {
        return Err(NetError::Tun(TunError::Io(format!(
            "{TUN_DEV_PATH} does not exist"
        ))));
    }

    let status = std::fs::read_to_string("/proc/self/status")
        .map_err(|err| TunError::Io(format!("failed to read /proc/self/status: {err}")))?;
    if !has_cap_net_admin(&status) {
        return Err(NetError::Tun(TunError::Permission));
    }

    if interface_exists(&config.tun_name)? {
        return Err(NetError::Tun(TunError::DeviceBusy));
    }

    Ok(())
}

/// Whether an interface with `name` already exists in the current namespace.
pub fn interface_exists(name: &str) -> Result<bool, TunError> {
    match Command::new("ip")
        .args(["link", "show", "dev", name])
        .output()
    {
        Ok(output) => Ok(output.status.success()),
        Err(err) => Err(TunError::Io(format!(
            "failed to run `ip link show dev {name}`: {err}"
        ))),
    }
}

/// Render the /24 network containing `ip` as CIDR text.
fn subnet_cidr(ip: Ipv4Addr, prefix_len: u8) -> String {
    let network = Ipv4Addr::from(u32::from(ip) & u32::from(netmask_for(prefix_len)));
    format!("{network}/{prefix_len}")
}

/// Convert a prefix length into a dotted-decimal netmask.
fn netmask_for(prefix_len: u8) -> Ipv4Addr {
    let prefix = prefix_len.min(32);
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    };
    Ipv4Addr::from(mask)
}

/// Map an OS error from the TUN device to the SPEC §6.5 variants.
fn map_io_error(err: &io::Error) -> TunError {
    match err.raw_os_error() {
        Some(code) if code == libc::EPERM || code == libc::EACCES => TunError::Permission,
        Some(code) if code == libc::EBUSY => TunError::DeviceBusy,
        _ => TunError::Io(err.to_string()),
    }
}

/// Parse the integer stored in an `rp_filter` sysctl file.
fn parse_rp_filter(text: &str) -> Option<u8> {
    text.trim().parse().ok()
}

/// Parse the `CapEff:` line of `/proc/self/status` as a bit mask.
pub fn parse_cap_eff(status: &str) -> Option<u64> {
    status.lines().find_map(|line| {
        let value = line.strip_prefix("CapEff:")?;
        u64::from_str_radix(value.trim(), 16).ok()
    })
}

/// Whether a `/proc/self/status` dump has `CAP_NET_ADMIN` (bit 12).
pub fn has_cap_net_admin(status: &str) -> bool {
    parse_cap_eff(status).is_some_and(caps_have_net_admin)
}

/// A non-persistent Linux TUN device plus the network state it owns.
///
/// The device is created with `IFF_TUN | IFF_NO_PI` and without
/// `TUNSETPERSIST`, so closing the fd makes the kernel delete the interface.
/// Dropping a `TunDevice` removes the subnet route, restores `rp_filter` and
/// only then closes the fd (SPEC §7.1, §7.3 and §7.4).
pub struct TunDevice {
    name: String,
    mtu: u16,
    // Field order matters: `route` and `rp_filter` must be undone before `fd`
    // closes and the interface disappears (fields drop in declaration order).
    // Both are RAII handles that are never read, only dropped.
    #[allow(dead_code)]
    route: RouteGuard,
    #[allow(dead_code)]
    rp_filter: Option<RpFilterGuard>,
    fd: AsyncFd<OwnedFd>,
    read_buf: Vec<u8>,
}

impl TunDevice {
    /// Create and configure the device described by `config`.
    ///
    /// Must run inside a Tokio runtime with the I/O driver enabled, because the
    /// fd is registered with [`tokio::io::unix::AsyncFd`]. All inputs are
    /// re-validated by [`preflight`].
    pub fn open(config: &NetworkConfig) -> Result<Self, NetError> {
        preflight(config)?;

        let device = create_device(config)?;
        device
            .set_nonblock()
            .map_err(|err| NetError::Tun(map_io_error(&err)))?;
        // SAFETY: `tun::Device` owns the fd and `into_raw_fd` transfers that
        // ownership to us exactly once.
        let raw = device.into_raw_fd();
        // SAFETY: `raw` is an open fd that nothing else owns now.
        let owned = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: `AsyncFd` takes ownership of `owned` and the fd stays open
        // and unchanged until the `AsyncFd` is dropped.
        let fd = unsafe { AsyncFd::register(owned) }.map_err(|err| {
            let io_err = io::Error::from(err);
            NetError::Tun(map_io_error(&io_err))
        })?;

        // Declared after `fd` so that, if route installation fails and this
        // function returns early, `rp_filter` is restored before the fd closes.
        let rp_filter = relax_rp_filter(&config.tun_name);
        let route = RouteGuard::install(
            config.tun_name.clone(),
            subnet_cidr(config.virtual_ip.get(), config.prefix_len),
        )?;

        Ok(Self {
            name: config.tun_name.clone(),
            mtu: config.mtu,
            route,
            rp_filter,
            fd,
            read_buf: vec![0; usize::from(config.mtu)],
        })
    }

    /// Interface name (for example `p2pnet0`).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Configured MTU in bytes.
    pub fn mtu(&self) -> u16 {
        self.mtu
    }

    /// Split the device into the two halves the data plane uses.
    ///
    /// The read half is single-consumer ([`PacketSource`]) and owns a reusable
    /// read buffer; the write half is the shared [`PacketSink`]. Both halves
    /// keep the same device alive, so the cleanup guards (route, `rp_filter`
    /// and fd) run only when the last half is dropped.
    pub fn into_split(self) -> (Box<dyn PacketSource>, Arc<dyn PacketSink>) {
        let buffer_len = usize::from(self.mtu);
        let device = Arc::new(self);
        let source: Box<dyn PacketSource> = Box::new(TunReadHalf {
            device: Arc::clone(&device),
            read_buf: vec![0; buffer_len],
        });
        let sink: Arc<dyn PacketSink> = device;
        (source, sink)
    }
}

/// Read half returned by [`TunDevice::into_split`].
///
/// It reads through a shared [`Arc<TunDevice>`] but owns its read buffer: the
/// [`PacketSource`] contract gives `read_packet` exclusive access, so no lock is
/// needed and no allocation happens per packet.
struct TunReadHalf {
    device: Arc<TunDevice>,
    read_buf: Vec<u8>,
}

/// Read one packet from `fd` into `buffer`, retrying on `WouldBlock`.
async fn read_packet_from(fd: &AsyncFd<OwnedFd>, buffer: &mut [u8]) -> io::Result<Bytes> {
    loop {
        let mut ready = fd.readable().await?;
        match ready.try_io(|inner| read_fd(inner.as_raw_fd(), buffer)) {
            Ok(read) => {
                let length = read?;
                return Ok(Bytes::copy_from_slice(&buffer[..length]));
            }
            Err(_would_block) => continue,
        }
    }
}

#[async_trait]
impl PacketSource for TunReadHalf {
    async fn read_packet(&mut self) -> io::Result<Bytes> {
        read_packet_from(&self.device.fd, &mut self.read_buf).await
    }
}

#[async_trait]
impl PacketSource for TunDevice {
    async fn read_packet(&mut self) -> io::Result<Bytes> {
        read_packet_from(&self.fd, &mut self.read_buf).await
    }
}

#[async_trait]
impl PacketSink for TunDevice {
    async fn write_packet(&self, packet: &[u8]) -> io::Result<()> {
        loop {
            let mut ready = self.fd.writable().await?;
            match ready.try_io(|inner| write_all_fd(inner.as_raw_fd(), packet)) {
                Ok(result) => return result,
                Err(_would_block) => continue,
            }
        }
    }
}

/// Create a synchronous `tun` device, applying address, netmask, MTU and `up`.
fn create_device(config: &NetworkConfig) -> Result<tun::Device, NetError> {
    let mut tun_config = tun::Configuration::default();
    tun_config
        .tun_name(&config.tun_name)
        .address(config.virtual_ip.get())
        .netmask(netmask_for(config.prefix_len))
        .mtu(config.mtu)
        .layer(tun::Layer::L3)
        .up();
    // Applying the address/netmask is what installs the kernel's connected
    // route; keep that behavior explicit rather than relying on a default.
    // `packet_information` stays false, so the device is opened with
    // IFF_TUN | IFF_NO_PI (SPEC §7.1).
    tun_config.platform_config(|platform| {
        platform.ensure_root_privileges(true);
    });

    tun::create(&tun_config).map_err(|err| NetError::Tun(map_tun_error(err)))
}

fn map_tun_error(err: tun::Error) -> TunError {
    match err {
        tun::Error::Io(io) => map_io_error(&io),
        other => TunError::Io(other.to_string()),
    }
}

/// Read once from a non-blocking fd, retrying on `EINTR`.
fn read_fd(fd: RawFd, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        // SAFETY: `fd` is a valid non-blocking TUN descriptor owned by the
        // caller and `buffer` is writable for its full length.
        let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read >= 0 {
            return Ok(read as usize);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

/// Write one whole packet to a non-blocking fd, retrying on `EINTR`.
fn write_all_fd(fd: RawFd, packet: &[u8]) -> io::Result<()> {
    let mut written = 0;
    while written < packet.len() {
        // SAFETY: `fd` is a valid non-blocking TUN descriptor owned by the
        // caller and `packet[written..]` is readable for its full length.
        let count = unsafe {
            libc::write(
                fd,
                packet[written..].as_ptr().cast(),
                packet.len() - written,
            )
        };
        if count > 0 {
            written += count as usize;
            continue;
        }
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "TUN write returned zero bytes",
            ));
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
    Ok(())
}

/// Owns the `10.77.0.0/24 dev <name>` route and removes it on drop.
struct RouteGuard {
    name: String,
    cidr: String,
}

impl RouteGuard {
    fn install(name: String, cidr: String) -> Result<Self, RouteError> {
        ensure_route(&name, &cidr)?;
        Ok(Self { name, cidr })
    }
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        match remove_route(&self.name, &self.cidr) {
            Ok(()) => {
                tracing::debug!(
                    event = "route_changed",
                    category = "route",
                    route = %self.cidr,
                    interface = %self.name,
                    "removed virtual subnet route"
                );
            }
            Err(err) => {
                tracing::warn!(
                    event = "route_changed",
                    category = "route",
                    route = %self.cidr,
                    interface = %self.name,
                    error = %err,
                    "failed to remove virtual subnet route; remove it manually"
                );
            }
        }
    }
}

fn ensure_route(name: &str, cidr: &str) -> Result<(), RouteError> {
    let output = run_ip(&["route", "add", cidr, "dev", name]).map_err(|err| {
        RouteError::AddFailed(format!(
            "failed to run `ip route add {cidr} dev {name}`: {err}"
        ))
    })?;

    if output.status.success() {
        tracing::info!(
            event = "route_changed",
            category = "route",
            route = %cidr,
            interface = %name,
            "added virtual subnet route"
        );
        return Ok(());
    }

    let stderr = stderr_text(&output);
    // Assigning `<ip>/24` makes the kernel install a connected route for the
    // same prefix, so `route add` legitimately fails with EEXIST. Accept it
    // only when the existing route already points at our device.
    if stderr.contains("File exists") {
        if route_is_on_device(name, cidr) {
            tracing::debug!(
                event = "route_changed",
                category = "route",
                route = %cidr,
                interface = %name,
                "virtual subnet route already present"
            );
            return Ok(());
        }
        return Err(RouteError::Conflict(format!(
            "{cidr} already exists but is not routed via {name}: {stderr}"
        )));
    }

    Err(RouteError::AddFailed(stderr))
}

fn remove_route(name: &str, cidr: &str) -> Result<(), RouteError> {
    let output = run_ip(&["route", "del", cidr, "dev", name]).map_err(|err| {
        RouteError::RemoveFailed(format!(
            "failed to run `ip route del {cidr} dev {name}`: {err}"
        ))
    })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(RouteError::RemoveFailed(stderr_text(&output)))
    }
}

fn route_is_on_device(name: &str, cidr: &str) -> bool {
    match run_ip(&["route", "show", cidr, "dev", name]) {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).contains(cidr)
        }
        _ => false,
    }
}

fn run_ip(args: &[&str]) -> io::Result<Output> {
    Command::new("ip").args(args).output()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

/// Owns a relaxed `rp_filter` value and restores it on drop.
struct RpFilterGuard {
    path: PathBuf,
    original: u8,
}

impl Drop for RpFilterGuard {
    fn drop(&mut self) {
        match std::fs::write(&self.path, self.original.to_string()) {
            Ok(()) => tracing::debug!(
                event = "rp_filter_changed",
                category = "route",
                path = %self.path.display(),
                "restored rp_filter"
            ),
            Err(err) => tracing::warn!(
                event = "rp_filter_changed",
                category = "route",
                path = %self.path.display(),
                value = self.original,
                error = %err,
                "failed to restore rp_filter; restore it manually"
            ),
        }
    }
}

/// Disable strict reverse-path filtering for the interface, if needed.
///
/// Reads `/proc/sys/net/ipv4/conf/<name>/rp_filter`; when it is `1` (strict),
/// writes `0` and returns a guard that restores the original value. Failure to
/// write is only logged: it must not abort startup (SPEC §7.3).
fn relax_rp_filter(name: &str) -> Option<RpFilterGuard> {
    let path = Path::new("/proc/sys/net/ipv4/conf")
        .join(name)
        .join("rp_filter");

    let original = match std::fs::read_to_string(&path) {
        Ok(text) => match parse_rp_filter(&text) {
            Some(value) => value,
            None => {
                tracing::warn!(
                    path = %path.display(),
                    "could not parse rp_filter; leaving it unchanged"
                );
                return None;
            }
        },
        Err(err) => {
            tracing::debug!(
                path = %path.display(),
                error = %err,
                "could not read rp_filter; assuming it is not strict"
            );
            return None;
        }
    };

    if original != 1 {
        return None;
    }

    match std::fs::write(&path, b"0") {
        Ok(()) => {
            tracing::info!(
                event = "rp_filter_changed",
                category = "route",
                interface = %name,
                "set rp_filter=0 (was 1) to accept virtual subnet traffic"
            );
            Some(RpFilterGuard { path, original })
        }
        Err(err) => {
            tracing::warn!(
                event = "rp_filter_changed",
                category = "route",
                interface = %name,
                error = %err,
                "failed to set rp_filter=0; continuing"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ConfigError;

    fn invalid_mtu_config() -> NetworkConfig {
        NetworkConfig {
            name: "test".to_string(),
            virtual_ip: "10.77.0.1".parse().expect("valid virtual ip"),
            prefix_len: 24,
            mtu: 500,
            tun_name: "p2ptest0".to_string(),
            peers: Vec::new(),
        }
    }

    #[test]
    fn io_errors_map_to_spec_variants() {
        assert_eq!(
            map_io_error(&io::Error::from_raw_os_error(libc::EPERM)),
            TunError::Permission
        );
        assert_eq!(
            map_io_error(&io::Error::from_raw_os_error(libc::EACCES)),
            TunError::Permission
        );
        assert_eq!(
            map_io_error(&io::Error::from_raw_os_error(libc::EBUSY)),
            TunError::DeviceBusy
        );
        assert!(matches!(
            map_io_error(&io::Error::from_raw_os_error(libc::ENOENT)),
            TunError::Io(_)
        ));
    }

    #[test]
    fn rp_filter_values_are_parsed() {
        assert_eq!(parse_rp_filter("0\n"), Some(0));
        assert_eq!(parse_rp_filter("1\n"), Some(1));
        assert_eq!(parse_rp_filter(" 2 "), Some(2));
        assert_eq!(parse_rp_filter("strict"), None);
        assert_eq!(parse_rp_filter(""), None);
        assert_eq!(parse_rp_filter("256"), None);
    }

    #[test]
    fn cap_eff_detects_net_admin() {
        assert!(has_cap_net_admin(
            "Name:\ttest\nCapEff:\t0000000000001000\n"
        ));
        assert!(!has_cap_net_admin("CapEff:\t0000000000000fff\n"));
        assert!(!has_cap_net_admin("Name:\ttest\n"));
        assert_eq!(
            parse_cap_eff("CapEff:\t0000003fffffffff\n"),
            Some(0x003f_ffff_ffff)
        );
        assert!(caps_have_net_admin(0x1000));
        assert!(!caps_have_net_admin(0x0fff));
    }

    #[test]
    fn read_cap_eff_reads_a_fixture_path() {
        let path =
            std::env::temp_dir().join(format!("p2p-net-cap-eff-{}-fixture", std::process::id()));
        std::fs::write(&path, "Name:\ttest\nCapEff:\t0000000000001000\n").unwrap();
        assert_eq!(read_cap_eff(&path).unwrap(), Some(0x1000));
        std::fs::write(&path, "Name:\ttest\n").unwrap();
        assert_eq!(read_cap_eff(&path).unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn subnet_is_derived_from_address_and_prefix() {
        assert_eq!(
            subnet_cidr(Ipv4Addr::new(10, 77, 0, 42), 24),
            "10.77.0.0/24"
        );
        assert_eq!(
            subnet_cidr(Ipv4Addr::new(192, 168, 5, 7), 24),
            "192.168.5.0/24"
        );
    }

    #[test]
    fn netmask_matches_prefix() {
        assert_eq!(netmask_for(24), Ipv4Addr::new(255, 255, 255, 0));
        assert_eq!(netmask_for(16), Ipv4Addr::new(255, 255, 0, 0));
    }

    #[test]
    fn preflight_reuses_config_validation() {
        assert!(matches!(
            preflight(&invalid_mtu_config()),
            Err(NetError::Config(ConfigError::MtuOutOfRange(500)))
        ));
    }
}
