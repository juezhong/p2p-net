//! Config-stage short join credential and receipt (ticket 030, SPEC §8.1/§9.7).
//!
//! The config stage has no authenticated connection yet, so it must not carry
//! the long SDK INVITE. The inviter hands out a short credential
//! (`p2pjoin1:<base64url>`) that only names the fixed `10.77.0.0/24` members by
//! their last octet plus an 8-byte nonce; the joiner returns a short receipt
//! (`p2pack1:<base64url>`) that echoes the nonce. Neither text contains SDK
//! pairing material, certificates, candidates or expiry, and neither is ever
//! written to disk.
//!
//! The reservation state machine (offered/acknowledged/broadcast/persistence)
//! is ticket 033; this module only builds and parses the credential/receipt
//! that the `reserve` command will emit and consume.

use std::io::Read;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::address;
use crate::config::VirtualIp;
use crate::error::CredentialError;

/// Prefix of every config-stage join credential.
pub const JOIN_CREDENTIAL_PREFIX: &str = "p2pjoin1:";
/// Prefix of every config-stage join receipt.
pub const JOIN_RECEIPT_PREFIX: &str = "p2pack1:";
/// Credential/receipt format version emitted by this build.
pub const CREDENTIAL_VERSION: u8 = 1;
/// v0.1 only knows the fixed `10.77.0.0/24` network, identified as `0`.
pub const CREDENTIAL_NET: u8 = 0;
/// Length of every nonce in bytes.
///
/// Re-exported from [`crate::address`] so the credential, reservation store and
/// control message share one definition.
pub use crate::address::NONCE_LEN;
/// Maximum roster size carried by a credential.
///
/// The roster is the inviter's address book *including* the inviter and the
/// newly assigned joiner, so it can hold one more address than the configured
/// peer limit (which excludes self): `MAX_PEERS + 1`.
pub const MAX_ROSTER: usize = crate::config::MAX_PEERS + 1;

const CREDENTIAL_HEADER_LEN: usize = 5; // version, net, inviter, assigned, roster_len
const RECEIPT_PAYLOAD_LEN: usize = 3 + NONCE_LEN + NONCE_LEN;

/// An 8-byte random nonce.
///
/// Serializes as an unpadded base64url string, which is the
/// `nonce = "..."` shape in `reservations.toml`. The `AddressReservation`
/// control message keeps its existing JSON byte-array shape via
/// [`nonce_array`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JoinNonce([u8; NONCE_LEN]);

impl JoinNonce {
    /// Wrap fixed bytes (tests and callers that already hold a nonce).
    pub fn from_bytes(bytes: [u8; NONCE_LEN]) -> Self {
        Self(bytes)
    }

    /// Draw a fresh nonce from the OS.
    ///
    /// `/dev/urandom` is used instead of pulling in a new dependency for the
    /// only random value in the config stage.
    pub fn generate() -> Result<Self, CredentialError> {
        let mut bytes = [0u8; NONCE_LEN];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(&mut bytes))
            .map_err(|error| CredentialError::Random(error.to_string()))?;
        Ok(Self(bytes))
    }

    /// The nonce bytes.
    pub fn as_bytes(&self) -> [u8; NONCE_LEN] {
        self.0
    }
}

impl std::fmt::Debug for JoinNonce {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Keep logs from dumping the raw nonce as if it were a secret.
        formatter.write_str("JoinNonce(<8 bytes>)")
    }
}

impl From<[u8; NONCE_LEN]> for JoinNonce {
    fn from(bytes: [u8; NONCE_LEN]) -> Self {
        Self(bytes)
    }
}

impl Serialize for JoinNonce {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(self.0))
    }
}

impl<'de> Deserialize<'de> for JoinNonce {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = URL_SAFE_NO_PAD
            .decode(text)
            .map_err(serde::de::Error::custom)?;
        let bytes: [u8; NONCE_LEN] = bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("nonce must be 8 bytes"))?;
        Ok(Self(bytes))
    }
}

