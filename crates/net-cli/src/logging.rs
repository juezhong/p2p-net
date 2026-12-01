//! `tracing` subscriber setup for the CLI (SPEC §10.2).
//!
//! Logs are structured events (`peer`, `session_generation`, `event`,
//! `category`, `duration_ms`). The formatter runs every rendered line through
//! [`net_core::redact::Redaction`], so IPv4 literals and ports are hidden by
//! default and shown with `--verbose`; pairing text and packet contents are
//! never logged at all.

use std::fmt;

use net_core::redact::Redaction;
use tracing::{Event, Subscriber};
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
}
