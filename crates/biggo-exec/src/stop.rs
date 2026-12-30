//! Stopping work that is going on, as somebody at the prompt does with Ctrl-C.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::{Error, Result};

static ASKED: AtomicBool = AtomicBool::new(false);

/// Asks the queries of this process, and the program that they belong to, to stop. They do so
/// with an error, at the next place where they look. Returns whether they were asked before.
pub fn stop() -> bool {
    ASKED.swap(true, Relaxed)
}

/// Whether what is running has been asked to stop.
pub fn stopped() -> bool {
    ASKED.load(Relaxed)
}

/// Lets what comes next run.
pub fn go_on() {
    ASKED.store(false, Relaxed);
}

/// An error if the query is to stop. An operator that may take long asks now and then.
pub(crate) fn check() -> Result<()> {
    match stopped() {
        true => Err(Error("stopped".into())),
        false => Ok(()),
    }
}
