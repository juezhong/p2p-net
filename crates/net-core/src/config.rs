//! Configuration model: parsing, validation and default path resolution.
//!
//! The on-disk TOML shape (SPEC §8.2) differs from the public runtime type
//! [`NetworkConfig`] (SPEC §6.1). [`ConfigFile`] mirrors the file; converting it
//! validates every rule in SPEC §8.3.

use std::fmt;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::ConfigError;

/// Maximum number of peers accepted by v0.1 (SPEC §4.3).
pub const MAX_PEERS: usize = 8;
/// Minimum TUN MTU accepted by v0.1 (SPEC §5.4).
pub const MIN_MTU: u16 = 576;
/// Maximum TUN MTU accepted by v0.1 (SPEC §5.4).
pub const MAX_MTU: u16 = 1160;
/// Only /24 virtual networks are supported by v0.1 (SPEC §8.1).
pub const REQUIRED_PREFIX_LEN: u8 = 24;
/// Maximum interface name length accepted by the kernel (SPEC §8.3).
pub const MAX_TUN_NAME_LEN: usize = 15;

/// A virtual IPv4 address that is guaranteed to be a usable host address.
///
/// v0.1 networks are always /24, so the last octet decides whether an address
/// is the network (`.0`) or broadcast (`.255`) address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VirtualIp(Ipv4Addr);

impl VirtualIp {
    /// Build a virtual IP, rejecting the network and broadcast address of a
    /// /24 subnet.
    pub fn new(addr: Ipv4Addr) -> Result<Self, ConfigError> {
        let last = addr.octets()[3];
        if last == 0 || last == 255 {
            Err(ConfigError::NetworkOrBroadcast(addr))
        } else {
            Ok(Self(addr))
        }
    }

    /// Return the wrapped IPv4 address.
    pub fn get(self) -> Ipv4Addr {
        self.0
    }

    /// Whether both addresses belong to the same /24 subnet.
    pub fn is_same_subnet(self, other: Self) -> bool {
        self.0.octets()[..3] == other.0.octets()[..3]
    }
}

impl fmt::Display for VirtualIp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for VirtualIp {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let addr = s
            .parse::<Ipv4Addr>()
            .map_err(|_| ConfigError::InvalidAddress)?;
        Self::new(addr)
    }
}

impl Serialize for VirtualIp {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0.to_string())
    }
}

impl<'de> Deserialize<'de> for VirtualIp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// A configured peer. The virtual IP is the peer identity in v0.1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerConfig {
    /// Peer virtual IP; never equal to the local virtual IP.
    pub virtual_ip: VirtualIp,
    /// Optional human-readable label; never used for routing.
    pub label: Option<String>,
}

/// Validated runtime configuration for one virtual network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkConfig {
    /// Display/logging name only.
    pub name: String,
    /// This node's virtual IP (also written to the TUN interface).
    pub virtual_ip: VirtualIp,
    /// Prefix length; v0.1 requires 24.
    pub prefix_len: u8,
    /// Configured TUN MTU in bytes.
    pub mtu: u16,
    /// TUN interface name.
    pub tun_name: String,
    /// Statically configured peers.
    pub peers: Vec<PeerConfig>,
}

impl NetworkConfig {
    /// Validate every rule from SPEC §8.3.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.prefix_len != REQUIRED_PREFIX_LEN {
            return Err(ConfigError::UnsupportedPrefixLen(self.prefix_len));
        }
        if !(MIN_MTU..=MAX_MTU).contains(&self.mtu) {
            return Err(ConfigError::MtuOutOfRange(self.mtu));
        }
        validate_tun_name(&self.tun_name)?;
        if self.peers.len() > MAX_PEERS {
            return Err(ConfigError::TooManyPeers(self.peers.len()));
        }

        let mut seen = Vec::with_capacity(self.peers.len());
        for peer in &self.peers {
            if peer.virtual_ip == self.virtual_ip {
                return Err(ConfigError::PeerIsSelf(peer.virtual_ip.get()));
            }
            if !self.virtual_ip.is_same_subnet(peer.virtual_ip) {
                return Err(ConfigError::PeerNotInSubnet(peer.virtual_ip.get()));
            }
            if seen.contains(&peer.virtual_ip) {
                return Err(ConfigError::DuplicatePeer(peer.virtual_ip.get()));
            }
            seen.push(peer.virtual_ip);
        }
        Ok(())
    }
}

