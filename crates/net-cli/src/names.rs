//! Local display-name resolution for command targets (ticket 041).
//!
//! Names are local aliases only. Resolution first accepts a virtual IP
//! unchanged, then matches the engine's live status snapshot exactly. It
//! never reads the CLI's startup [`net_core::config::NetworkConfig`], so a
//! peer learned or renamed after the CLI started is still addressable.
//!
//! Names may collide. A duplicate name is an error that lists every matching
//! IP; the first match is never chosen silently.

use net_core::actor::StatusSnapshot;
use net_core::config::VirtualIp;

/// Parse a target as a virtual IP, trimming surrounding whitespace.
pub(crate) fn parse_virtual_ip(target: &str) -> Option<VirtualIp> {
    target.trim().parse().ok()
}

/// Resolve `<IP|name>` against the live snapshot.
///
/// IP parsing always wins, matching the command grammar. When no configured
/// peer has the exact (trimmed) display name, the error points at `peers`;
/// duplicates list every matching address and never pick one.
pub(crate) fn resolve_peer_target(
    snapshot: &StatusSnapshot,
    target: &str,
) -> Result<VirtualIp, String> {
    let trimmed = target.trim();
    if let Ok(peer) = trimmed.parse::<VirtualIp>() {
        return Ok(peer);
    }
    let mut matches: Vec<VirtualIp> = snapshot
        .peers
        .iter()
        .filter(|peer| peer.display_name.as_deref() == Some(trimmed))
        .map(|peer| peer.peer)
        .collect();
    matches.sort();
    matches.dedup();
    match matches.as_slice() {
        [] => Err(format!(
            "未找到名称 “{trimmed}”；请用 `peers` 查看本机名称，或直接输入虚拟 IP"
        )),
        [only] => Ok(*only),
        many => Err(format!(
            "名称 “{trimmed}” 匹配多个 peer：{}；请改用虚拟 IP 指定",
            many.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::actor::{IntroductionStatus, PeerStatus, StatusSnapshot};
    use net_core::domain::{EngineState, PairingOrigin, SessionState};
    use net_core::link::LinkStats;

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

    fn peer(address: &str, name: Option<&str>) -> PeerStatus {
        PeerStatus {
            peer: ip(address),
            state: SessionState::Idle,
            generation: None,
            rtt_ms: None,
            stats: LinkStats::default(),
            origin: PairingOrigin::Manual,
            introduced_by: None,
            control_available: false,
            display_name: name.map(ToString::to_string),
            remote_left: None,
            last_failure: None,
            intent: None,
        }
    }

    fn snapshot(peers: Vec<PeerStatus>) -> StatusSnapshot {
        StatusSnapshot {
            engine: EngineState::Running,
            peers,
            unpersisted_peers: Vec::new(),
            config_path: None,
            reservations: Vec::new(),
            reservation_error: None,
            drop_unknown_address: 0,
            drop_peer_offline: 0,
            drop_invalid: 0,
            introduction: IntroductionStatus::default(),
        }
    }

    #[test]
    fn an_ip_target_is_returned_without_consulting_names() {
        let snapshot = snapshot(vec![peer("10.77.0.2", Some("老王"))]);
        assert_eq!(
            resolve_peer_target(&snapshot, " 10.77.0.3 ").unwrap(),
            ip("10.77.0.3")
        );
        assert_eq!(
            resolve_peer_target(&snapshot, "10.77.0.2").unwrap(),
            ip("10.77.0.2"),
            "the IP branch wins even when that peer also has a name"
        );
    }

    #[test]
    fn a_unique_name_resolves_to_its_configured_peer() {
        let snapshot = snapshot(vec![
            peer("10.77.0.2", Some("老王")),
            peer("10.77.0.3", Some("fedora-vm")),
        ]);
        assert_eq!(
            resolve_peer_target(&snapshot, "  老王 ").unwrap(),
            ip("10.77.0.2")
        );
    }

    #[test]
    fn an_unknown_name_is_an_actionable_error() {
        let snapshot = snapshot(vec![peer("10.77.0.2", Some("老王"))]);
        let error = resolve_peer_target(&snapshot, "老王王").expect_err("unknown name");
        assert!(error.contains("未找到名称"), "{error}");
        assert!(error.contains("peers"), "{error}");
        assert!(error.contains("虚拟 IP"), "{error}");
    }

    #[test]
    fn a_duplicate_name_lists_every_match_and_never_picks_one() {
        let snapshot = snapshot(vec![
            peer("10.77.0.3", Some("老王")),
            peer("10.77.0.2", Some("老王")),
        ]);
        let error = resolve_peer_target(&snapshot, "老王").expect_err("ambiguous name");
        assert!(error.contains("匹配多个 peer"), "{error}");
        assert!(error.contains("10.77.0.2, 10.77.0.3"), "{error}");
        assert!(error.contains("虚拟 IP"), "{error}");
    }

    #[test]
    fn names_are_matched_exactly_after_trimming() {
        let snapshot = snapshot(vec![peer("10.77.0.2", Some("老王"))]);
        assert!(resolve_peer_target(&snapshot, "老 王").is_err());
    }
}