/// Serde helper preserving the control message's existing array wire shape
/// (`[u8; 8]`) while the in-memory field is a [`JoinNonce`].
pub(crate) mod nonce_array {
    use super::*;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(nonce: &JoinNonce, serializer: S) -> Result<S::Ok, S::Error> {
        nonce.as_bytes().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<JoinNonce, D::Error> {
        let bytes = <[u8; NONCE_LEN]>::deserialize(deserializer)?;
        Ok(JoinNonce::from_bytes(bytes))
    }
}

/// A validated config-stage join credential.
///
/// Fields are private so a credential that exists always satisfies
/// [`JoinCredential::validate`]; read them through the accessors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinCredential {
    net: u8,
    inviter: VirtualIp,
    assigned: VirtualIp,
    roster: Vec<VirtualIp>,
    nonce: JoinNonce,
}

impl JoinCredential {
    /// Build and validate a credential.
    pub fn new(
        inviter: VirtualIp,
        assigned: VirtualIp,
        roster: Vec<VirtualIp>,
        nonce: JoinNonce,
    ) -> Result<Self, CredentialError> {
        let credential = Self {
            net: CREDENTIAL_NET,
            inviter,
            assigned,
            roster,
            nonce,
        };
        credential.validate()?;
        Ok(credential)
    }

    /// Build a credential with a fresh random nonce.
    pub fn generate(
        inviter: VirtualIp,
        assigned: VirtualIp,
        roster: Vec<VirtualIp>,
    ) -> Result<Self, CredentialError> {
        Self::new(inviter, assigned, roster, JoinNonce::generate()?)
    }

    /// Network identifier; v0.1 always emits [`CREDENTIAL_NET`].
    pub fn net(&self) -> u8 {
        self.net
    }

    /// The inviter's virtual IP.
    pub fn inviter(&self) -> VirtualIp {
        self.inviter
    }

    /// The address assigned to the joiner.
    pub fn assigned(&self) -> VirtualIp {
        self.assigned
    }

    /// The inviter's address book (always contains the inviter and `assigned`).
    pub fn roster(&self) -> &[VirtualIp] {
        &self.roster
    }

    /// The nonce the joiner must echo in its receipt.
    pub fn nonce(&self) -> JoinNonce {
        self.nonce
    }

    /// Whether the base64url text starts with the credential prefix.
    ///
    /// Only used by tests: production parses with [`JoinCredential::decode`].
    #[cfg(test)]
    fn looks_like_credential(text: &str) -> bool {
        text.trim().starts_with(JOIN_CREDENTIAL_PREFIX)
    }

    /// Encode as `p2pjoin1:<base64url>`.
    pub fn encode(&self) -> String {
        debug_assert!(self.validate().is_ok(), "credential must stay valid");
        let mut payload = Vec::with_capacity(CREDENTIAL_HEADER_LEN + self.roster.len() + NONCE_LEN);
        payload.push(CREDENTIAL_VERSION);
        payload.push(self.net);
        payload.push(address::last_octet(self.inviter).expect("validated inviter"));
        payload.push(address::last_octet(self.assigned).expect("validated assigned"));
        payload.push(self.roster.len() as u8);
        for member in &self.roster {
            payload.push(address::last_octet(*member).expect("validated roster entry"));
        }
        payload.extend_from_slice(&self.nonce.as_bytes());
        encode_text(JOIN_CREDENTIAL_PREFIX, &payload)
    }

    /// Decode and validate `p2pjoin1:<base64url>`.
    pub fn decode(text: &str) -> Result<Self, CredentialError> {
        let payload = decode_text(text, JOIN_CREDENTIAL_PREFIX)?;
        if payload.len() < CREDENTIAL_HEADER_LEN + 1 + NONCE_LEN {
            return Err(CredentialError::Malformed);
        }
        let version = payload[0];
        if version != CREDENTIAL_VERSION {
            return Err(CredentialError::UnsupportedVersion(version));
        }
        let net = payload[1];
        if net != CREDENTIAL_NET {
            return Err(CredentialError::UnsupportedNet(net));
        }
        let inviter =
            address::from_last_octet(payload[2]).ok_or(CredentialError::InvalidAddress)?;
        let assigned =
            address::from_last_octet(payload[3]).ok_or(CredentialError::InvalidAddress)?;
        let roster_len = payload[4] as usize;
        if !(1..=MAX_ROSTER).contains(&roster_len) {
            return Err(CredentialError::InvalidRoster(
                "roster must contain 1..=9 entries",
            ));
        }
        let expected = CREDENTIAL_HEADER_LEN + roster_len + NONCE_LEN;
        if payload.len() != expected {
            return Err(CredentialError::Malformed);
        }
        let roster_start = CREDENTIAL_HEADER_LEN;
        let mut roster = Vec::with_capacity(roster_len);
        for byte in &payload[roster_start..roster_start + roster_len] {
            roster.push(address::from_last_octet(*byte).ok_or(CredentialError::InvalidAddress)?);
        }
        let nonce_start = roster_start + roster_len;
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(&payload[nonce_start..nonce_start + NONCE_LEN]);
        Self::new(inviter, assigned, roster, JoinNonce::from_bytes(nonce))
    }

