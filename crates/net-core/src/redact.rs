//! Log redaction shared by every p2p-net frontend (SPEC §10.2).
//!
//! Structured logs may carry peer endpoints and free-form error text. By
//! default the CLI must not print public IP addresses or ports; `--verbose`
//! shows them again. Pairing text (candidates plus temporary credentials) and
//! packet contents are never logged, in either mode.

use std::fmt;

/// Text written in place of a hidden address or port.
pub const REDACTED: &str = "<redacted>";

/// Redaction policy for one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Redaction {
    verbose: bool,
}

impl Redaction {
    /// Build a policy. `verbose` keeps addresses and ports in the output.
    pub fn new(verbose: bool) -> Self {
        Self { verbose }
    }

    /// Whether addresses and ports are shown.
    pub fn is_verbose(self) -> bool {
        self.verbose
    }

    /// Format free-form log text, hiding IPv4 literals and port numbers unless
    /// verbose. This is the formatter used by the `tracing` subscriber.
    pub fn text<'a>(&self, text: &'a str) -> Redacted<'a> {
        Redacted {
            text,
            verbose: self.verbose,
        }
    }

    /// Format a host/port endpoint.
    pub fn endpoint(&self, host: impl fmt::Display, port: u16) -> Endpoint {
        Endpoint {
            host: host.to_string(),
            port,
            verbose: self.verbose,
        }
    }

    /// Pairing text contains candidates and temporary credentials, so it is
    /// hidden even in verbose mode.
    pub fn pairing_text(&self, _text: &str) -> &'static str {
        REDACTED
    }

    pub fn log_text(&self, text: &str) -> String {
        let mut output = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            let lower = line.to_ascii_lowercase();
            let sensitive = [
                "p2pjoin1:",
                "p2pack1:",
                "p2pnet1:",
                "nonce",
                "recovery",
                "secret",
                "private_key",
                "invite=",
                "reply=",
            ]
            .iter()
            .any(|marker| lower.contains(marker))
                || line
                    .split(|ch: char| !ch.is_ascii_hexdigit())
                    .any(|run| run.len() >= 32);
            if sensitive {
                output.push_str(REDACTED);
                if line.ends_with('\n') {
                    output.push('\n');
                }
            } else {
                output.push_str(&self.text(line).to_string());
            }
        }
        output
    }
}

/// A redacted view over free-form log text.
#[derive(Debug, Clone, Copy)]
pub struct Redacted<'a> {
    text: &'a str,
    verbose: bool,
}

impl fmt::Display for Redacted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_redacted(f, self.text, self.verbose)
    }
}

/// A redacted view over a host/port endpoint.
#[derive(Debug, Clone)]
pub struct Endpoint {
    host: String,
    port: u16,
    verbose: bool,
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.verbose {
            write!(f, "{}:{}", self.host, self.port)
        } else {
            f.write_str(REDACTED)
        }
    }
}

fn write_redacted(f: &mut fmt::Formatter<'_>, text: &str, verbose: bool) -> fmt::Result {
    if verbose {
        return f.write_str(text);
    }

    let bytes = text.as_bytes();
    let mut copied = 0;
    let mut index = 0;
    while index < bytes.len() {
        if let Some(address_end) = ipv4_at(bytes, index) {
            f.write_str(&text[copied..index])?;
            f.write_str(REDACTED)?;
            index = consume_port_suffix(bytes, address_end);
            copied = index;
            continue;
        }
        if let Some((value_start, value_end)) = port_key_at(bytes, index) {
            f.write_str(&text[copied..value_start])?;
            f.write_str(REDACTED)?;
            index = value_end;
            copied = value_end;
            continue;
        }
        // Advance by one whole UTF-8 character so slicing stays on boundaries.
        let char_len = text[index..].chars().next().map_or(1, char::len_utf8);
        index += char_len;
    }
    f.write_str(&text[copied..])
}

