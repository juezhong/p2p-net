mod support;

use std::fs;

use net_core::network_identity::NetworkStore;

#[test]
fn independent_networks_coexist_without_using_existing_configuration() {
    let dir = support::unique_dir("independent").unwrap();
    fs::write(dir.join("config.toml"), b"\xff").unwrap();
    fs::write(dir.join("reservations.toml"), b"\xfe").unwrap();
    let store = NetworkStore::new(&dir);
    let first = store.create().unwrap();
    let second = store.create().unwrap();
    assert_ne!(first.id(), second.id());
    assert_ne!(first.creator_id(), second.creator_id());
    assert_eq!(first.name(), format!("我的网络-{}", &first.id()[..6]));
    assert!(!first.creator_device().is_empty());
    assert_eq!(store.load(first.id()).unwrap(), first);
    assert_eq!(store.load(second.id()).unwrap(), second);
    assert_eq!(fs::read(dir.join("config.toml")).unwrap(), b"\xff");
    assert_eq!(fs::read(dir.join("reservations.toml")).unwrap(), b"\xfe");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn same_names_preserve_both_identities_after_reopening() {
    let dir = support::unique_dir("rename").unwrap();
    let store = NetworkStore::new(&dir);
    let first = store.create().unwrap();
    let second = store.create().unwrap();
    store.rename(first.id(), "周末", "游戏电脑").unwrap();
    assert_eq!(store.load(second.id()).unwrap(), second);
    store.rename(second.id(), "周末", "游戏电脑").unwrap();
    assert!(store.rename(first.id(), " ", "电脑").is_err());
    drop(store);

    let reopened = NetworkStore::new(&dir);
    let networks = reopened.list().unwrap();
    assert_eq!(networks.len(), 2);
    for original in [first, second] {
        let saved = reopened.load(original.id()).unwrap();
        assert!(networks.contains(&saved));
        assert_eq!(saved.id(), original.id());
        assert_eq!(saved.creator_id(), original.creator_id());
        assert_eq!(saved.name(), "周末");
        assert_eq!(saved.creator_device(), "游戏电脑");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reopening_invalid_records_never_repairs_or_downgrades_them() {
    let dir = support::unique_dir("invalid-identity").unwrap();
    let store = NetworkStore::new(&dir);
    assert!(store.list().unwrap().is_empty());
    let original = store.create().unwrap();
    let other = store.create().unwrap();
    let path = dir.join("networks").join(format!("{}.json", original.id()));
    let record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (field, value) in [
        ("version", serde_json::json!(2)),
        ("id", serde_json::json!(other.id())),
        ("creator_id", serde_json::json!("invalid")),
        ("creator_device", serde_json::json!("")),
        ("name", serde_json::json!("\n")),
    ] {
        let mut damaged = record.clone();
        damaged[field] = value;
        let bytes = serde_json::to_vec(&damaged).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert!(store.load(original.id()).is_err(), "{field}");
        assert!(store.rename(original.id(), "新网", "电脑").is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(store.load(other.id()).unwrap(), other);
    }
    fs::remove_file(&path).unwrap();
    assert!(store.load(original.id()).is_err());
    assert!(!path.exists());
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn redirected_storage_cannot_change_another_network_directory() {
    let dir = support::unique_dir("identity-directory").unwrap();
    let other = NetworkStore::new(&dir.join("other"));
    let network = other.create().unwrap();
    std::os::unix::fs::symlink(dir.join("other/networks"), dir.join("networks")).unwrap();
    let store = NetworkStore::new(&dir);
    assert!(store.create().is_err());
    assert!(store.rename(network.id(), "其他", "电脑").is_err());
    assert!(store.list().is_err());
    assert_eq!(other.list().unwrap(), vec![network]);
    fs::remove_dir_all(dir).unwrap();
}
