//! Offline config-stage address reservation (ticket 035, SPEC §8.1/§9.7).
//!
//! `reserve` and `reserve ack` normally run inside the engine actor, which
//! serializes allocation and broadcasts each change. The config stage needs no
//! root and no TUN, so the initial creator with an empty peer table can
//! generate the first credential offline.
//!
//! Scheme A (ticket 035): offline allocation is allowed only for that initial
//! bootstrap. Every other node/scenario must start the engine, complete the
//! roster and reservation-snapshot sync, and reserve online. Without a
//! coordinator, two offline nodes could otherwise hand out the same address.
//!
//! The offline path writes `Offered`/`Acknowledged` atomically and marks the
//! entry `pending_broadcast`; the engine rebroadcasts it at startup (or when a
//! control peer connects) and clears the marker only after a successful send.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::{read_config_file, NetworkConfig};
use crate::config_init::DEFAULT_CREATOR_IP;
use crate::config_store::Owner;
use crate::credential::JoinReceipt;
use crate::error::ConfigError;
use crate::reservation::{
    allocate_offered_for, bare_reserve_refusal, reservation_path_for, reservation_write_hint,
    Reservation, ReservationBook, ReservationState, ReserveMode,
};

/// A credential generated offline plus the persisted reservation behind it.
///
/// Shares [`crate::reservation::OfferedReservation`] with the engine path so
/// both allocation flows return the same shape.
pub type OfflineReservation = crate::reservation::OfferedReservation;

/// Allocate and persist an `Offered` reservation without a running engine.
///
/// Fails closed unless this node is the initial creator with an
/// empty peer table. A missing/corrupt config or reservation file is an error,
/// never treated as "empty".
///
/// Ticket 036: bare `reserve` ([`ReserveMode::Bare`]) also refuses when this
/// node already owns an active local reservation, so a repeated command cannot
/// silently allocate another address. `reserve new` passes [`ReserveMode::New`].
pub fn reserve_offline(
    config_path: &Path,
    owner: Option<Owner>,
    mode: ReserveMode,
) -> Result<OfflineReservation, ConfigError> {
    let (config, creator) = load_offline_config(config_path)?;
    let book_path = reservation_path_for(config_path);
    let book = load_offline_book(&book_path)?;

    if let Some(message) =
        bare_reserve_refusal(&book.active_owner_addresses()).filter(|_| !mode.allows_existing())
    {
        return Err(ConfigError::Reservation(message));
    }

    let draft = allocate_offered_for(&config, &book, true, mode, creator, &[])?;
    let assigned = draft.reservation.assigned;
    let mut next = book;
    let outcome = next.merge(draft.reservation.clone());
    if outcome.conflict.is_some()
        || next
            .find(&draft.reservation.key())
            .map(|stored| stored.state)
            != Some(ReservationState::Offered)
    {
        return Err(ConfigError::Reservation(format!(
            "地址 {assigned} 的离线预留与现有预留冲突；请修复或显式删除 reservations.toml 后重试"
        )));
    }
    next.save(&book_path, owner).map_err(|error| {
        ConfigError::ReservationStore(reservation_write_hint(&book_path, &error))
    })?;
    let stored = next
        .find(&draft.reservation.key())
        .cloned()
        .unwrap_or(draft.reservation);
    Ok(OfflineReservation {
        reservation: stored,
        credential: draft.credential,
    })
}

/// Advance the local reservation to `Acknowledged` without a running engine.
///
/// Obeys the same scheme-A gate as [`reserve_offline`]; validates the receipt's
/// inviter/address/nonce before writing and marks the entry pending broadcast.
pub fn acknowledge_offline(
    config_path: &Path,
    receipt: &str,
    owner: Option<Owner>,
) -> Result<Reservation, ConfigError> {
    let (config, _) = load_offline_config(config_path)?;
    let receipt = JoinReceipt::decode(receipt)
        .map_err(|error| ConfigError::Reservation(format!("回执无效：{error}")))?;
    if receipt.inviter() != config.virtual_ip {
        return Err(ConfigError::Reservation(format!(
            "回执的邀请方 {} 不是本机 {}",
            receipt.inviter(),
            config.virtual_ip
        )));
    }
    let book_path = reservation_path_for(config_path);
    let book = load_offline_book(&book_path)?;
    let Some(entry) = book.find_local(receipt.assigned()).cloned() else {
        return Err(ConfigError::Reservation(format!(
            "没有找到地址 {} 的未取消预留；请先执行 reserve 生成凭证",
            receipt.assigned()
        )));
    };
    if entry.nonce != receipt.nonce() {
        return Err(ConfigError::Reservation(format!(
            "回执 nonce 与地址 {} 的预留不匹配；请确认回执属于本次 reserve",
            entry.assigned
        )));
    }
    if entry.state == ReservationState::Acknowledged {
        return Ok(entry);
    }

    let updated = Reservation::new(
        config.virtual_ip,
        entry.assigned,
        entry.nonce,
        ReservationState::Acknowledged,
        true,
        book.next_epoch(config.virtual_ip),
        now_secs(),
    )
    .with_pending_broadcast(true);
    let mut next = book;
    next.merge(updated.clone());
    next.save(&book_path, owner).map_err(|error| {
        ConfigError::ReservationStore(reservation_write_hint(&book_path, &error))
    })?;
    Ok(next.find(&updated.key()).cloned().unwrap_or(updated))
}

