//! Headless end-to-end test-harness helpers (ticket 056).
//!
//! This module contains only the platform-neutral pieces used by the
//! test-only `headless-e2e` binary and by the ticket's automated checks:
//! configuration creation/join through the real [`ConfigApi`], offline
//! reservation/acknowledgement, and typed extraction of the one-time texts and
//! peer events from the real pipe protocol.
//!
//! It is **not** a user-facing API: no published binary calls it, and the
//! Windows driver lives in `src/bin/headless_e2e.rs` behind the `test-tun`
//! feature. Nothing here fabricates a peer or a network result; real pairing
//! still needs a real Linux v0.1.0 peer and a real Windows host.

use std::path::Path;

use net_core::config::{NetworkConfig, VirtualIp};
use net_core::credential::{JoinCredential, JoinNonce};
use net_core::domain::{Event, PairingPrompt};
use net_core::embedded::{ConfigApi, FileConfigApi};
use net_core::error::UiError;
use net_core::reservation::{OfferedReservation, Reservation, ReserveMode};

/// Load an existing creator configuration, or create the default `.1` one.
///
/// Re-running the harness never overwrites `config.toml`; the file is the
/// single-writer contract from SPEC §18.6.3.
pub fn ensure_creator_config(config_path: &Path) -> Result<NetworkConfig, UiError> {
    let api = FileConfigApi::new();
    if config_path.exists() {
        return api.load(config_path);
    }
    let config = api.creator();
    api.commit(config_path, &config)?;
    Ok(config)
}

/// Load an existing joiner configuration, or create one from `p2pjoin1:`.
///
/// A persisted configuration always wins; the credential is only consumed on
/// first creation.
pub fn ensure_joiner_config(
    config_path: &Path,
    credential: &str,
) -> Result<NetworkConfig, UiError> {
    let api = FileConfigApi::new();
    if config_path.exists() {
        return api.load(config_path);
    }
    let config = api.joiner(credential)?;
    api.commit(config_path, &config)?;
    Ok(config)
}

/// Offline (engine stopped) address reservation for the initial `.1`.
pub fn reserve_offline(config_path: &Path) -> Result<OfferedReservation, UiError> {
    FileConfigApi::new().reserve_offline(config_path, ReserveMode::Bare)
}

/// Offline acknowledgement of a returned `p2pack1:` receipt.
pub fn acknowledge_offline(config_path: &Path, receipt: &str) -> Result<Reservation, UiError> {
    FileConfigApi::new().acknowledge_offline(config_path, receipt)
}

/// Build the `p2pack1:` receipt a joiner would return for `credential`.
///
/// **Smoke path only.** This exists so `headless-e2e --smoke` can exercise the
/// online reserve/ack/invite command flow on a machine with no Linux peer. It
/// must never be used as evidence of a real two-host acknowledgement.
pub fn synthetic_receipt(credential: &str, nonce: [u8; 8]) -> Result<String, UiError> {
    let credential = JoinCredential::decode(credential).map_err(|error| {
        UiError::new(
            "config.invalid",
            "config",
            "入网凭证无效",
            Some(error.to_string()),
        )
    })?;
    Ok(credential.receipt(JoinNonce::from_bytes(nonce)).encode())
}

/// One `JoinCredential` event, borrowed from the sequenced event stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinCredentialEvent<'a> {
    /// Owner/inviter address.
    pub inviter: VirtualIp,
    /// Address assigned to the joiner.
    pub assigned: VirtualIp,
    /// One-time `p2pjoin1:` text.
    pub credential: &'a str,
}

/// Extract the config-stage join credential from an event.
pub fn join_credential(event: &Event) -> Option<JoinCredentialEvent<'_>> {
    match event {
        Event::JoinCredential {
            inviter,
            assigned,
            credential,
        } => Some(JoinCredentialEvent {
            inviter: *inviter,
            assigned: *assigned,
            credential,
        }),
        _ => None,
    }
}

/// Extract a one-time pairing prompt (INVITE/REPLY/comparison code).
pub fn pairing_prompt(event: &Event) -> Option<&PairingPrompt> {
    match event {
        Event::PairingPrompt(prompt) => Some(prompt),
        _ => None,
    }
}

/// The peer that just reached `Connected`, if this event says so.
pub fn connected_peer(event: &Event) -> Option<VirtualIp> {
    match event {
        Event::PeerState {
            peer,
            state: net_core::domain::SessionState::Connected,
        } => Some(*peer),
        _ => None,
    }
}

