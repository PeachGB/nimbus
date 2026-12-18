//! A crate-wide lock for tests that mutate process environment variables.
//!
//! `std::env::set_var`/`remove_var` are process-wide and unsafe to race with another test reading
//! the same variable. Every test in this crate that changes or depends on ambient environment
//! variables takes this lock first; the S3 test helper also holds it while clearing `AWS_*` and
//! restoring the original values.

use std::sync::{Mutex, MutexGuard};

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Waits for exclusive access to the process environment for the duration of a test.
pub(crate) fn lock() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner())
}