fn load_offline_config(path: &Path) -> Result<(NetworkConfig, bool), ConfigError> {
    let file = read_config_file(path).map_err(|error| match error {
        ConfigError::Io(message) => ConfigError::Io(format!(
            "读取配置 {} 失败（请先运行 `p2p-net config init`）：{message}",
            path.display()
        )),
        other => other,
    })?;
    let created_here = file.local.created_here;
    let config = file.into_network_config()?;
    if crate::config::allows_initial_allocation(&config, created_here) {
        return Ok((config, created_here == Some(true)));
    }
    Err(ConfigError::Reservation(format!(
        "config 模式离线预留仅限创建者（旧配置初始 {DEFAULT_CREATOR_IP}）且 peer 表为空；本机为 {}，已有 {} 个 peer。\
         请先启动引擎并完成 roster 与预留快照同步，再在线执行 reserve；已有 peer 的节点不能离线分配新地址",
        config.virtual_ip,
        config.peers.len()
    )))
}

fn load_offline_book(path: &Path) -> Result<ReservationBook, ConfigError> {
    ReservationBook::load(path)
        .map_err(|error| ConfigError::ReservationStore(format!("{}: {error}", path.display())))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{NetworkConfig, VirtualIp};
    use crate::config_init;
    use crate::config_store::write_config_atomic;
    use crate::credential::{JoinCredential, JoinNonce, JoinReceipt};
    use crate::reservation::{
        reservation_path_for, ReservationBook, ReservationState, RESERVATION_FILE_NAME,
    };
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

    fn unique_dir(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-config-stage-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn seed_config(dir: &Path, config: &NetworkConfig) -> PathBuf {
        let path = dir.join("config.toml");
        write_config_atomic(&path, config, None).expect("seed config");
        path
    }

    fn creator_config() -> NetworkConfig {
        config_init::config_for_creator()
    }

    fn joiner_config(assigned: &str) -> NetworkConfig {
        config_init::config_for_joiner_address(ip(assigned)).expect("joiner config")
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    fn creator_five_allocates_the_lowest_free_address_after_reload() {
        let dir = unique_dir("lowest-free");
        let path = dir.join("config.toml");
        let creator = config_init::config_for_creator_at(ip("10.77.0.5")).unwrap();
        crate::config_store::create_local_network(&path, &creator).unwrap();
        let first = reserve_offline(&path, None, ReserveMode::Bare).unwrap();
        let credential = JoinCredential::decode(&first.credential).unwrap();
        assert_eq!(credential.assigned(), ip("10.77.0.1"));
        let receipt = credential.receipt(JoinNonce::from_bytes([7; 8])).encode();
        acknowledge_offline(&path, &receipt, None).unwrap();
        for address in ["10.77.0.254", "10.77.0.3"] {
            let manual = reserve_offline(&path, None, ReserveMode::At(ip(address))).unwrap();
            assert_eq!(manual.reservation.assigned, ip(address));
        }
        for expected in ["10.77.0.2", "10.77.0.4", "10.77.0.6"] {
            let next = reserve_offline(&path, None, ReserveMode::New).unwrap();
            assert_eq!(next.reservation.assigned, ip(expected));
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn specified_reservation_rejects_conflicts_and_allows_reselection() {
        let dir = unique_dir("specified");
        let path = seed_config(&dir, &creator_config());
        let reserve = |address| reserve_offline(&path, None, ReserveMode::At(ip(address)));
        let first = reserve("10.77.0.5").unwrap();
        assert_eq!(first.reservation.assigned, ip("10.77.0.5"));
        for invalid in ["10.77.0.5", "10.77.0.1"] {
            assert!(reserve(invalid).is_err());
        }
        let second = reserve("10.77.0.3").unwrap();
        assert_eq!(
            JoinCredential::decode(&second.credential)
                .unwrap()
                .assigned(),
            ip("10.77.0.3")
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn initial_creator_offline_reserve_persists_offered_pending_and_returns_a_credential() {
        let dir = unique_dir("creator");
        // Let the writer create a fresh 0700 config directory, as `config
        // init` would.
        let config_dir = dir.join("p2p-net");
        let path = seed_config(&config_dir, &creator_config());

        let outcome = reserve_offline(&path, None, ReserveMode::Bare).expect("offline reserve");

        assert_eq!(outcome.reservation.inviter, ip("10.77.0.1"));
        assert_eq!(outcome.reservation.assigned, ip("10.77.0.2"));
        assert_eq!(outcome.reservation.state, ReservationState::Offered);
        assert!(outcome.reservation.owner);
        assert!(outcome.reservation.pending_broadcast);
        let credential = JoinCredential::decode(&outcome.credential).expect("credential decodes");
        assert_eq!(credential.inviter(), ip("10.77.0.1"));
        assert_eq!(credential.assigned(), ip("10.77.0.2"));
        assert!(credential.roster().contains(&ip("10.77.0.1")));
        assert!(credential.roster().contains(&ip("10.77.0.2")));

        let book_path = reservation_path_for(&path);
        let book = ReservationBook::load(&book_path).expect("reservation file");
        let entry = book.find_local(ip("10.77.0.2")).expect("Offered entry");
        assert_eq!(entry.state, ReservationState::Offered);
        assert!(entry.pending_broadcast);
        assert_eq!(mode(&book_path), 0o600);
        assert_eq!(mode(&config_dir), 0o700);
        assert!(
            crate::config::load_config(&path)
                .expect("config loads")
                .peers
                .is_empty(),
            "offline reserve must not touch the peer table"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn creator_with_a_peer_refuses_offline_reserve_and_points_at_the_engine() {
        let dir = unique_dir("creator-peer");
        let mut config = creator_config();
        config.peers.push(crate::config::PeerConfig {
            virtual_ip: ip("10.77.0.2"),
            label: None,
        });
        let path = seed_config(&dir, &config);

        let error = reserve_offline(&path, None, ReserveMode::Bare)
            .expect_err("offline reserve must refuse");
        let message = error.to_string();
        assert!(message.contains("启动引擎"), "{message}");
        assert!(message.contains("同步"), "{message}");
        assert!(
            !reservation_path_for(&path).exists(),
            "a refused offline reserve writes nothing"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ordinary_members_refuse_offline_reserve() {
        for (tag, config) in [
            ("member-b", joiner_config("10.77.0.2")),
            ("member-c", joiner_config("10.77.0.3")),
        ] {
            let dir = unique_dir(tag);
            let path = seed_config(&dir, &config);
            let error = reserve_offline(&path, None, ReserveMode::Bare)
                .expect_err("only the initial .1 may reserve offline");
            let message = error.to_string();
            assert!(message.contains("10.77.0.1"), "{message}");
            assert!(message.contains("启动引擎"), "{message}");
            assert!(!reservation_path_for(&path).exists());
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    #[test]
    fn offline_ack_advances_the_owner_entry_to_acknowledged_pending() {
        let dir = unique_dir("ack");
        let path = seed_config(&dir, &creator_config());
        let reserved = reserve_offline(&path, None, ReserveMode::Bare).expect("offline reserve");
        let credential = JoinCredential::decode(&reserved.credential).expect("credential");
        let receipt = credential.receipt(JoinNonce::from_bytes([9; 8]));

        let acked = acknowledge_offline(&path, &receipt.encode(), None).expect("offline ack");

        assert_eq!(acked.assigned, ip("10.77.0.2"));
        assert_eq!(acked.nonce, credential.nonce());
        assert_eq!(acked.state, ReservationState::Acknowledged);
        assert!(acked.pending_broadcast);
        let book = ReservationBook::load(&reservation_path_for(&path)).expect("book");
        assert_eq!(
            book.find_local(ip("10.77.0.2")).expect("entry").state,
            ReservationState::Acknowledged
        );
        assert!(
            crate::config::load_config(&path)
                .expect("config loads")
                .peers
                .is_empty(),
            "acknowledgement still does not create a member"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn offline_ack_obeys_the_same_initial_creator_gate() {
        let dir = unique_dir("ack-gate");
        let mut config = creator_config();
        config.peers.push(crate::config::PeerConfig {
            virtual_ip: ip("10.77.0.2"),
            label: None,
        });
        let path = seed_config(&dir, &config);
        let receipt = JoinReceipt::new(
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            JoinNonce::from_bytes([1; 8]),
            JoinNonce::from_bytes([2; 8]),
        )
        .expect("valid receipt");

        let error = acknowledge_offline(&path, &receipt.encode(), None)
            .expect_err("offline ack must obey the gate");
        assert!(error.to_string().contains("启动引擎"), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_existing_active_reservation_is_skipped_by_offline_allocation() {
        let dir = unique_dir("skip");
        let path = seed_config(&dir, &creator_config());
        let book_path = reservation_path_for(&path);
        let mut book = ReservationBook::new();
        book.merge(crate::reservation::Reservation::new(
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            JoinNonce::from_bytes([3; 8]),
            ReservationState::Offered,
            false,
            1,
            1,
        ));
        book.save(&book_path, None).expect("seed reservation");

        let outcome = reserve_offline(&path, None, ReserveMode::Bare).expect("offline reserve");
        assert_eq!(
            outcome.reservation.assigned,
            ip("10.77.0.3"),
            "the persisted reservation must keep .2 occupied"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bare_offline_reserve_refuses_an_active_local_entry_but_reserve_new_allocates() {
        let dir = unique_dir("bare-gate");
        let path = seed_config(&dir, &creator_config());

        let first = reserve_offline(&path, None, ReserveMode::Bare).expect("first reserve");
        assert_eq!(first.reservation.assigned, ip("10.77.0.2"));

        let error = reserve_offline(&path, None, ReserveMode::Bare)
            .expect_err("bare reserve must not allocate a second address");
        let message = error.to_string();
        assert!(message.contains("10.77.0.2"), "{message}");
        assert!(message.contains("reserve list"), "{message}");
        assert!(message.contains("reserve ack"), "{message}");
        assert!(message.contains("reserve cancel"), "{message}");
        assert!(message.contains("reserve new"), "{message}");
        let book = ReservationBook::load(&reservation_path_for(&path)).expect("book");
        assert_eq!(
            book.active().filter(|entry| entry.owner).count(),
            1,
            "a refused bare reserve adds nothing"
        );

        let second = reserve_offline(&path, None, ReserveMode::New).expect("explicit reserve new");
        assert_eq!(
            second.reservation.assigned,
            ip("10.77.0.3"),
            "reserve new explicitly allocates another address"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_config_or_corrupt_reservations_fail_closed() {
        let dir = unique_dir("fail-closed");
        let missing = dir.join("missing.toml");
        let error = reserve_offline(&missing, None, ReserveMode::Bare).expect_err("missing config");
        assert!(matches!(error, ConfigError::Io(_)), "{error:?}");

        let path = seed_config(&dir, &creator_config());
        std::fs::write(reservation_path_for(&path), b"not toml").expect("corrupt reservations");
        let error =
            reserve_offline(&path, None, ReserveMode::Bare).expect_err("corrupt reservations");
        assert!(
            matches!(error, ConfigError::ReservationStore(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains(RESERVATION_FILE_NAME));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_unwritable_directory_reports_a_chown_chmod_hint() {
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("SKIP an_unwritable_directory_reports_a_chown_chmod_hint: running as root");
            return;
        }
        let dir = unique_dir("unwritable");
        let path = seed_config(&dir, &creator_config());
        // Remove write permission from the reservation file's directory.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500))
            .expect("make directory read-only");

        let error =
            reserve_offline(&path, None, ReserveMode::Bare).expect_err("write must fail closed");
        let message = error.to_string();
        assert!(message.contains("chown"), "{message}");
        assert!(message.contains("chmod"), "{message}");

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("restore directory mode");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn owner_is_applied_to_the_reservation_file_and_later_updates_read_it_back() {
        let dir = unique_dir("owner");
        let path = seed_config(&dir, &creator_config());
        let owner = Owner {
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
        };

        let reserved =
            reserve_offline(&path, Some(owner), ReserveMode::Bare).expect("reserve with owner");
        let metadata = std::fs::metadata(reservation_path_for(&path)).expect("metadata");
        use std::os::unix::fs::MetadataExt;
        assert_eq!((metadata.uid(), metadata.gid()), (owner.uid, owner.gid));
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);

        // A later config-mode update (as the same user) must read and replace
        // the file without changing ownership.
        let credential = JoinCredential::decode(&reserved.credential).expect("credential");
        let receipt = credential.receipt(JoinNonce::from_bytes([5; 8]));
        acknowledge_offline(&path, &receipt.encode(), None).expect("ack reads the file back");
        let metadata = std::fs::metadata(reservation_path_for(&path)).expect("metadata");
        assert_eq!((metadata.uid(), metadata.gid()), (owner.uid, owner.gid));
        std::fs::remove_dir_all(&dir).ok();
    }
}