/// Raw TOML file layout (SPEC §8.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// `[network]` section.
    pub network: NetworkSection,
    /// `[tun]` section.
    pub tun: TunSection,
    /// `[[peers]]` table array; may be absent.
    #[serde(default)]
    pub peers: Vec<PeerSection>,
    /// `[log]` section; may be absent.
    #[serde(default)]
    pub log: Option<LogSection>,
    #[serde(default, skip_serializing_if = "LocalSettings::is_empty")]
    pub local: LocalSettings,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalSettings {
    pub created_here: Option<bool>,
    pub personal_note: String,
}

impl LocalSettings {
    fn is_empty(&self) -> bool {
        self.created_here.is_none() && self.personal_note.is_empty()
    }
}

pub fn allows_initial_allocation(config: &NetworkConfig, created_here: Option<bool>) -> bool {
    config.peers.is_empty()
        && match created_here {
            Some(true) => crate::address::is_host_address(config.virtual_ip),
            Some(false) => false,
            None => crate::address::last_octet(config.virtual_ip) == Some(1),
        }
}

/// `[network]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkSection {
    /// Display/logging name.
    pub name: String,
    /// This node's virtual IP.
    pub virtual_ip: VirtualIp,
    /// Prefix length.
    pub prefix_len: u8,
    /// TUN MTU.
    pub mtu: u16,
}

/// `[tun]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TunSection {
    /// Interface name.
    pub name: String,
}

/// `[[peers]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerSection {
    /// Peer virtual IP.
    pub ip: VirtualIp,
    /// Optional label.
    #[serde(default)]
    pub label: Option<String>,
}

/// `[log]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogSection {
    /// Log level: `error`, `warn`, `info` or `debug`.
    pub level: String,
}

impl From<NetworkConfig> for ConfigFile {
    fn from(config: NetworkConfig) -> Self {
        ConfigFile {
            network: NetworkSection {
                name: config.name,
                virtual_ip: config.virtual_ip,
                prefix_len: config.prefix_len,
                mtu: config.mtu,
            },
            tun: TunSection {
                name: config.tun_name,
            },
            peers: config
                .peers
                .into_iter()
                .map(|peer| PeerSection {
                    ip: peer.virtual_ip,
                    label: peer.label,
                })
                .collect(),
            log: None,
            local: LocalSettings::default(),
        }
    }
}

impl ConfigFile {
    /// Convert the file model into the validated runtime model.
    pub fn into_network_config(self) -> Result<NetworkConfig, ConfigError> {
        let config = NetworkConfig {
            name: self.network.name,
            virtual_ip: self.network.virtual_ip,
            prefix_len: self.network.prefix_len,
            mtu: self.network.mtu,
            tun_name: self.tun.name,
            peers: self
                .peers
                .into_iter()
                .map(|peer| PeerConfig {
                    virtual_ip: peer.ip,
                    label: peer.label,
                })
                .collect(),
        };
        config.validate()?;
        Ok(config)
    }
}

/// Validate a TUN interface name (1–15 characters, no `/` or whitespace).
///
/// Exposed so `net-engine --cleanup --tun-name <name>` applies the same rule
/// as a loaded `config.toml` (SPEC §8.3/§18.8.5).
pub fn validate_tun_name(name: &str) -> Result<(), ConfigError> {
    let valid = (1..=MAX_TUN_NAME_LEN).contains(&name.chars().count())
        && !name.contains('/')
        && !name.chars().any(char::is_whitespace);
    if valid {
        Ok(())
    } else {
        Err(ConfigError::InvalidTunName(name.to_string()))
    }
}

fn map_toml_error(err: toml::de::Error) -> ConfigError {
    let message = err.to_string();
    if message.contains("unknown field") {
        ConfigError::UnknownField(message)
    } else {
        ConfigError::Parse(message)
    }
}

/// Parse and validate a configuration from TOML text.
pub fn parse_config_str(text: &str) -> Result<NetworkConfig, ConfigError> {
    let file: ConfigFile = toml::from_str(text).map_err(map_toml_error)?;
    file.into_network_config()
}

/// Render a validated runtime configuration back to the on-disk TOML shape.
///
/// The interactive CLI uses this to generate a config file without asking the
/// user to write TOML (ticket 013). The output parses back to an equal
/// [`NetworkConfig`].
pub fn render_config(config: &NetworkConfig) -> Result<String, ConfigError> {
    let file = ConfigFile::from(config.clone());
    toml::to_string_pretty(&file).map_err(|err| ConfigError::Parse(err.to_string()))
}

