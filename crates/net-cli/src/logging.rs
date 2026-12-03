//! `tracing` subscriber setup for the CLI (SPEC §10.2).
//!
//! Logs are structured events (`peer`, `session_generation`, `event`,
//! `category`, `duration_ms`). The formatter runs every rendered line through
//! [`net_core::redact::Redaction`], so IPv4 literals and ports are hidden by
//! default and shown with `--verbose`; pairing text and packet contents are
//! never logged at all. It also drops the one known-benign `ERROR` that
//! `quinn` emits when the SDK's UDP demultiplexer shuts down normally
//! (ticket 048).

use std::fmt;

use net_core::redact::Redaction;
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::format::{Format, Full, Writer};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;

/// Install the global subscriber. Default level is `info`; `--verbose` lowers
/// it to `debug` and lets addresses and ports through.
pub fn init(verbose: bool) {
    install_panic_hook();
    let inner = Format::default().with_target(false).with_thread_ids(false);
    let event_format = RedactingFormat {
        inner,
        redaction: Redaction::new(verbose),
    };
    let level = if verbose {
        LevelFilter::DEBUG
    } else {
        LevelFilter::INFO
    };
    let _ = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .event_format(event_format)
        .try_init();
}

/// Log panics through the tracing subscriber before the default hook runs.
///
/// Caught panics are also reported by `net-core`'s task guard; this hook
/// covers panics on threads that are not guarded (SPEC §10.5).
fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(
            event = "panic",
            category = "internal",
            panic = %info,
            "thread panicked"
        );
        default(info);
    }));
}

struct RedactingFormat {
    inner: Format<Full>,
    redaction: Redaction,
}

/// The SDK's QUIC adapter reports a normal UDP demultiplexer teardown as
/// `io::Error(BrokenPipe)`; `quinn` renders that as `I/O error: ...` at ERROR.
///
/// Only this exact known-benign line is dropped. Real TUN/transport errors keep
/// their level, and the same text at WARN/INFO/DEBUG is left alone (ticket 048).
const UDP_DEMUX_SHUTDOWN: &str = "I/O error: UDP demultiplexer shut down";

fn should_suppress(level: Level, rendered: &str) -> bool {
    if level != Level::ERROR {
        return false;
    }
    // Match the message exactly, not as a substring: a real error such as
    // "TUN read failed: I/O error: UDP demultiplexer shut down" must keep its
    // ERROR level. Only the level marker (optionally preceded by a tracing
    // timestamp) may appear before the known message.
    let Some(prefix) = rendered.trim_end().strip_suffix(UDP_DEMUX_SHUTDOWN) else {
        return false;
    };
    only_level_prefix(prefix)
}

/// Whether `prefix` holds nothing but the `ERROR` level marker and optional
/// tracing metadata (a timestamp), with no other message text.
fn only_level_prefix(prefix: &str) -> bool {
    let prefix = prefix.trim_end();
    if prefix == "ERROR" {
        return true;
    }
    let Some(before) = prefix.strip_suffix(" ERROR") else {
        return false;
    };
    // tracing's default `Full` format writes an RFC 3339-like timestamp before
    // the level when a timer is installed. Accept only that shape so other
    // message words cannot smuggle the known text in.
    !before.is_empty()
        && before
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '-' | ':' | '.' | 'T' | 'Z' | '+'))
}

impl<S, N> FormatEvent<S, N> for RedactingFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let mut buffer = String::new();
        {
            let inner_writer = Writer::new(&mut buffer);
            self.inner.format_event(ctx, inner_writer, event)?;
        }
        if should_suppress(*event.metadata().level(), &buffer) {
            return Ok(());
        }
        write!(writer, "{}", self.redaction.text(&buffer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_formatter_redacts_rendered_lines_by_default() {
        let redaction = Redaction::new(false);
        let rendered = format!("{}", redaction.text("peer=203.0.113.9:443 event=connected"));
        assert!(!rendered.contains("203.0.113.9"), "{rendered}");
        assert!(!rendered.contains("443"), "{rendered}");
    }

    #[test]
    fn the_formatter_keeps_lines_in_verbose_mode() {
        let redaction = Redaction::new(true);
        let line = "peer=203.0.113.9:443 event=connected";
        assert_eq!(redaction.text(line).to_string(), line);
    }

    #[test]
    fn the_formatter_drops_the_known_udp_demux_shutdown_error() {
        // quinn logs the SDK adapter's normal teardown at ERROR; the engine
        // still shuts down cleanly, so the line must not look like a failure.
        assert!(should_suppress(
            Level::ERROR,
            "ERROR I/O error: UDP demultiplexer shut down"
        ));
    }

    #[test]
    fn the_formatter_keeps_real_errors_that_embed_the_demux_text() {
        // Only the bare known message may be dropped; a real error whose text
        // merely ends with (or contains) it must keep its ERROR level.
        let cases = [
            "ERROR TUN read failed: I/O error: UDP demultiplexer shut down",
            "ERROR I/O error: UDP demultiplexer shut down (retrying)",
            "ERROR failed to stop the transport: I/O error: UDP demultiplexer shut down",
            "ERROR I/O error: UDP demultiplexer shut down while flushing",
        ];
        for line in cases {
            assert!(!should_suppress(Level::ERROR, line), "must keep: {line}");
        }
        // tracing may prepend a timestamp before the level; the exact known
        // message is still suppressed in that shape.
        assert!(should_suppress(
            Level::ERROR,
            "2026-12-03T05:49:44.123456Z ERROR I/O error: UDP demultiplexer shut down"
        ));
    }

    #[test]
    fn the_formatter_keeps_real_tun_and_transport_errors() {
        let cases = [
            (Level::ERROR, "ERROR I/O error: connection reset by peer"),
            (Level::ERROR, "ERROR TUN I/O error: no such device"),
            (Level::ERROR, "ERROR transport error: link closed"),
            (Level::WARN, "WARN I/O error: UDP demultiplexer shut down"),
            (Level::INFO, "INFO I/O error: UDP demultiplexer shut down"),
            (Level::ERROR, "ERROR I/O error: UDP send failed"),
        ];
        for (level, line) in cases {
            assert!(!should_suppress(level, line), "must keep: {line}");
        }
    }
}