/// Match a dotted-quad IPv4 literal starting at `start` and return its end.
///
/// The literal must be a complete token: the characters before and after it
/// may not be alphanumeric or dots, so version strings and longer numbers are
/// left alone.
fn ipv4_at(bytes: &[u8], start: usize) -> Option<usize> {
    if start > 0 {
        let previous = bytes[start - 1];
        if previous.is_ascii_alphanumeric() || previous == b'.' {
            return None;
        }
    }

    let mut index = start;
    for group in 0..4 {
        let group_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
            if index - group_start > 3 {
                return None;
            }
        }
        if index == group_start {
            return None;
        }
        let value: u32 = std::str::from_utf8(&bytes[group_start..index])
            .ok()?
            .parse()
            .ok()?;
        if value > 255 {
            return None;
        }
        if group < 3 {
            if index >= bytes.len() || bytes[index] != b'.' {
                return None;
            }
            index += 1;
        }
    }

    if index < bytes.len() && (bytes[index].is_ascii_digit() || bytes[index] == b'.') {
        return None;
    }
    Some(index)
}

/// Consume a `:<port>` suffix after an address.
fn consume_port_suffix(bytes: &[u8], index: usize) -> usize {
    if index < bytes.len() && bytes[index] == b':' {
        if let Some(end) = digit_run(bytes, index + 1) {
            return end;
        }
    }
    index
}

/// Match `port=<digits>` or `port:<digits>`, returning the digit span.
fn port_key_at(bytes: &[u8], index: usize) -> Option<(usize, usize)> {
    let rest = bytes.get(index..)?;
    if !(rest.starts_with(b"port=") || rest.starts_with(b"port:")) {
        return None;
    }
    let value_start = index + 5;
    let value_end = digit_run(bytes, value_start)?;
    Some((value_start, value_end))
}

/// Consume a 1..=5 digit number that is a complete token.
///
/// The value range is deliberately not enforced: anything shaped like a port
/// after an endpoint or `port=` must be hidden, even if malformed.
fn digit_run(bytes: &[u8], start: usize) -> Option<usize> {
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() && end - start < 5 {
        end += 1;
    }
    if end == start {
        return None;
    }
    if end < bytes.len() && bytes[end].is_ascii_digit() {
        return None;
    }
    Some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_hides_ipv4_literals_and_ports() {
        let redaction = Redaction::new(false);
        let rendered = redaction
            .text("peer=203.0.113.7:51820 port=51820 duration_ms=12")
            .to_string();
        assert!(!rendered.contains("203.0.113.7"), "rendered: {rendered}");
        assert!(!rendered.contains("51820"), "rendered: {rendered}");
        assert!(rendered.contains("duration_ms=12"), "rendered: {rendered}");
        assert!(rendered.contains(REDACTED), "rendered: {rendered}");
    }

    #[test]
    fn verbose_keeps_ipv4_literals_and_ports() {
        let redaction = Redaction::new(true);
        let rendered = redaction
            .text("peer=203.0.113.7:51820 port=51820")
            .to_string();
        assert_eq!(rendered, "peer=203.0.113.7:51820 port=51820");
    }

    #[test]
    fn endpoints_are_hidden_by_default() {
        let policy = Redaction::new(false);
        assert_eq!(policy.endpoint("198.51.100.4", 6000).to_string(), REDACTED);
        let verbose = Redaction::new(true);
        assert_eq!(
            verbose.endpoint("198.51.100.4", 6000).to_string(),
            "198.51.100.4:6000"
        );
    }

    #[test]
    fn pairing_text_is_never_shown() {
        for verbose in [false, true] {
            let redaction = Redaction::new(verbose);
            assert_eq!(redaction.pairing_text("p2pnet1:secret"), REDACTED);
        }
    }

    #[test]
    fn non_address_numbers_and_partial_quads_are_kept() {
        let redaction = Redaction::new(false);
        for text in ["version=1.2.3", "value=256.1.1.1", "retries=3"] {
            assert_eq!(redaction.text(text).to_string(), text);
        }
    }
}