    /// Build the receipt the joiner returns to the inviter.
    pub fn receipt(&self, joiner_nonce: JoinNonce) -> JoinReceipt {
        JoinReceipt {
            inviter: self.inviter,
            assigned: self.assigned,
            nonce: self.nonce,
            joiner_nonce,
        }
    }

    /// Validate every rule from ticket 030.
    pub fn validate(&self) -> Result<(), CredentialError> {
        if self.net != CREDENTIAL_NET {
            return Err(CredentialError::UnsupportedNet(self.net));
        }
        if !address::is_host_address(self.inviter)
            || !address::is_joinable_address(self.assigned)
            || self.assigned == self.inviter
        {
            return Err(CredentialError::InvalidAddress);
        }
        if self.roster.is_empty() {
            return Err(CredentialError::InvalidRoster(
                "roster must contain 1..=9 entries",
            ));
        }
        address::validate_roster(&self.roster, self.inviter, self.assigned, MAX_ROSTER)
            .map_err(roster_error)
    }
}

/// A validated config-stage join receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinReceipt {
    inviter: VirtualIp,
    assigned: VirtualIp,
    nonce: JoinNonce,
    joiner_nonce: JoinNonce,
}

impl JoinReceipt {
    /// Build and validate a receipt.
    pub fn new(
        inviter: VirtualIp,
        assigned: VirtualIp,
        nonce: JoinNonce,
        joiner_nonce: JoinNonce,
    ) -> Result<Self, CredentialError> {
        let receipt = Self {
            inviter,
            assigned,
            nonce,
            joiner_nonce,
        };
        receipt.validate()?;
        Ok(receipt)
    }

    /// The inviter's virtual IP echoed from the credential.
    pub fn inviter(&self) -> VirtualIp {
        self.inviter
    }

    /// The assigned address echoed from the credential.
    pub fn assigned(&self) -> VirtualIp {
        self.assigned
    }

    /// The credential nonce echoed back by the joiner.
    pub fn nonce(&self) -> JoinNonce {
        self.nonce
    }

    /// The joiner's own nonce (evidence that it generated this receipt).
    pub fn joiner_nonce(&self) -> JoinNonce {
        self.joiner_nonce
    }

    /// Whether the base64url text starts with the receipt prefix.
    ///
    /// Only used by tests: production parses with [`JoinReceipt::decode`].
    #[cfg(test)]
    fn looks_like_receipt(text: &str) -> bool {
        text.trim().starts_with(JOIN_RECEIPT_PREFIX)
    }

    /// Whether this receipt answers `credential` (inviter, address and nonce).
    pub fn matches(&self, credential: &JoinCredential) -> bool {
        self.inviter == credential.inviter
            && self.assigned == credential.assigned
            && self.nonce == credential.nonce
    }

    /// Encode as `p2pack1:<base64url>`.
    pub fn encode(&self) -> String {
        debug_assert!(self.validate().is_ok(), "receipt must stay valid");
        let mut payload = Vec::with_capacity(RECEIPT_PAYLOAD_LEN);
        payload.push(CREDENTIAL_VERSION);
        payload.push(address::last_octet(self.inviter).expect("validated inviter"));
        payload.push(address::last_octet(self.assigned).expect("validated assigned"));
        payload.extend_from_slice(&self.nonce.as_bytes());
        payload.extend_from_slice(&self.joiner_nonce.as_bytes());
        encode_text(JOIN_RECEIPT_PREFIX, &payload)
    }