/// Load and validate a configuration from `path`.
pub fn load_config(path: &Path) -> Result<NetworkConfig, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|err| ConfigError::Io(err.to_string()))?;
    parse_config_str(&text)
}

/// Read the raw TOML file model without converting it to [`NetworkConfig`].
///
/// Runtime peer write-back uses this so `[network]`, `[tun]` and `[log]` keep
/// their handwritten values (and CLI overrides are never persisted).
pub fn read_config_file(path: &Path) -> Result<ConfigFile, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|err| ConfigError::Io(err.to_string()))?;
    toml::from_str(&text).map_err(map_toml_error)
}

/// Render a raw [`ConfigFile`] back to TOML.
pub fn render_config_file(file: &ConfigFile) -> Result<String, ConfigError> {
    toml::to_string_pretty(file).map_err(|err| ConfigError::Parse(err.to_string()))
}

/// Resolve the default config path from explicit `XDG_CONFIG_HOME` and `HOME`
/// values. Empty values are treated as unset by the callers.
///
/// All entry points use [`crate::config_path::resolve_config_target`], which adds
/// `P2P_NET_CONFIG`, explicit `--config` and the `sudo` caller, and normalizes
/// a directory target to `<dir>/config.toml`; this function is only the
/// current-user XDG helper it reuses.
pub fn config_path_from(xdg_config_home: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    match xdg_config_home {
        Some(dir) => Some(dir.join("p2p-net").join("config.toml")),
        None => home.map(|dir| dir.join(".config").join("p2p-net").join("config.toml")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"
[network]
name = "home"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pnet0"

[[peers]]
ip = "10.77.0.2"
label = "desktop"

[log]
level = "info"
"#;

    fn ip(addr: &str) -> VirtualIp {
        addr.parse().expect("valid test virtual ip")
    }

    #[test]
    fn parses_valid_config() {
        let cfg = parse_config_str(EXAMPLE).expect("valid config");
        assert_eq!(cfg.name, "home");
        assert_eq!(cfg.virtual_ip, ip("10.77.0.1"));
        assert_eq!(cfg.prefix_len, 24);
        assert_eq!(cfg.mtu, 1160);
        assert_eq!(cfg.tun_name, "p2pnet0");
        assert_eq!(
            cfg.peers,
            vec![PeerConfig {
                virtual_ip: ip("10.77.0.2"),
                label: Some("desktop".to_string()),
            }]
        );
    }

    #[test]
    fn rendered_config_roundtrips() {
        let cfg = parse_config_str(EXAMPLE).expect("valid config");
        let text = render_config(&cfg).expect("render config");
        assert_eq!(parse_config_str(&text).expect("reparse"), cfg);
    }

    #[test]
    fn generated_configs_roundtrip_through_toml() {
        let configs = [
            NetworkConfig {
                name: "p2p".to_string(),
                virtual_ip: ip("10.77.0.1"),
                prefix_len: 24,
                mtu: 1160,
                tun_name: "p2pnet0".to_string(),
                peers: vec![],
            },
            NetworkConfig {
                name: "p2p".to_string(),
                virtual_ip: ip("10.77.0.2"),
                prefix_len: 24,
                mtu: 1160,
                tun_name: "p2pnet0".to_string(),
                peers: vec![PeerConfig {
                    virtual_ip: ip("10.77.0.1"),
                    label: None,
                }],
            },
        ];
        for config in configs {
            config.validate().expect("generated config validates");
            let text = render_config(&config).expect("render generated config");
            assert_eq!(
                parse_config_str(&text).expect("generated config reparses"),
                config
            );
        }
    }

    #[test]
    fn accepts_config_without_optional_sections() {
        let text = r#"
[network]
name = "min"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pnet0"
"#;
        let cfg = parse_config_str(text).expect("valid minimal config");
        assert!(cfg.peers.is_empty());
    }

    #[test]
    fn virtual_ip_rejects_network_address() {
        let err = VirtualIp::new(Ipv4Addr::new(10, 77, 0, 0)).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::NetworkOrBroadcast(a) if a == Ipv4Addr::new(10, 77, 0, 0)
        ));
    }

    #[test]
    fn virtual_ip_rejects_broadcast_address() {
        let err = VirtualIp::new(Ipv4Addr::new(10, 77, 0, 255)).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::NetworkOrBroadcast(a) if a == Ipv4Addr::new(10, 77, 0, 255)
        ));
    }

    #[test]
    fn peer_outside_subnet_is_rejected() {
        let text = r#"
[network]
name = "n"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pnet0"

[[peers]]
ip = "10.88.0.2"
"#;
        let err = parse_config_str(text).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::PeerNotInSubnet(a) if a == Ipv4Addr::new(10, 88, 0, 2)
        ));
    }

    #[test]
    fn prefix_must_be_24() {
        let text = r#"
[network]
name = "n"
virtual_ip = "10.77.0.1"
prefix_len = 16
mtu = 1160

[tun]
name = "p2pnet0"
"#;
        let err = parse_config_str(text).unwrap_err();
        assert!(matches!(err, ConfigError::UnsupportedPrefixLen(16)));
    }

    #[test]
    fn duplicate_peer_is_rejected() {
        let text = r#"
[network]
name = "n"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pnet0"

[[peers]]
ip = "10.77.0.2"

[[peers]]
ip = "10.77.0.2"
"#;
        let err = parse_config_str(text).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::DuplicatePeer(a) if a == Ipv4Addr::new(10, 77, 0, 2)
        ));
    }

    #[test]
    fn peer_must_not_equal_self() {
        let text = r#"
[network]
name = "n"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pnet0"

[[peers]]
ip = "10.77.0.1"
"#;
        let err = parse_config_str(text).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::PeerIsSelf(a) if a == Ipv4Addr::new(10, 77, 0, 1)
        ));
    }

    #[test]
    fn more_than_eight_peers_is_rejected() {
        let mut text = String::from(
            r#"
[network]
name = "n"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pnet0"
"#,
        );
        for host in 2..=10 {
            text.push_str(&format!("\n[[peers]]\nip = \"10.77.0.{host}\"\n"));
        }
        let err = parse_config_str(&text).unwrap_err();
        assert!(matches!(err, ConfigError::TooManyPeers(9)));
    }

    #[test]
    fn mtu_bounds_are_inclusive() {
        for (mtu, valid) in [(575, false), (576, true), (1160, true), (1161, false)] {
            let text = format!(
                r#"
[network]
name = "n"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = {mtu}

[tun]
name = "p2pnet0"
"#
            );
            let result = parse_config_str(&text);
            if valid {
                assert_eq!(result.expect("valid mtu").mtu, mtu);
            } else {
                assert!(matches!(
                    result.unwrap_err(),
                    ConfigError::MtuOutOfRange(v) if v == mtu
                ));
            }
        }
    }

    #[test]
    fn tun_name_length_and_characters_are_validated() {
        let invalid = ["", "abcdefghijklmnop", "p2p/net", "p2p net", "p2p\tnet"];
        for name in invalid {
            let text = format!(
                r#"
[network]
name = "n"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "{name}"
"#
            );
            let err = parse_config_str(&text).unwrap_err();
            assert!(
                matches!(err, ConfigError::InvalidTunName(ref n) if n == name),
                "unexpected error for {name:?}: {err:?}"
            );
        }

        let text = r#"
[network]
name = "n"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "abcdefghijklmno"
"#;
        assert_eq!(
            parse_config_str(text)
                .expect("15-char name is valid")
                .tun_name,
            "abcdefghijklmno"
        );
    }

    #[test]
    fn unknown_field_is_rejected() {
        let text = r#"
[network]
name = "n"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160
mystery = "typo"

[tun]
name = "p2pnet0"
"#;
        let err = parse_config_str(text).unwrap_err();
        assert!(
            matches!(err, ConfigError::UnknownField(_)),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn malformed_toml_is_a_parse_error() {
        let err = parse_config_str("this is not toml").unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)), "unexpected: {err:?}");
    }

    #[test]
    fn missing_file_is_an_io_error() {
        let err = load_config(Path::new("/definitely/not/a/p2p-net/config.toml")).unwrap_err();
        assert!(matches!(err, ConfigError::Io(_)), "unexpected: {err:?}");
    }

    #[test]
    fn default_path_prefers_xdg_then_home() {
        assert_eq!(
            config_path_from(Some(Path::new("/xdg")), Some(Path::new("/home/u"))),
            Some(PathBuf::from("/xdg/p2p-net/config.toml"))
        );
        assert_eq!(
            config_path_from(None, Some(Path::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/p2p-net/config.toml"))
        );
        assert_eq!(config_path_from(None, None), None);
    }
}
