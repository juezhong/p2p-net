//! Manual pairing orchestration and the `p2pnet1` envelope (SPEC §9.1).
//!
//! The SDK's INVITE/REPLY text is wrapped in `p2pnet1:<base64(JSON)>` with a
//! JSON object `{"sdk": "<raw SDK text>", "ip": "<local virtual IP>"}`. The
//! envelope lets both sides detect a duplicate virtual IP before connecting
//! and lets each side verify that the peer IP matches the one it was asked to
//! pair with. It carries no extra capability and does not modify the SDK text.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use p2p_sdk::peer_pin::ManualConfirmation;
use p2p_sdk::transport_session::ConnectedTransportPeer;
use p2p_sdk::{
    begin_creator, begin_joiner, DirectPeerError, PendingCreator, ReadyCreator, ReadyJoiner,
    TransportTuning,
};
use serde::{Deserialize, Serialize};

use crate::config::VirtualIp;
use crate::error::{NetError, PairingError, TransportError};

/// Prefix of every p2p-net pairing text.
pub const PAIRING_ENVELOPE_PREFIX: &str = "p2pnet1:";

/// How long a generated INVITE/REPLY text stays valid, in seconds.
///
/// This bounds the SDK signaling text, not the user-facing pairing timeout
/// (the CLI actor enforces its own 120 s step timeout).
const INVITE_VALIDITY_SECS: u64 = 1200;

/// JSON payload carried inside the envelope.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    /// Raw SDK INVITE or REPLY text.
    sdk: String,
    /// Virtual IP of the side that generated this text.
    ip: VirtualIp,
}

/// Wrap raw SDK pairing text in the `p2pnet1` envelope.
pub fn encode_pairing_text(sdk_text: &str, ip: VirtualIp) -> String {
    let envelope = Envelope {
        sdk: sdk_text.to_owned(),
        ip,
    };
    let json = serde_json::to_vec(&envelope).expect("pairing envelope is always serializable");
    format!("{PAIRING_ENVELOPE_PREFIX}{}", STANDARD.encode(json))
}

/// Decode a `p2pnet1` envelope into `(raw SDK text, sender virtual IP)`.
///
/// A wrong prefix, invalid base64, malformed JSON and an invalid virtual IP
/// all map to [`PairingError::InvalidText`].
pub fn decode_pairing_text(text: &str) -> Result<(String, VirtualIp), PairingError> {
    let encoded = text.strip_prefix(PAIRING_ENVELOPE_PREFIX).ok_or_else(|| {
        PairingError::InvalidText(format!("missing {PAIRING_ENVELOPE_PREFIX} prefix"))
    })?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|err| PairingError::InvalidText(format!("invalid base64: {err}")))?;
    let envelope: Envelope = serde_json::from_slice(&bytes)
        .map_err(|err| PairingError::InvalidText(format!("invalid JSON: {err}")))?;
    Ok((envelope.sdk, envelope.ip))
}

/// Decode an envelope and check it against this side's virtual IP and the peer
/// IP the user asked to pair with.
fn decode_for_peer(
    text: &str,
    self_ip: VirtualIp,
    peer: VirtualIp,
) -> Result<String, PairingError> {
    let (sdk_text, remote_ip) = decode_pairing_text(text)?;
    if remote_ip == self_ip {
        return Err(PairingError::Conflict(remote_ip));
    }
    if remote_ip != peer {
        return Err(PairingError::PeerMismatch {
            expected: peer,
            actual: remote_ip,
        });
    }
    Ok(sdk_text)
}

/// In-progress pairing session for one peer.
///
/// SDK types stay private: callers only see the envelope text, the comparison
/// code and, after [`Pairing::connect`], an authenticated transport peer.
pub struct Pairing {
    peer: VirtualIp,
    self_ip: VirtualIp,
    state: Option<State>,
    confirmation: Option<ManualConfirmation>,
    comparison_code: Option<String>,
}

enum State {
    AwaitingReply(PendingCreator),
    ReadyCreator(ReadyCreator),
    ReadyJoiner(ReadyJoiner),
}