    /// Decode and validate `p2pack1:<base64url>`.
    pub fn decode(text: &str) -> Result<Self, CredentialError> {
        let payload = decode_text(text, JOIN_RECEIPT_PREFIX)?;
        if payload.len() != RECEIPT_PAYLOAD_LEN {
            return Err(CredentialError::Malformed);
        }
        let version = payload[0];
        if version != CREDENTIAL_VERSION {
            return Err(CredentialError::UnsupportedVersion(version));
        }
        let inviter =
            address::from_last_octet(payload[1]).ok_or(CredentialError::InvalidAddress)?;
        let assigned =
            address::from_last_octet(payload[2]).ok_or(CredentialError::InvalidAddress)?;
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(&payload[3..3 + NONCE_LEN]);
        let mut joiner_nonce = [0u8; NONCE_LEN];
        joiner_nonce.copy_from_slice(&payload[3 + NONCE_LEN..]);
        Self::new(
            inviter,
            assigned,
            JoinNonce::from_bytes(nonce),
            JoinNonce::from_bytes(joiner_nonce),
        )
    }

    /// Validate every rule from ticket 030.
    pub fn validate(&self) -> Result<(), CredentialError> {
        if !address::is_host_address(self.inviter)
            || !address::is_joinable_address(self.assigned)
            || self.assigned == self.inviter
        {
            return Err(CredentialError::InvalidAddress);
        }
        Ok(())
    }
}

fn encode_text(prefix: &str, payload: &[u8]) -> String {
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(payload))
}

fn decode_text(text: &str, prefix: &str) -> Result<Vec<u8>, CredentialError> {
    let body = text
        .trim()
        .strip_prefix(prefix)
        .ok_or(CredentialError::Malformed)?;
    // Accept both the emitted unpadded form and a padded copy pasted by hand.
    URL_SAFE_NO_PAD
        .decode(body.trim_end_matches('='))
        .map_err(|_| CredentialError::Malformed)
}

