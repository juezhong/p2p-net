mod support;

use std::fs;

use net_core::config::{render_config, PeerConfig};
use net_core::config_init::config_for_creator;
use net_core::credential::JoinCredential;
use net_core::network_migration::{JoinBlock, LegacyPreview, NetworkDraft};

fn legacy() -> String {
    let mut config = config_for_creator();
    config.peers.push(PeerConfig {
        virtual_ip: "10.77.0.2".parse().unwrap(),
        label: Some("朋友".into()),
    });
    format!("# original\n{}", render_config(&config).unwrap())
}

#[test]
fn identical_legacy_networks_require_rejoin_even_at_creator_address() {
    let original = legacy();
    assert_eq!(original, legacy());
    for _ in 0..2 {
        let dir = support::unique_dir("preview").unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, &original).unwrap();
        let preview = LegacyPreview::read(&dir).unwrap();
        assert_eq!(preview.name(), "p2p");
        assert_eq!(preview.local_ip().to_string(), "10.77.0.1");
        assert_eq!(preview.peers_requiring_rejoin(), 1);
        drop(preview);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(fs::read_to_string(path).unwrap(), original);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn independent_drafts_keep_identity_after_rename_and_reload() {
    let mut ids = Vec::new();
    for _ in 0..2 {
        let dir = support::unique_dir("draft").unwrap();
        let draft = NetworkDraft::create(&dir).unwrap();
        assert!(!draft.name().is_empty());
        assert!(!draft.creator_device().is_empty());
        ids.push(draft.id().to_owned());
        draft.rename("朋友网络", "游戏电脑").unwrap();
        assert!(NetworkDraft::create(&dir).is_err());
        let restored = NetworkDraft::load(&dir).unwrap();
        assert_eq!(restored.id(), ids.last().unwrap());
        assert_eq!(restored.name(), "朋友网络");
        assert_eq!(restored.creator_device(), "游戏电脑");
        fs::remove_dir_all(dir).unwrap();
    }
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn interrupted_publish_keeps_original_and_verified_backup_for_retry() {
    let dir = support::unique_dir("interrupted").unwrap();
    let path = dir.join("config.toml");
    let reservations = dir.join("reservations.toml");
    let backup = dir.join("config.toml.pre-identity");
    let target = dir.join("network-draft.json");
    let original = legacy();
    fs::write(&path, &original).unwrap();
    fs::write(&reservations, "# pending").unwrap();
    assert!(NetworkDraft::create(&dir).is_err());
    let preview = LegacyPreview::read(&dir).unwrap();
    fs::create_dir(&target).unwrap();
    assert!(preview.confirm_new_network().is_err());
    assert_eq!(fs::read_to_string(&backup).unwrap(), original);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    fs::remove_dir(&target).unwrap();
    let draft = LegacyPreview::read(&dir)
        .unwrap()
        .confirm_new_network()
        .unwrap();
    assert_eq!(NetworkDraft::load(&dir).unwrap().id(), draft.id());
    assert!(!fs::read_to_string(target).unwrap().contains("10.77.0.2"));
    assert_eq!(fs::read_to_string(path).unwrap(), original);
    assert_eq!(fs::read_to_string(reservations).unwrap(), "# pending");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn changed_source_requires_new_preview_and_never_replaces_a_backup() {
    let dir = support::unique_dir("changed").unwrap();
    let path = dir.join("config.toml");
    let backup = dir.join("config.toml.pre-identity");
    fs::write(&path, legacy()).unwrap();
    let preview = LegacyPreview::read(&dir).unwrap();
    let changed = format!("# edited\n{}", legacy());
    fs::write(&path, &changed).unwrap();
    assert!(preview.confirm_new_network().is_err());
    assert!(!backup.exists());
    fs::write(&backup, "earlier backup").unwrap();
    let preview = LegacyPreview::read(&dir).unwrap();
    assert!(preview.confirm_new_network().is_err());
    assert_eq!(fs::read_to_string(backup).unwrap(), "earlier backup");
    assert_eq!(fs::read_to_string(path).unwrap(), changed);
    assert!(!dir.join("network-draft.json").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_invite_requires_upgrade_without_falling_back_to_old_config() {
    let dir = support::unique_dir("old-peer").unwrap();
    let draft = NetworkDraft::create(&dir).unwrap();
    let inviter = "10.77.0.1".parse().unwrap();
    let assigned = "10.77.0.2".parse().unwrap();
    let invite = JoinCredential::generate(inviter, assigned, vec![inviter, assigned])
        .unwrap()
        .encode();
    let block = draft.join_block(&invite);
    assert_eq!(block, JoinBlock::UpgradeAndReinvite);
    assert!(block.to_string().contains("升级"));
    assert!(!block.to_string().contains(&invite));
    assert_eq!(draft.join_block("unknown"), JoinBlock::Unsupported);
    assert!(!dir.join("config.toml").exists());
    assert_eq!(NetworkDraft::load(&dir).unwrap().id(), draft.id());
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn redirected_directory_with_identical_config_cannot_receive_a_backup() {
    let root = support::unique_dir("redirected").unwrap();
    let dir = root.join("original");
    let other = root.join("other");
    for target in [&dir, &other] {
        fs::create_dir(target).unwrap();
        fs::write(target.join("config.toml"), legacy()).unwrap();
    }
    let preview = LegacyPreview::read(&dir).unwrap();
    fs::rename(&dir, root.join("moved")).unwrap();
    std::os::unix::fs::symlink(&other, &dir).unwrap();
    assert!(preview.confirm_new_network().is_err());
    assert_eq!(fs::read_dir(other).unwrap().count(), 1);
    fs::remove_dir_all(root).unwrap();
}