/// The peer whose session reached a terminal `Failed`, if this event says so.
pub fn failed_peer(event: &Event) -> Option<VirtualIp> {
    match event {
        Event::PeerState {
            peer,
            state: net_core::domain::SessionState::Failed,
        } => Some(*peer),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::config::load_config;
    use net_core::reservation::ReservationState;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-harness-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn creator_config_is_created_once_and_never_overwritten() {
        let dir = temp_dir("creator");
        let path = dir.join("config.toml");

        let first = ensure_creator_config(&path).expect("create");
        assert_eq!(first.virtual_ip.get().octets(), [10, 77, 0, 1]);
        assert!(first.peers.is_empty());

        // Simulate a user edit; rerunning the harness must not clobber it.
        let mut edited = load_config(&path).expect("reload");
        edited.name = "renamed-network".into();
        std::fs::write(
            &path,
            net_core::config::render_config(&edited).expect("render"),
        )
        .expect("edit config");

        let second = ensure_creator_config(&path).expect("load existing");
        assert_eq!(second.name, "renamed-network");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn offline_reserve_then_ack_writes_the_expected_state() {
        let dir = temp_dir("offline");
        let path = dir.join("config.toml");
        ensure_creator_config(&path).expect("create");

        let offered = reserve_offline(&path).expect("offline reserve");
        assert!(offered.credential.starts_with("p2pjoin1:"));
        assert_eq!(offered.reservation.assigned.get().octets(), [10, 77, 0, 2]);

        let receipt = synthetic_receipt(&offered.credential, [7; 8]).expect("receipt");
        assert!(receipt.starts_with("p2pack1:"));

        let reservation = acknowledge_offline(&path, &receipt).expect("offline ack");
        assert_eq!(reservation.state, ReservationState::Acknowledged);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn joiner_config_uses_the_assigned_address_and_roster_from_the_credential() {
        let dir = temp_dir("joiner");
        let creator_path = dir.join("creator.toml");
        ensure_creator_config(&creator_path).expect("creator");
        let offered = reserve_offline(&creator_path).expect("reserve");

        let joiner_path = dir.join("joiner.toml");
        let joiner = ensure_joiner_config(&joiner_path, &offered.credential).expect("joiner");
        assert_eq!(joiner.virtual_ip, offered.reservation.assigned);
        assert!(
            joiner
                .peers
                .iter()
                .any(|peer| peer.virtual_ip.get().octets() == [10, 77, 0, 1]),
            "the creator is imported into the address book: {joiner:?}"
        );

        // Rerunning with the same path keeps the persisted config even if the
        // credential is now absent from the caller.
        let again = ensure_joiner_config(&joiner_path, "not-a-credential").expect("load");
        assert_eq!(again, joiner);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn offline_reserve_is_refused_for_a_non_creator() {
        let dir = temp_dir("gate");
        let path = dir.join("config.toml");
        let mut config = FileConfigApi::new().creator();
        config.virtual_ip = "10.77.0.2".parse().expect("ip");
        FileConfigApi::new().commit(&path, &config).expect("commit");

        let error = reserve_offline(&path).expect_err("non-creator is refused");
        assert_eq!(error.code, "config.reservation_store");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn credential_and_pairing_prompts_are_extracted_from_events() {
        let assigned: VirtualIp = "10.77.0.2".parse().expect("ip");
        let inviter: VirtualIp = "10.77.0.1".parse().expect("ip");
        let event = Event::JoinCredential {
            inviter,
            assigned,
            credential: "p2pjoin1:abc".into(),
        };
        let credential = join_credential(&event).expect("credential");
        assert_eq!(credential.inviter, inviter);
        assert_eq!(credential.assigned, assigned);
        assert_eq!(credential.credential, "p2pjoin1:abc");
        assert!(
            join_credential(&Event::EngineState(net_core::domain::EngineState::Running)).is_none()
        );

        let event = Event::PairingPrompt(PairingPrompt::Invite {
            peer: assigned,
            text: "p2pnet1:abc".into(),
        });
        assert!(matches!(
            pairing_prompt(&event),
            Some(PairingPrompt::Invite { peer, text })
                if *peer == assigned && text == "p2pnet1:abc"
        ));
        assert!(
            pairing_prompt(&Event::EngineState(net_core::domain::EngineState::Running)).is_none()
        );
    }

    #[test]
    fn peer_state_helpers_only_match_their_state() {
        use net_core::domain::SessionState;
        let peer: VirtualIp = "10.77.0.2".parse().expect("ip");
        let connected = Event::PeerState {
            peer,
            state: SessionState::Connected,
        };
        assert_eq!(connected_peer(&connected), Some(peer));
        assert_eq!(failed_peer(&connected), None);

        let failed = Event::PeerState {
            peer,
            state: SessionState::Failed,
        };
        assert_eq!(failed_peer(&failed), Some(peer));
        assert_eq!(connected_peer(&failed), None);
    }

    #[test]
    fn a_synthetic_receipt_never_accepts_garbage() {
        let error = synthetic_receipt("not-a-credential", [0; 8]).expect_err("bad credential");
        assert_eq!(error.code, "config.invalid");
    }
}