/// Run `$body` with the ready-side value, regardless of creator/joiner role.
///
/// Both ready types expose the same methods, so this removes the duplicated
/// match arms in [`Pairing::finish_ready`] and [`Pairing::connect`].
macro_rules! with_ready {
    ($state:expr, |$ready:ident| $body:expr) => {
        match $state {
            State::ReadyCreator($ready) => $body,
            State::ReadyJoiner($ready) => $body,
            State::AwaitingReply(_) => return Err(not_ready()),
        }
    };
}

impl Pairing {
    /// Generate this side's INVITE using automatic interface and STUN discovery.
    pub async fn create(peer: VirtualIp, self_ip: VirtualIp) -> Result<(Self, String), NetError> {
        let interfaces = discover_local_interfaces()?;
        let stun = p2p_sdk::direct_peer::discover_default_stun().await;
        Self::create_with(peer, self_ip, &interfaces, &stun).await
    }

    /// Join a peer's INVITE using automatic interface and STUN discovery.
    pub async fn join(
        invite: &str,
        peer: VirtualIp,
        self_ip: VirtualIp,
    ) -> Result<(Self, String), NetError> {
        let interfaces = discover_local_interfaces()?;
        let stun = p2p_sdk::direct_peer::discover_default_stun().await;
        Self::join_with(invite, peer, self_ip, &interfaces, &stun).await
    }

    /// Generate an INVITE with explicit local interfaces and STUN servers.
    pub async fn create_with(
        peer: VirtualIp,
        self_ip: VirtualIp,
        local_interfaces: &[SocketAddr],
        stun: &[SocketAddr],
    ) -> Result<(Self, String), NetError> {
        let (pending, invite) =
            begin_creator(local_interfaces, stun, unix_now()?, INVITE_VALIDITY_SECS)
                .await
                .map_err(map_direct_peer_error)?;
        let text = encode_pairing_text(&invite, self_ip);
        let pairing = Self {
            peer,
            self_ip,
            state: Some(State::AwaitingReply(pending)),
            confirmation: None,
            comparison_code: None,
        };
        Ok((pairing, text))
    }

    /// Join an INVITE with explicit local interfaces and STUN servers.
    pub async fn join_with(
        invite: &str,
        peer: VirtualIp,
        self_ip: VirtualIp,
        local_interfaces: &[SocketAddr],
        stun: &[SocketAddr],
    ) -> Result<(Self, String), NetError> {
        let sdk_invite = decode_for_peer(invite, self_ip, peer)?;
        let (ready, reply) = begin_joiner(&sdk_invite, local_interfaces, stun, unix_now()?)
            .await
            .map_err(map_direct_peer_error)?;
        let text = encode_pairing_text(&reply, self_ip);
        let mut pairing = Self {
            peer,
            self_ip,
            state: Some(State::ReadyJoiner(ready)),
            confirmation: None,
            comparison_code: None,
        };
        pairing.finish_ready()?;
        Ok((pairing, text))
    }

    /// Consume the peer's REPLY on the creating side.
    pub fn submit_reply(&mut self, reply: &str) -> Result<(), NetError> {
        let state = self.state.take().ok_or_else(not_ready)?;
        match state {
            State::AwaitingReply(pending) => {
                let sdk_reply = match decode_for_peer(reply, self.self_ip, self.peer) {
                    Ok(sdk_reply) => sdk_reply,
                    Err(err) => {
                        // Keep the pending creator so a corrected text can be
                        // submitted without restarting the whole flow.
                        self.state = Some(State::AwaitingReply(pending));
                        return Err(err.into());
                    }
                };
                let ready = pending
                    .receive_reply_now(&sdk_reply)
                    .map_err(map_direct_peer_error)?;
                self.state = Some(State::ReadyCreator(ready));
                self.finish_ready()
            }
            other => {
                self.state = Some(other);
                Err(not_ready())
            }
        }
    }

