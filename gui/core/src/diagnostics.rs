//! Diagnostics export (ticket 060, SPEC §18.3.4/§18.7.6).
//!
//! The package is a stored (uncompressed) ZIP built here without a third-party
//! dependency. It contains:
//!
//! * GUI and engine logs found under `<install>\logs` (already redacted by their
//!   writers; sanitized again as defence in depth);
//! * a redacted copy of `config.toml`;
//! * a redacted reservation summary that deliberately omits the nonce;
//! * OS/architecture information and an engine/peer diagnostics summary.
//!
//! INVITE/REPLY, `p2pjoin1:`/`p2pack1:`, nonce values, keys and public
//! IP/port literals never enter the archive.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use net_core::error::UiError;
use net_core::redact::Redaction;
use net_core::reservation::ReservationBook;

use crate::engine::EngineView;

/// Result of writing one diagnostics package.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ExportReport {
    /// Absolute destination path chosen by the user.
    pub path: String,
    /// Number of files in the archive.
    pub entries: usize,
    /// Archive size in bytes.
    pub bytes: u64,
}

/// Build and write one diagnostics ZIP.
pub fn export_package(
    destination: &Path,
    data_dir: Option<&Path>,
    log_dir: &Path,
    gui_version: &str,
    engine: &EngineView,
) -> Result<ExportReport, UiError> {
    let mut entries = BTreeMap::new();
    entries.insert("os.txt".to_string(), os_info_text().into_bytes());
    entries.insert(
        "diagnostics.txt".to_string(),
        diagnostics_text(data_dir, log_dir, gui_version, engine).into_bytes(),
    );
    entries.insert(
        "config.redacted.toml".to_string(),
        redacted_config(data_dir).into_bytes(),
    );
    entries.insert(
        "reservations.redacted.txt".to_string(),
        reservation_summary(data_dir).into_bytes(),
    );
    for (name, bytes) in sanitized_logs(log_dir) {
        entries.insert(name, bytes);
    }

    let archive = write_stored_zip(&entries);
    fs::write(destination, &archive).map_err(|error| {
        UiError::new(
            "diagnostics.write_failed",
            "data_dir",
            "无法写入诊断包",
            Some(format!("{}: {error}", destination.display())),
        )
    })?;
    Ok(ExportReport {
        path: destination.to_string_lossy().into_owned(),
        entries: entries.len(),
        bytes: archive.len() as u64,
    })
}

/// OS and architecture summary; version detail is best-effort and never
/// required for a successful export.
pub fn os_info_text() -> String {
    #[cfg(windows)]
    let mut text = format!(
        "os={}\narch={}\nfamily={}\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::env::consts::FAMILY
    );
    #[cfg(not(windows))]
    let text = format!(
        "os={}\narch={}\nfamily={}\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::env::consts::FAMILY
    );
    #[cfg(windows)]
    {
        for (key, name) in [
            ("OS", "windows_product"),
            ("PROCESSOR_ARCHITECTURE", "processor_architecture"),
            ("PROCESSOR_IDENTIFIER", "processor_identifier"),
        ] {
            if let Ok(value) = std::env::var(key) {
                text.push_str(&format!("{name}={}\n", sanitize_text(&value)));
            }
        }
    }
    text
}

