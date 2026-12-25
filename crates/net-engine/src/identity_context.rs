//! Engine-side member-identity context resolution (tickets 18/42/43).
//!
//! The Windows engine runs on the GUI's chosen data directory. When that
//! directory contains an unambiguous active version-2 network identity under
//! `networks/`, the engine wires that network's [`MemberDirectory`] into
//! [`net_core::embedded::EngineOptions`] so the actor's directory sync,
//! membership policy and assisted coordination operate on the same stable
//! network id as the GUI.
//!
//! The local SDK device fingerprint is not exposed by `p2p-sdk` as a persisted
//! value: the SDK generates a fresh self-signed TLS identity per pairing
//! (`direct_peer::identity()`), so there is no stable certificate SHA-256 to
//! supply as `self_member_id` today. The engine therefore supplies the
//! directory only; the actor resolves the device identity from the directory
//! entry bound to its configured virtual address when one exists.
//!
//! Legacy v0.1 paths (and data directories without a network identity) keep
//! the address-only behavior: no directory is wired and nothing is created or
//! modified.

use std::path::Path;

use net_core::member_identity::MemberDirectory;
use net_core::network_identity::NetworkStore;
use tracing::{info, warn};

/// Resolve the active network's member directory for `data_dir`, if any.
///
/// With zero network identities the legacy address-only behavior is kept.
/// With multiple identities the active-network selection (ticket 16) is not
/// available yet, so choosing one arbitrarily would be wrong: the context is
/// left disabled and a warning is logged. A corrupt/unreadable identity store
/// is likewise logged and leaves the context disabled instead of guessing.
pub fn resolve_member_directory(data_dir: &Path) -> Option<MemberDirectory> {
    let store = NetworkStore::new(data_dir);
    let networks = match store.list() {
        Ok(networks) => networks,
        Err(error) => {
            warn!(
                event = "identity_context_unavailable",
                category = "engine",
                error = %error,
                "network identity store is unreadable; member directory context disabled"
            );
            return None;
        }
    };
    let network = match networks.as_slice() {
        [] => return None,
        [only] => only,
        many => {
            warn!(
                event = "identity_context_ambiguous",
                category = "engine",
                count = many.len(),
                "multiple network identities exist; active-network selection is not wired yet"
            );
            return None;
        }
    };
    match MemberDirectory::new(data_dir, network.id()) {
        Ok(directory) => {
            info!(
                event = "identity_context_enabled",
                category = "engine",
                network_id = network.id(),
                network_name = network.name(),
                "member directory identity context wired for the active network"
            );
            Some(directory)
        }
        Err(error) => {
            warn!(
                event = "identity_context_unavailable",
                category = "engine",
                error = %error,
                "could not build the member directory for the active network"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-engine-identity-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    #[test]
    fn no_network_identity_keeps_the_legacy_address_only_context() {
        let dir = temp_dir("none");
        assert!(resolve_member_directory(&dir).is_none());
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn one_network_identity_wires_the_network_member_directory() {
        let dir = temp_dir("one");
        let network = NetworkStore::new(&dir).create().expect("create network");
        let directory = resolve_member_directory(&dir).expect("directory context");
        assert_eq!(directory.network_id(), network.id());
        assert_eq!(directory.data_dir(), dir.as_path());
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn multiple_or_corrupt_identities_disable_the_context_without_failing() {
        let dir = temp_dir("many");
        let store = NetworkStore::new(&dir);
        let first = store.create().expect("first");
        store.create().expect("second");
        assert!(
            resolve_member_directory(&dir).is_none(),
            "ambiguous active network must not pick one arbitrarily"
        );
        // A corrupt record also fails closed into no context.
        let path = dir.join("networks").join(format!("{}.json", first.id()));
        fs::write(&path, b"not json").expect("corrupt record");
        assert!(resolve_member_directory(&dir).is_none());
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