    /// Six-digit comparison code, available once both sides are ready.
    pub fn comparison_code(&self) -> Option<&str> {
        self.comparison_code.as_deref()
    }

    /// Confirm the comparison code this side is displaying.
    ///
    /// The human check happens in the CLI (`--confirm`); this method only
    /// records the decision so [`Pairing::connect`] may proceed.
    pub fn confirm(&mut self) -> Result<(), NetError> {
        let (Some(confirmation), Some(code)) =
            (self.confirmation.as_mut(), self.comparison_code.as_deref())
        else {
            return Err(not_ready());
        };
        confirmation
            .confirm(code)
            .map_err(|_| NetError::Pairing(PairingError::CodeMismatch))
    }

    /// Establish the authenticated transport after the comparison code is
    /// confirmed.
    pub async fn connect(
        self,
        tuning: TransportTuning,
    ) -> Result<Arc<ConnectedTransportPeer>, NetError> {
        let Pairing {
            state,
            confirmation,
            ..
        } = self;
        let state = state.ok_or_else(not_ready)?;
        let confirmation = confirmation.ok_or_else(not_ready)?;
        let ready = with_ready!(state, |ready| ready
            .connect_transport_now_with_tuning(&confirmation, tuning)
            .await);
        Ok(Arc::new(ready.map_err(map_direct_peer_error)?))
    }

    fn finish_ready(&mut self) -> Result<(), NetError> {
        let state = self.state.as_ref().ok_or_else(not_ready)?;
        let (code, confirmation) = with_ready!(state, |ready| {
            (
                ready.comparison_code(),
                ready.confirmation().map_err(map_direct_peer_error)?,
            )
        });
        self.comparison_code = Some(code);
        self.confirmation = Some(confirmation);
        Ok(())
    }
}

/// Map an SDK pairing/connection failure onto the stable `net-core` model.
fn map_direct_peer_error(error: DirectPeerError) -> NetError {
    match error {
        DirectPeerError::Confirmation => PairingError::CodeMismatch.into(),
        DirectPeerError::ManualSignal => {
            PairingError::InvalidText("invalid SDK pairing text".into()).into()
        }
        DirectPeerError::NoDirectPath => TransportError::NoDirectPath.into(),
        _ => TransportError::LinkClosed.into(),
    }
}

fn not_ready() -> NetError {
    PairingError::InvalidText("pairing is not ready".into()).into()
}

fn unix_now() -> Result<u64, NetError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| NetError::Internal("system clock is before the Unix epoch".into()))
}