fn diagnostics_text(
    data_dir: Option<&Path>,
    log_dir: &Path,
    gui_version: &str,
    engine: &EngineView,
) -> String {
    let mut text = String::new();
    text.push_str(&format!("gui_version={gui_version}\n"));
    text.push_str(&format!("engine_phase={}\n", engine.phase.as_str()));
    text.push_str(&format!(
        "engine_version={}\n",
        engine.engine_version.as_deref().unwrap_or("-")
    ));
    text.push_str(&format!(
        "engine_pid={}\n",
        engine
            .engine_pid
            .map(|pid| pid.to_string())
            .unwrap_or_else(|| "-".to_string())
    ));
    text.push_str(&format!(
        "instance_id={}\n",
        engine.instance_id.as_deref().unwrap_or("-")
    ));
    text.push_str(&format!(
        "event_seq={}\n",
        engine.event_seq.as_deref().unwrap_or("0")
    ));
    text.push_str(&format!(
        "exit_code={}\n",
        engine
            .exit_code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "-".to_string())
    ));
    if let Some(message) = &engine.message {
        text.push_str(&format!(
            "error_code={}\nerror_category={}\nerror_message={}\n",
            message.code,
            message.category,
            sanitize_text(&message.message_zh)
        ));
        if let Some(detail) = &message.detail {
            text.push_str(&format!("error_detail={}\n", sanitize_text(detail)));
        }
    }
    text.push_str(&format!(
        "data_dir={}\nlog_dir={}\n",
        data_dir
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| "-".to_string()),
        log_dir.to_string_lossy()
    ));
    text.push_str(&format!(
        "offline_reservations_file={}\n",
        data_dir
            .map(reservation_path)
            .filter(|path| path.exists())
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| "-".to_string())
    ));
    if let Some(status) = &engine.status {
        text.push_str(&format!(
            "peer_total={}\npeer_connected={}\ndrop_unknown_address={}\ndrop_peer_offline={}\ndrop_invalid={}\n",
            status.peer_total,
            status.peer_connected,
            status.drop_unknown_address,
            status.drop_peer_offline,
            status.drop_invalid
        ));
        for peer in &status.peers {
            text.push_str(&format!(
                "peer={} state={} rtt_ms={} sent={} received={} drop={} effective_mtu={}\n",
                peer.ip,
                peer.state,
                peer.rtt_ms
                    .map(|rtt| rtt.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                peer.sent_packets,
                peer.received_packets,
                peer.drop_total,
                peer.effective_mtu
            ));
        }
    }
    text
}

fn redacted_config(data_dir: Option<&Path>) -> String {
    let Some(data_dir) = data_dir else {
        return "config: data directory not confirmed\n".to_string();
    };
    let path = data_dir.join("config.toml");
    match fs::read_to_string(&path) {
        Ok(text) => sanitize_text(&text),
        Err(error) => format!("config: unavailable ({error})\n"),
    }
}

fn reservation_summary(data_dir: Option<&Path>) -> String {
    let Some(data_dir) = data_dir else {
        return "reservations: data directory not confirmed\n".to_string();
    };
    let path = reservation_path(data_dir);
    if !path.exists() {
        return "reservations: none\n".to_string();
    }
    match ReservationBook::load(&path) {
        Ok(book) => {
            let mut text = String::new();
            for entry in book.entries() {
                text.push_str(&format!(
                    "assigned={} inviter={} state={} owner={} epoch={} pending_broadcast={}\n",
                    entry.assigned,
                    entry.inviter,
                    entry.state.as_str(),
                    entry.owner,
                    entry.epoch,
                    entry.pending_broadcast
                ));
            }
            if text.is_empty() {
                text.push_str("reservations: none\n");
            }
            text
        }
        Err(error) => format!("reservations: unreadable ({error})\n"),
    }
}

fn sanitized_logs(log_dir: &Path) -> Vec<(String, Vec<u8>)> {
    let Ok(read_dir) = fs::read_dir(log_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    (name.starts_with("gui-") || name.starts_with("engine-"))
                        && name.contains(".log")
                })
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?.to_string();
            let text = fs::read_to_string(&path).ok()?;
            Some((format!("logs/{name}"), sanitize_text(&text).into_bytes()))
        })
        .collect()
}

/// Defence-in-depth sanitation for free-form text going into the package:
/// hide IPv4/ports, pairing texts and long hex tokens (a nonce or instance id)
/// even though the writers already redact.
pub fn sanitize_text(text: &str) -> String {
    let redacted = Redaction::new(false).text(text).to_string();
    let tokens = redact_pairing_tokens(&redacted);
    redact_long_hex(&tokens)
}

