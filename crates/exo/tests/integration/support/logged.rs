//! What Exo's own crates log while the tests run, kept for a test to read.
//!
//! The tests of one program share a logger, so every test's lines are kept together, from the
//! first [`keep`] on. A test looks for words only it uses.

use std::sync::{Mutex, Once, PoisonError};

/// Keeps every line Exo's crates log, at any level, with its level and target.
struct Kept(Mutex<Vec<String>>);

impl log::Log for Kept {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        // `exo`, `exo_ai`, `exo_editor` and the rest, and the app's own `Exo`.
        let target = metadata.target();
        target.starts_with("exo") || target.starts_with("Exo")
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let line = format!("{} {} {}", record.level(), record.target(), record.args());
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(line);
        }
    }

    fn flush(&self) {}
}

static KEPT: Kept = Kept(Mutex::new(Vec::new()));

/// Starts keeping what is logged, at every level. Nothing else in the tests sets a logger.
pub fn keep() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        log::set_logger(&KEPT).expect("no other logger is set");
        log::set_max_level(log::LevelFilter::Trace);
    });
}

/// Every line kept so far.
pub fn lines() -> Vec<String> {
    KEPT.0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}
