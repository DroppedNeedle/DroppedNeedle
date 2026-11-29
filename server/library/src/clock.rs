//! Small time-unit conversions for the library's tables (unix seconds vs
//! unix milliseconds). Wall time comes directly from
//! [`droppedneedle_kernel::clock::Clock`].

use droppedneedle_kernel::db::time::Millis;

/// Unix seconds as unix milliseconds, for a change that stamps a
/// millisecond column with the same time as its other rows.
pub(crate) fn ms(secs: f64) -> i64 {
    (secs * 1000.0).round() as i64
}

/// One day in milliseconds. A column that keeps a whole day holds that day's
/// first millisecond.
pub(crate) const DAY_MS: i64 = 86_400_000;

/// Unix milliseconds as unix seconds, the unit the services work in.
pub(crate) fn secs(ms: i64) -> f64 {
    ms as f64 / 1000.0
}

/// A time a row read, as unix seconds.
pub(crate) fn at_secs(at: Millis) -> f64 {
    secs(at.0)
}