fn redact_pairing_tokens(text: &str) -> String {
    const PREFIXES: [&str; 3] = ["p2pjoin1:", "p2pack1:", "p2pnet1:"];
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let earliest = PREFIXES
            .iter()
            .filter_map(|prefix| rest.find(prefix).map(|index| (index, *prefix)))
            .min_by_key(|(index, _)| *index);
        let Some((index, prefix)) = earliest else {
            output.push_str(rest);
            return output;
        };
        output.push_str(&rest[..index]);
        let after = &rest[index + prefix.len()..];
        let end = after
            .find(|ch: char| {
                ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ']' | '}' | '\n')
            })
            .unwrap_or(after.len());
        output.push_str("<redacted>");
        rest = &after[end..];
    }
}

fn redact_long_hex(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut run = String::new();
    for ch in text.chars() {
        if ch.is_ascii_hexdigit() {
            run.push(ch);
            continue;
        }
        push_hex_run(&mut output, &run);
        run.clear();
        output.push(ch);
    }
    push_hex_run(&mut output, &run);
    output
}

fn push_hex_run(output: &mut String, run: &str) {
    if run.len() >= 32 {
        output.push_str("<redacted>");
    } else {
        output.push_str(run);
    }
}

fn reservation_path(data_dir: &Path) -> PathBuf {
    data_dir.join(crate::app::RESERVATIONS_FILE)
}

// ---------------------------------------------------------------------------
// Minimal stored ZIP writer (no compression, UTF-8 names, no ZIP64)
// ---------------------------------------------------------------------------

fn write_stored_zip(entries: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let mut archive = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = archive.len() as u32;
        let crc = crc32(data);
        let name_bytes = name.as_bytes();

        push_u32(&mut archive, 0x0403_4b50);
        push_u16(&mut archive, 20);
        push_u16(&mut archive, 0x0800); // UTF-8 names
        push_u16(&mut archive, 0); // stored
        push_u16(&mut archive, 0); // time
        push_u16(&mut archive, 0x0021); // 1980-01-01
        push_u32(&mut archive, crc);
        push_u32(&mut archive, data.len() as u32);
        push_u32(&mut archive, data.len() as u32);
        push_u16(&mut archive, name_bytes.len() as u16);
        push_u16(&mut archive, 0);
        archive.extend_from_slice(name_bytes);
        archive.extend_from_slice(data);

        push_u32(&mut central, 0x0201_4b50);
        push_u16(&mut central, 20); // made by
        push_u16(&mut central, 20); // needed
        push_u16(&mut central, 0x0800);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0x0021);
        push_u32(&mut central, crc);
        push_u32(&mut central, data.len() as u32);
        push_u32(&mut central, data.len() as u32);
        push_u16(&mut central, name_bytes.len() as u16);
        push_u16(&mut central, 0); // extra
        push_u16(&mut central, 0); // comment
        push_u16(&mut central, 0); // disk
        push_u16(&mut central, 0); // internal attrs
        push_u32(&mut central, 0); // external attrs
        push_u32(&mut central, offset);
        central.extend_from_slice(name_bytes);
    }
    let central_offset = archive.len() as u32;
    let central_size = central.len() as u32;
    archive.extend_from_slice(&central);
    push_u32(&mut archive, 0x0605_4b50);
    push_u16(&mut archive, 0);
    push_u16(&mut archive, 0);
    push_u16(&mut archive, entries.len() as u16);
    push_u16(&mut archive, entries.len() as u16);
    push_u32(&mut archive, central_size);
    push_u32(&mut archive, central_offset);
    push_u16(&mut archive, 0); // comment
    archive
}

fn push_u16(buffer: &mut Vec<u8>, value: u16) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(buffer: &mut Vec<u8>, value: u32) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

