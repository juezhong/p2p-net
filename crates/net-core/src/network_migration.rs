use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{parse_config_str, NetworkConfig, VirtualIp};
use crate::config_store::{create_secret_file, write_secret_file};
use crate::credential::{JOIN_CREDENTIAL_PREFIX, JOIN_RECEIPT_PREFIX};
use crate::error::ConfigError;
use crate::pairing::PAIRING_ENVELOPE_PREFIX;
use crate::sys::{fill_os_random, hex_lower, sanitize_display_name};

const DRAFT: &str = "network-draft.json";

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum JoinBlock {
    #[error("旧版配对信息不能证明网络归属，请双方升级后重新邀请。")]
    UpgradeAndReinvite,
    #[error("暂不支持此入网信息，未更改网络。")]
    Unsupported,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct DraftRecord {
    version: u8,
    id: String,
    name: String,
    creator_device: String,
}

pub struct NetworkDraft {
    dir: PathBuf,
    record: DraftRecord,
}

fn display_name(raw: &str) -> Result<String, ConfigError> {
    sanitize_display_name(raw).ok_or_else(|| ConfigError::Parse("invalid display name".into()))
}

impl NetworkDraft {
    pub fn join_block(&self, text: &str) -> JoinBlock {
        let legacy = [
            JOIN_CREDENTIAL_PREFIX,
            JOIN_RECEIPT_PREFIX,
            PAIRING_ENVELOPE_PREFIX,
        ];
        if legacy
            .iter()
            .any(|prefix| text.trim_start().starts_with(prefix))
        {
            JoinBlock::UpgradeAndReinvite
        } else {
            JoinBlock::Unsupported
        }
    }

    pub fn create(dir: &Path) -> Result<Self, ConfigError> {
        if entry_exists(&dir.join("config.toml"))? {
            return Err(ConfigError::Io("preview legacy configuration first".into()));
        }
        Self::create_new(dir)
    }

    fn create_new(dir: &Path) -> Result<Self, ConfigError> {
        let mut bytes = [0; 16];
        fill_os_random(&mut bytes).map_err(|err| ConfigError::Io(err.to_string()))?;
        let id = hex_lower(&bytes);
        let record = DraftRecord {
            version: 1,
            name: format!("朋友网络-{}", &id[..6]),
            creator_device: "我的电脑".into(),
            id,
        };
        let data =
            serde_json::to_vec(&record).map_err(|err| ConfigError::Parse(err.to_string()))?;
        create_secret_file(&dir.join(DRAFT), &data)?;
        Self::load(dir)
    }

    pub fn load(dir: &Path) -> Result<Self, ConfigError> {
        let record: DraftRecord = serde_json::from_str(&read_regular(&dir.join(DRAFT))?)
            .map_err(|_| ConfigError::Parse("invalid network draft".into()))?;
        if record.version != 1
            || record.id.len() != 32
            || !record.id.bytes().all(|byte| byte.is_ascii_hexdigit())
            || display_name(&record.name)? != record.name
            || display_name(&record.creator_device)? != record.creator_device
        {
            return Err(ConfigError::Parse("invalid network draft".into()));
        }
        Ok(Self {
            dir: canonical_dir(dir)?,
            record,
        })
    }

    pub fn id(&self) -> &str {
        &self.record.id
    }

    pub fn name(&self) -> &str {
        &self.record.name
    }

    pub fn creator_device(&self) -> &str {
        &self.record.creator_device
    }

    pub fn rename(mut self, name: &str, creator_device: &str) -> Result<Self, ConfigError> {
        if canonical_dir(&self.dir)? != self.dir || Self::load(&self.dir)?.record != self.record {
            return Err(ConfigError::Io(
                "network draft changed; reload first".into(),
            ));
        }
        self.record.name = display_name(name)?;
        self.record.creator_device = display_name(creator_device)?;
        let data =
            serde_json::to_vec(&self.record).map_err(|err| ConfigError::Parse(err.to_string()))?;
        write_secret_file(&self.dir.join(DRAFT), &data, None)?;
        Ok(self)
    }
}

pub struct LegacyPreview {
    dir: PathBuf,
    original: String,
    config: NetworkConfig,
}

fn canonical_dir(dir: &Path) -> Result<PathBuf, ConfigError> {
    fs::canonicalize(dir).map_err(|err| ConfigError::Io(err.to_string()))
}

fn entry_exists(path: &Path) -> Result<bool, ConfigError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(ConfigError::Io(err.to_string())),
    }
}

fn read_regular(path: &Path) -> Result<String, ConfigError> {
    let metadata = fs::symlink_metadata(path).map_err(|err| ConfigError::Io(err.to_string()))?;
    if !metadata.is_file() {
        return Err(ConfigError::UnsafePath(path.display().to_string()));
    }
    fs::read_to_string(path).map_err(|err| ConfigError::Io(err.to_string()))
}

impl LegacyPreview {
    pub fn read(dir: &Path) -> Result<Self, ConfigError> {
        let dir = canonical_dir(dir)?;
        let original = read_regular(&dir.join("config.toml"))?;
        Ok(Self {
            config: parse_config_str(&original)?,
            dir,
            original,
        })
    }

    pub fn name(&self) -> &str {
        &self.config.name
    }

    pub fn local_ip(&self) -> VirtualIp {
        self.config.virtual_ip
    }

    pub fn peers_requiring_rejoin(&self) -> usize {
        self.config.peers.len()
    }

    pub fn confirm_new_network(self) -> Result<NetworkDraft, ConfigError> {
        if canonical_dir(&self.dir)? != self.dir
            || read_regular(&self.dir.join("config.toml"))? != self.original
        {
            return Err(ConfigError::Io(
                "configuration changed; preview again".into(),
            ));
        }
        let backup = self.dir.join("config.toml.pre-identity");
        if !entry_exists(&backup)? {
            create_secret_file(&backup, self.original.as_bytes())?;
        }
        if read_regular(&backup)? != self.original {
            return Err(ConfigError::Io("legacy backup mismatch".into()));
        }
        NetworkDraft::create_new(&self.dir)
    }
}
