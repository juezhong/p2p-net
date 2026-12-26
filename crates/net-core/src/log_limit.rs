use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub fn bounded_record(buffer: &[u8], limit: u64) -> &[u8] {
    if buffer.len() as u64 <= limit {
        buffer
    } else {
        let marker = b"[oversized log record omitted]\n";
        &marker[..marker.len().min(limit as usize)]
    }
}

#[derive(Default)]
pub struct FailureLimiter {
    categories: Mutex<HashMap<String, Window>>,
}

struct Window {
    start: Instant,
    suppressed: u64,
    summarized: bool,
}

impl FailureLimiter {
    pub fn admit(&self, category: &str, now: Instant) -> Option<u64> {
        let mut categories = crate::util::lock(&self.categories);
        let key = if categories.len() >= 64 && !categories.contains_key(category) {
            "other"
        } else {
            category
        };
        let fresh = Window {
            start: now,
            suppressed: 0,
            summarized: false,
        };
        let Some(window) = categories.get_mut(key) else {
            categories.insert(key.to_owned(), fresh);
            return Some(0);
        };
        if now.saturating_duration_since(window.start) >= Duration::from_secs(60) {
            let skipped = window.suppressed;
            *window = fresh;
            return Some(skipped);
        }
        if !window.summarized && window.suppressed == 10 {
            window.summarized = true;
            return Some(std::mem::take(&mut window.suppressed));
        }
        window.suppressed = window.suppressed.saturating_add(1);
        None
    }
}