/// Standard CRC-32 (IEEE 802.3), used by the ZIP format.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EnginePhase, EngineStatusSummary};
    use crate::pairing::PeerRow;
    use net_core::credential::JoinNonce;
    use net_core::reservation::{Reservation, ReservationBook, ReservationState};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-gui-diagnostics-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn peer_row() -> PeerRow {
        PeerRow {
            ip: "10.77.0.2".into(),
            label: Some("Bob".into()),
            state: "connected".into(),
            rtt_ms: Some(7),
            sent_packets: 10,
            received_packets: 9,
            sent_bytes: 1000,
            received_bytes: 900,
            drop_total: 2,
            effective_mtu: 1160,
            last_failure: None,
            remote_left: None,
            unpersisted: false,
            actions: Vec::new(),
        }
    }

    fn engine_view() -> EngineView {
        EngineView {
            phase: EnginePhase::EngineError,
            message: Some(UiError::new(
                "engine.runtime_fatal",
                "engine",
                "引擎运行时发生致命错误",
                Some("退出码 14".into()),
            )),
            engine_pid: None,
            engine_version: Some("0.2.0".into()),
            instance_id: Some("0123456789abcdef0123456789abcdef".into()),
            event_seq: Some("12".into()),
            exit_code: Some(14),
            stop_timeout: false,
            status: Some(EngineStatusSummary {
                engine_state: "running".into(),
                peer_total: 1,
                peer_connected: 1,
                unpersisted_peers: 0,
                drop_unknown_address: 0,
                drop_peer_offline: 1,
                drop_invalid: 2,
                peers: vec![peer_row()],
                reservations: Vec::new(),
                overview: crate::pairing::SessionOverview::Connected,
            }),
        }
    }

    fn seed_reservation(data_dir: &Path) -> String {
        let mut book = ReservationBook::new();
        book.merge(Reservation::new(
            "10.77.0.1".parse().unwrap(),
            "10.77.0.2".parse().unwrap(),
            JoinNonce::from_bytes([0xab; 8]),
            ReservationState::Offered,
            true,
            1,
            1_700_000_000,
        ));
        let path = data_dir.join(crate::app::RESERVATIONS_FILE);
        book.save(&path, None).expect("save reservations");
        let text = fs::read_to_string(&path).expect("read reservations");
        let line = text
            .lines()
            .find(|line| line.trim_start().starts_with("nonce"))
            .expect("nonce line");
        line.split('"').nth(1).expect("nonce value").to_string()
    }

    /// Minimal independent reader for stored ZIP entries.
    fn read_zip(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
        let eocd = bytes
            .windows(4)
            .rposition(|window| window == [0x50, 0x4b, 0x05, 0x06])
            .expect("EOCD");
        let count = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]) as usize;
        let central_offset = u32::from_le_bytes([
            bytes[eocd + 16],
            bytes[eocd + 17],
            bytes[eocd + 18],
            bytes[eocd + 19],
        ]) as usize;
        let mut entries = BTreeMap::new();
        let mut cursor = central_offset;
        for _ in 0..count {
            assert_eq!(&bytes[cursor..cursor + 4], [0x50, 0x4b, 0x01, 0x02]);
            let method = u16::from_le_bytes([bytes[cursor + 10], bytes[cursor + 11]]);
            assert_eq!(method, 0, "stored only");
            let size = u32::from_le_bytes([
                bytes[cursor + 20],
                bytes[cursor + 21],
                bytes[cursor + 22],
                bytes[cursor + 23],
            ]) as usize;
            let name_len = u16::from_le_bytes([bytes[cursor + 28], bytes[cursor + 29]]) as usize;
            let extra_len = u16::from_le_bytes([bytes[cursor + 30], bytes[cursor + 31]]) as usize;
            let comment_len = u16::from_le_bytes([bytes[cursor + 32], bytes[cursor + 33]]) as usize;
            let local_offset = u32::from_le_bytes([
                bytes[cursor + 42],
                bytes[cursor + 43],
                bytes[cursor + 44],
                bytes[cursor + 45],
            ]) as usize;
            let name =
                String::from_utf8(bytes[cursor + 46..cursor + 46 + name_len].to_vec()).unwrap();
            let local_name_len =
                u16::from_le_bytes([bytes[local_offset + 26], bytes[local_offset + 27]]) as usize;
            let local_extra_len =
                u16::from_le_bytes([bytes[local_offset + 28], bytes[local_offset + 29]]) as usize;
            let data_start = local_offset + 30 + local_name_len + local_extra_len;
            entries.insert(name, bytes[data_start..data_start + size].to_vec());
            cursor += 46 + name_len + extra_len + comment_len;
        }
        entries
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn package_contains_redacted_evidence_and_no_one_time_texts() {
        let root = temp_dir("package");
        let data_dir = root.join("data");
        let log_dir = root.join("logs");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&log_dir).unwrap();
        fs::write(
            data_dir.join("config.toml"),
            "[network]\nname = \"home\"\nvirtual_ip = \"10.77.0.1\"\n\
             [[peers]]\nip = \"10.77.0.2\"\nlabel = \"p2pjoin1:SECRET\"\n",
        )
        .unwrap();
        let nonce = seed_reservation(&data_dir);
        fs::write(
            log_dir.join("gui-1.log"),
            "connect 203.0.113.7:443 p2pjoin1:SECRET p2pnet1:INVITE\n",
        )
        .unwrap();
        fs::write(
            log_dir.join("engine-1.log"),
            "reply p2pack1:LEAK nonce=0123456789abcdef0123456789abcdef\n",
        )
        .unwrap();
        let destination = root.join("diag.zip");

        let report = export_package(
            &destination,
            Some(&data_dir),
            &log_dir,
            "0.2.0",
            &engine_view(),
        )
        .expect("export");
        assert_eq!(report.path, destination.to_string_lossy());
        assert!(report.bytes > 0);

        let archive = fs::read(&destination).expect("read zip");
        let entries = read_zip(&archive);
        assert!(entries.contains_key("os.txt"));
        assert!(entries.contains_key("diagnostics.txt"));
        assert!(entries.contains_key("config.redacted.toml"));
        assert!(entries.contains_key("reservations.redacted.txt"));
        assert!(entries.contains_key("logs/gui-1.log"));
        assert!(entries.contains_key("logs/engine-1.log"));

        let all = entries
            .values()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in [
            "SECRET",
            "INVITE",
            "LEAK",
            "p2pjoin1:",
            "p2pack1:",
            "p2pnet1:",
            nonce.as_str(),
            "203.0.113.7",
            "51820",
        ] {
            assert!(!all.contains(forbidden), "leaked {forbidden}:\n{all}");
        }
        assert!(String::from_utf8_lossy(&entries["os.txt"]).contains("os="));
        assert!(
            String::from_utf8_lossy(&entries["reservations.redacted.txt"])
                .contains("state=offered"),
            "summary keeps the safe lifecycle state"
        );
        let diagnostics = String::from_utf8_lossy(&entries["diagnostics.txt"]);
        assert!(diagnostics.contains("exit_code=14"));
        assert!(diagnostics.contains("effective_mtu=1160"));
        assert!(diagnostics.contains("instance_id=0123456789abcdef0123456789abcdef"));

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn export_without_a_data_dir_still_writes_os_information() {
        let root = temp_dir("no-data-dir");
        let log_dir = root.join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        let destination = root.join("diag.zip");
        export_package(
            &destination,
            None,
            &log_dir,
            "0.2.0",
            &EngineView::stopped(),
        )
        .expect("export");
        let entries = read_zip(&fs::read(&destination).unwrap());
        assert!(entries.contains_key("os.txt"));
        assert!(String::from_utf8_lossy(&entries["config.redacted.toml"]).contains("not confirmed"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn write_failure_is_a_stable_ui_error() {
        let root = temp_dir("write-failure");
        let missing = root.join("missing").join("diag.zip");
        let error = export_package(&missing, None, &root, "0.2.0", &EngineView::stopped())
            .expect_err("write fails");
        assert_eq!(error.code, "diagnostics.write_failed");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sanitizer_removes_pairing_texts_and_public_endpoints() {
        let text = "peer 198.51.100.9:6000 said p2pjoin1:AAA p2pack1:BBB \
                    p2pnet1:CCC nonce=00112233445566778899aabbccddeeff";
        let cleaned = sanitize_text(text);
        assert!(cleaned.contains("<redacted>"));
        for forbidden in [
            "198.51.100.9",
            "6000",
            "p2pjoin1:",
            "p2pack1:",
            "p2pnet1:",
            "00112233445566778899aabbccddeeff",
        ] {
            assert!(
                !cleaned.contains(forbidden),
                "leaked {forbidden}: {cleaned}"
            );
        }
    }
}
