use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config_store::{create_secret_file, write_secret_file};
use crate::error::ConfigError;
use crate::sys::{fill_os_random, hex_lower, sanitize_display_name};

const VERSION: u8 = 1;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkIdentity {
    version: u8,
    id: String,
    name: String,
    creator_id: String,
    creator_device: String,
}

impl NetworkIdentity {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn creator_id(&self) -> &str {
        &self.creator_id
    }

    pub fn creator_device(&self) -> &str {
        &self.creator_device
    }

    fn encode(&self) -> Result<Vec<u8>, ConfigError> {
        serde_json::to_vec(self).map_err(|err| ConfigError::Parse(err.to_string()))
    }
}

fn io_error(err: std::io::Error) -> ConfigError {
    ConfigError::Io(err.to_string())
}

fn random_id() -> Result<String, ConfigError> {
    let mut bytes = [0; 16];
    fill_os_random(&mut bytes).map_err(io_error)?;
    Ok(hex_lower(&bytes))
}

fn display_name(raw: &str) -> Result<String, ConfigError> {
    sanitize_display_name(raw)
        .filter(|name| name == raw.trim())
        .ok_or_else(|| ConfigError::Parse("invalid display name".into()))
}

/// Network ids are 32 lowercase hex characters (128-bit, two hex per byte).
///
/// Shared with the member directory so both layers key off the same stable
/// network id produced by [`NetworkStore`].
pub(crate) fn valid_network_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub struct NetworkStore {
    dir: PathBuf,
}

impl NetworkStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("networks"),
        }
    }

    pub fn create(&self) -> Result<NetworkIdentity, ConfigError> {
        let id = random_id()?;
        let network = NetworkIdentity {
            version: VERSION,
            name: format!("朋友网络-{}", &id[..6]),
            id,
            creator_id: random_id()?,
            creator_device: "我的电脑".into(),
        };
        create_secret_file(&self.path(network.id())?, &network.encode()?)?;
        Ok(network)
    }

    fn check_directory(&self) -> Result<(), ConfigError> {
        match fs::symlink_metadata(&self.dir) {
            Ok(metadata) if metadata.is_dir() => Ok(()),
            Ok(_) => Err(ConfigError::UnsafePath(self.dir.display().to_string())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(io_error(err)),
        }
    }

    fn path(&self, id: &str) -> Result<PathBuf, ConfigError> {
        self.check_directory()?;
        if !valid_network_id(id) {
            return Err(ConfigError::Parse("invalid network id".into()));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    pub fn load(&self, id: &str) -> Result<NetworkIdentity, ConfigError> {
        let path = self.path(id)?;
        if !fs::symlink_metadata(&path).map_err(io_error)?.is_file() {
            return Err(ConfigError::UnsafePath(path.display().to_string()));
        }
        let network: NetworkIdentity =
            serde_json::from_slice(&fs::read(path).map_err(io_error)?)
                .map_err(|_| ConfigError::Parse("invalid network identity".into()))?;
        if network.version != VERSION
            || network.id != id
            || !valid_network_id(&network.creator_id)
            || display_name(&network.name)? != network.name
            || display_name(&network.creator_device)? != network.creator_device
        {
            return Err(ConfigError::Parse("invalid network identity".into()));
        }
        Ok(network)
    }

    pub fn list(&self) -> Result<Vec<NetworkIdentity>, ConfigError> {
        self.check_directory()?;
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_error(err)),
        };
        let mut networks = Vec::new();
        for entry in entries {
            let filename = entry.map_err(io_error)?.file_name();
            if let Some(id) = filename
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
            {
                networks.push(self.load(id)?);
            }
        }
        networks.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(networks)
    }

    pub fn rename(
        &self,
        id: &str,
        name: &str,
        creator_device: &str,
    ) -> Result<NetworkIdentity, ConfigError> {
        let mut network = self.load(id)?;
        network.name = display_name(name)?;
        network.creator_device = display_name(creator_device)?;
        write_secret_file(&self.path(id)?, &network.encode()?, None)?;
        Ok(network)
    }
}