fn roster_error(error: address::RosterError) -> CredentialError {
    match error {
        address::RosterError::TooMany { .. } => {
            CredentialError::InvalidRoster("roster must contain 1..=9 entries")
        }
        address::RosterError::Duplicate(_) => {
            CredentialError::InvalidRoster("roster contains a duplicate address")
        }
        address::RosterError::OutsideNetwork(_) => CredentialError::InvalidAddress,
        address::RosterError::MissingInviter => {
            CredentialError::InvalidRoster("roster does not include the inviter")
        }
        address::RosterError::MissingAssigned => {
            CredentialError::InvalidRoster("roster does not include the assigned address")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

    fn nonce(byte: u8) -> JoinNonce {
        JoinNonce::from_bytes([byte; NONCE_LEN])
    }

    fn credential() -> JoinCredential {
        JoinCredential::new(
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            vec![ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.3")],
            nonce(7),
        )
        .expect("valid credential")
    }

    #[test]
    fn credential_roundtrips() {
        let credential = credential();
        let text = credential.encode();
        assert!(text.starts_with(JOIN_CREDENTIAL_PREFIX), "{text}");
        assert!(
            !text.contains('+') && !text.contains('/') && !text.contains('='),
            "must be base64url without padding: {text}"
        );
        assert!(text.len() < 80, "credential must stay short: {text}");

        let decoded = JoinCredential::decode(&text).expect("decode");

        assert_eq!(decoded, credential);
        assert_eq!(decoded.inviter(), ip("10.77.0.1"));
        assert_eq!(decoded.assigned(), ip("10.77.0.3"));
        assert_eq!(
            decoded.roster(),
            &[ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.3")]
        );
        assert_eq!(decoded.nonce(), nonce(7));
        assert_eq!(decoded.net(), CREDENTIAL_NET);
    }

    #[test]
    fn generated_nonces_are_eight_bytes_and_fresh() {
        let first = JoinNonce::generate().expect("random");
        let second = JoinNonce::generate().expect("random");
        assert_eq!(first.as_bytes().len(), NONCE_LEN);
        assert_ne!(first, second, "two OS nonces must not be identical");
    }

    #[test]
    fn receipt_roundtrips_and_matches_its_credential() {
        let credential = credential();
        let receipt = credential.receipt(nonce(9));
        let text = receipt.encode();
        assert!(text.starts_with(JOIN_RECEIPT_PREFIX), "{text}");
        assert!(text.len() < 80, "receipt must stay short: {text}");

        let decoded = JoinReceipt::decode(&text).expect("decode");
        assert_eq!(decoded, receipt);
        assert_eq!(decoded.inviter(), ip("10.77.0.1"));
        assert_eq!(decoded.assigned(), ip("10.77.0.3"));
        assert_eq!(decoded.nonce(), nonce(7));
        assert_eq!(decoded.joiner_nonce(), nonce(9));
        assert!(decoded.matches(&credential));
    }

    #[test]
    fn receipt_mismatch_is_detected() {
        let credential = credential();
        let wrong_nonce =
            JoinReceipt::new(ip("10.77.0.1"), ip("10.77.0.3"), nonce(8), nonce(9)).expect("valid");
        assert!(!wrong_nonce.matches(&credential));

        let wrong_address =
            JoinReceipt::new(ip("10.77.0.1"), ip("10.77.0.4"), nonce(7), nonce(9)).expect("valid");
        assert!(!wrong_address.matches(&credential));
    }

    #[test]
    fn wrong_prefix_and_bad_base64_are_rejected() {
        for text in [
            "p2pjoin1:not base64!!",
            "p2pjoin1:",
            "p2pack1:AAAA",
            "p2pnet1:AAAA",
            "10.77.0.3",
        ] {
            assert!(
                matches!(
                    JoinCredential::decode(text),
                    Err(CredentialError::Malformed)
                ),
                "{text:?}"
            );
        }
        assert!(matches!(
            JoinReceipt::decode("p2pack1:not base64!!"),
            Err(CredentialError::Malformed)
        ));
        assert!(JoinCredential::looks_like_credential("p2pjoin1:x"));
        assert!(!JoinCredential::looks_like_credential("p2pnet1:x"));
        assert!(JoinReceipt::looks_like_receipt("p2pack1:x"));
    }

    fn raw_credential(
        net: u8,
        inviter: u8,
        assigned: u8,
        roster: &[u8],
        nonce_bytes: &[u8],
    ) -> String {
        let mut payload = vec![
            CREDENTIAL_VERSION,
            net,
            inviter,
            assigned,
            roster.len() as u8,
        ];
        payload.extend_from_slice(roster);
        payload.extend_from_slice(nonce_bytes);
        format!(
            "{JOIN_CREDENTIAL_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(payload)
        )
    }

    #[test]
    fn unsupported_version_and_net_are_rejected() {
        let mut payload = vec![2u8, CREDENTIAL_NET, 1, 3, 3, 1, 2, 3];
        payload.extend_from_slice(&[0u8; NONCE_LEN]);
        let text = format!(
            "{JOIN_CREDENTIAL_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(payload)
        );
        assert_eq!(
            JoinCredential::decode(&text),
            Err(CredentialError::UnsupportedVersion(2))
        );

        let text = raw_credential(1, 1, 3, &[1, 2, 3], &[0u8; NONCE_LEN]);
        assert_eq!(
            JoinCredential::decode(&text),
            Err(CredentialError::UnsupportedNet(1))
        );
    }

    #[test]
    fn assigned_must_be_joinable_and_not_the_inviter() {
        for assigned in [0u8, 1, 255] {
            let text = raw_credential(CREDENTIAL_NET, 1, assigned, &[1, assigned], &[0u8; 8]);
            let result = JoinCredential::decode(&text);
            assert!(
                matches!(result, Err(CredentialError::InvalidAddress)),
                "assigned {assigned}: {result:?}"
            );
        }
        assert!(matches!(
            JoinCredential::new(
                ip("10.77.0.1"),
                ip("10.77.0.1"),
                vec![ip("10.77.0.1")],
                nonce(1)
            ),
            Err(CredentialError::InvalidAddress)
        ));
        assert!(matches!(
            JoinCredential::new(
                ip("10.88.0.1"),
                ip("10.77.0.3"),
                vec![ip("10.88.0.1"), ip("10.77.0.3")],
                nonce(1)
            ),
            Err(CredentialError::InvalidAddress)
        ));
    }

    #[test]
    fn roster_must_be_deduplicated_and_contain_inviter_and_assigned() {
        let duplicate = JoinCredential::new(
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            vec![ip("10.77.0.1"), ip("10.77.0.1"), ip("10.77.0.3")],
            nonce(1),
        );
        assert!(matches!(duplicate, Err(CredentialError::InvalidRoster(_))));

        let missing_inviter = JoinCredential::new(
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            vec![ip("10.77.0.2"), ip("10.77.0.3")],
            nonce(1),
        );
        assert!(matches!(
            missing_inviter,
            Err(CredentialError::InvalidRoster(_))
        ));

        let missing_assigned = JoinCredential::new(
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            vec![ip("10.77.0.1"), ip("10.77.0.2")],
            nonce(1),
        );
        assert!(matches!(
            missing_assigned,
            Err(CredentialError::InvalidRoster(_))
        ));

        let empty = JoinCredential::new(ip("10.77.0.1"), ip("10.77.0.3"), vec![], nonce(1));
        assert!(matches!(empty, Err(CredentialError::InvalidRoster(_))));

        // Inviter + seven existing peers + the new joiner = 9 addresses.
        let full: Vec<VirtualIp> = (1..=9).map(|last| ip(&format!("10.77.0.{last}"))).collect();
        let full = JoinCredential::new(ip("10.77.0.1"), ip("10.77.0.3"), full, nonce(1))
            .expect("a full address book fits the credential");
        assert_eq!(JoinCredential::decode(&full.encode()).unwrap(), full);

        let too_long: Vec<VirtualIp> = (1..=10)
            .map(|last| ip(&format!("10.77.0.{last}")))
            .collect();
        let too_long = JoinCredential::new(ip("10.77.0.1"), ip("10.77.0.3"), too_long, nonce(1));
        assert!(matches!(too_long, Err(CredentialError::InvalidRoster(_))));
    }

    #[test]
    fn truncated_or_extra_payload_bytes_are_rejected() {
        let mut payload = vec![1u8, CREDENTIAL_NET, 1, 3, 2, 1, 3];
        payload.extend_from_slice(&[0u8; NONCE_LEN - 1]);
        let truncated = format!(
            "{JOIN_CREDENTIAL_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(&payload)
        );
        assert!(matches!(
            JoinCredential::decode(&truncated),
            Err(CredentialError::Malformed) | Err(CredentialError::InvalidAddress)
        ));

        let mut payload = vec![1u8, CREDENTIAL_NET, 1, 3, 2, 1, 3];
        payload.extend_from_slice(&[0u8; NONCE_LEN + 1]);
        let extra = format!(
            "{JOIN_CREDENTIAL_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(&payload)
        );
        assert_eq!(
            JoinCredential::decode(&extra),
            Err(CredentialError::Malformed)
        );
    }

    #[test]
    fn receipt_payload_has_the_fixed_length_and_version() {
        let credential = credential();
        let text = credential.receipt(nonce(9)).encode();

        let body = text.trim_start_matches(JOIN_RECEIPT_PREFIX);
        let payload = URL_SAFE_NO_PAD.decode(body).expect("base64");
        assert_eq!(payload.len(), RECEIPT_PAYLOAD_LEN);

        let mut wrong_version = payload.clone();
        wrong_version[0] = 2;
        let wrong_version = format!(
            "{JOIN_RECEIPT_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(wrong_version)
        );
        assert_eq!(
            JoinReceipt::decode(&wrong_version),
            Err(CredentialError::UnsupportedVersion(2))
        );

        let short = format!(
            "{JOIN_RECEIPT_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(&payload[..payload.len() - 1])
        );
        assert_eq!(JoinReceipt::decode(&short), Err(CredentialError::Malformed));
    }

    #[test]
    fn errors_never_contain_the_full_text() {
        let secret = "p2pjoin1:SECRET-PAYLOAD-DO-NOT-ECHO";
        let error = JoinCredential::decode(secret).unwrap_err();
        assert!(!error.to_string().contains("SECRET"), "{error}");
        assert!(!format!("{error:?}").contains("SECRET"), "{error:?}");
    }
}
