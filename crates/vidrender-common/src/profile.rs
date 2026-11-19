//! Opt-in per-stage profiling. Set `VIDRENDER_PROFILE=1` to print a timing
//! summary at the end of a render. Off by default: zero cost when disabled
//! beyond one environment lookup per timer creation.
//!
//! Timers accumulate into a thread-local map (the capture loop is single-
//! threaded by design). `Timer` is RAII: it records elapsed time on drop.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;

thread_local! {
    static ACC: RefCell<HashMap<&'static str, (u64, u128)>> = RefCell::new(HashMap::new());
}

/// Whether profiling is enabled for this process.
pub fn enabled() -> bool {
    std::env::var_os("VIDRENDER_PROFILE")
        .map(|v| v == "1")
        .unwrap_or(false)
}

/// RAII timer: records elapsed milliseconds under `key` when dropped.
#[must_use]
pub struct Timer(&'static str, Option<Instant>);

impl Timer {
    pub fn new(key: &'static str) -> Self {
        let start = if enabled() { Some(Instant::now()) } else { None };
        Self(key, start)
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(start) = self.1 {
            let ms = start.elapsed().as_millis();
            ACC.with(|acc| {
                let mut acc = acc.borrow_mut();
                let entry = acc.entry(self.0).or_insert((0, 0));
                entry.0 += 1;
                entry.1 += ms;
            });
        }
    }
}

/// Print the accumulated timing summary, sorted by total time descending.
pub fn report() {
    if !enabled() {
        return;
    }
    ACC.with(|acc| {
        eprintln!("=== vidrender profile (VIDRENDER_PROFILE=1) ===");
        let mut rows: Vec<(&'static str, u64, u128)> = acc
            .borrow()
            .iter()
            .map(|(k, (n, t))| (*k, *n, *t))
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.2));
        if rows.is_empty() {
            eprintln!("  (no timers recorded)");
        }
        for (key, count, total) in rows {
            let per_call = total as f64 / count.max(1) as f64;
            eprintln!(
                "  {key:<18} {count:>6} calls  {total:>9} ms total  {per_call:>8.3} ms/call"
            );
        }
        eprintln!("=============================================");
    });
}