/// Enumerate usable local interfaces for the production pairing path.
///
/// The SDK caps active interfaces at `MAX_ACTIVE_INTERFACES` and prefers an
/// IPv6/IPv4 mix, so results are interleaved before truncation.
fn discover_local_interfaces() -> Result<Vec<SocketAddr>, NetError> {
    use p2p_sdk::multi_interface::MAX_ACTIVE_INTERFACES;

    let addresses = p2p_sdk::local_network::local_addresses()
        .map_err(|err| NetError::Internal(format!("local interface discovery failed: {err}")))?;
    let mut v6 = Vec::new();
    let mut v4 = Vec::new();
    for address in addresses {
        if address.is_ipv6() {
            v6.push(address);
        } else {
            v4.push(address);
        }
    }
    let mut v6 = v6.into_iter();
    let mut v4 = v4.into_iter();
    let mut selected = Vec::new();
    while selected.len() < MAX_ACTIVE_INTERFACES {
        let mut progress = false;
        if let Some(ip) = v6.next() {
            selected.push(SocketAddr::new(ip, 0));
            progress = true;
        }
        if selected.len() < MAX_ACTIVE_INTERFACES {
            if let Some(ip) = v4.next() {
                selected.push(SocketAddr::new(ip, 0));
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(addr: &str) -> VirtualIp {
        addr.parse().expect("valid test virtual ip")
    }

    #[test]
    fn envelope_roundtrips() {
        let self_ip = ip("10.77.0.1");
        let text = encode_pairing_text("INVITE-raw-text", self_ip);
        assert!(text.starts_with(PAIRING_ENVELOPE_PREFIX));
        let (sdk, decoded_ip) = decode_pairing_text(&text).expect("valid envelope");
        assert_eq!(sdk, "INVITE-raw-text");
        assert_eq!(decoded_ip, self_ip);
    }

    #[test]
    fn envelope_json_shape_is_stable() {
        let text = encode_pairing_text("sdk-text", ip("10.77.0.2"));
        let payload = text
            .strip_prefix(PAIRING_ENVELOPE_PREFIX)
            .expect("prefix present");
        let bytes = STANDARD.decode(payload).expect("valid base64");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("valid json");
        assert_eq!(
            value,
            serde_json::json!({"sdk": "sdk-text", "ip": "10.77.0.2"})
        );
    }

    #[test]
    fn missing_prefix_is_invalid_text() {
        let err = decode_pairing_text("not-a-p2pnet-envelope").unwrap_err();
        assert!(matches!(err, PairingError::InvalidText(_)), "{err:?}");
    }

    #[test]
    fn bad_base64_is_invalid_text() {
        let err = decode_pairing_text("p2pnet1:not base64!!").unwrap_err();
        assert!(matches!(err, PairingError::InvalidText(_)), "{err:?}");
    }

    #[test]
    fn bad_json_is_invalid_text() {
        let text = format!("{PAIRING_ENVELOPE_PREFIX}{}", STANDARD.encode(b"not json"));
        let err = decode_pairing_text(&text).unwrap_err();
        assert!(matches!(err, PairingError::InvalidText(_)), "{err:?}");
    }

    #[test]
    fn invalid_virtual_ip_is_invalid_text() {
        let json = br#"{"sdk":"x","ip":"not-an-ip"}"#;
        let text = format!("{PAIRING_ENVELOPE_PREFIX}{}", STANDARD.encode(json));
        let err = decode_pairing_text(&text).unwrap_err();
        assert!(matches!(err, PairingError::InvalidText(_)), "{err:?}");
    }

    #[test]
    fn peer_using_our_ip_is_a_conflict() {
        let self_ip = ip("10.77.0.1");
        let text = encode_pairing_text("sdk", self_ip);
        let err = decode_for_peer(&text, self_ip, ip("10.77.0.2")).unwrap_err();
        assert!(matches!(err, PairingError::Conflict(found) if found == self_ip));
    }

    #[test]
    fn peer_ip_mismatch_is_reported() {
        let text = encode_pairing_text("sdk", ip("10.77.0.9"));
        let err = decode_for_peer(&text, ip("10.77.0.1"), ip("10.77.0.2")).unwrap_err();
        assert!(matches!(
            err,
            PairingError::PeerMismatch { expected, actual }
                if expected == ip("10.77.0.2") && actual == ip("10.77.0.9")
        ));
    }

    #[test]
    fn matching_peer_returns_the_raw_sdk_text() {
        let self_ip = ip("10.77.0.1");
        let peer = ip("10.77.0.2");
        let text = encode_pairing_text("sdk-text", peer);
        assert_eq!(decode_for_peer(&text, self_ip, peer).unwrap(), "sdk-text");
    }

    #[test]
    fn direct_peer_errors_map_to_stable_categories() {
        assert_eq!(
            map_direct_peer_error(DirectPeerError::NoDirectPath),
            NetError::Transport(TransportError::NoDirectPath)
        );
        assert_eq!(
            map_direct_peer_error(DirectPeerError::Confirmation),
            NetError::Pairing(PairingError::CodeMismatch)
        );
        assert!(matches!(
            map_direct_peer_error(DirectPeerError::ManualSignal),
            NetError::Pairing(PairingError::InvalidText(_))
        ));
        // Any other SDK failure is a closed link, never a fabricated
        // `NoDirectPath` (SPEC §6.5).
        assert_eq!(
            map_direct_peer_error(DirectPeerError::IceCheck),
            NetError::Transport(TransportError::LinkClosed)
        );
    }
}
