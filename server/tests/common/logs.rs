//! Log capture for tests that assert on what the server logs.

use std::sync::{Arc, LazyLock, Mutex};

use tracing::level_filters::LevelFilter;
use tracing::subscriber::NoSubscriber;
use tracing::{Dispatch, Subscriber};

/// The dispatch of a capture, registered beside one that stays for the rest
/// of the process. With only the capture registered, a log call site first
/// hit on another test's thread is cached as never enabled, and the capture
/// misses its lines.
fn capture(subscriber: impl Subscriber + Send + Sync + 'static) -> Dispatch {
    static SILENT: LazyLock<Dispatch> = LazyLock::new(|| Dispatch::new(NoSubscriber::default()));
    LazyLock::force(&SILENT);
    Dispatch::new(subscriber)
}

/// Runs `run` and returns its value with the log lines this thread wrote
/// during it.
pub fn capture_logs<T>(run: impl FnOnce() -> T) -> (T, String) {
    let text = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer({
            let text = text.clone();
            move || LogWriter(text.clone())
        })
        .with_max_level(LevelFilter::TRACE)
        .finish();
    let value = tracing::dispatcher::with_default(&capture(subscriber), run);
    let text = String::from_utf8(text.lock().unwrap().clone()).unwrap();
    (value, text)
}

/// A dispatch that keeps the warnings and errors logged under it, and the
/// text they make. For a task run with
/// [`tracing::instrument::WithSubscriber::with_subscriber`], so a failure
/// can say what the task logged.
pub fn warnings() -> (Dispatch, Arc<Mutex<Vec<u8>>>) {
    let text = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer({
            let text = text.clone();
            move || LogWriter(text.clone())
        })
        .with_ansi(false)
        .with_max_level(LevelFilter::WARN)
        .finish();
    (capture(subscriber), text)
}

/// Shared byte buffer collected by [`capture_guard`].
pub type LogBuffer = Arc<Mutex<Vec<u8>>>;

/// Install a per-thread TRACE subscriber that appends formatted lines to the
/// returned buffer until the guard drops.
pub fn capture_guard() -> (LogBuffer, tracing::subscriber::DefaultGuard) {
    let buffer = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer({
            let buffer = buffer.clone();
            move || LogWriter(buffer.clone())
        })
        .with_max_level(LevelFilter::TRACE)
        .finish();
    (
        buffer,
        tracing::dispatcher::set_default(&capture(subscriber)),
    )
}

/// Read everything captured in `buffer` as UTF-8 text.
pub fn read_captured(buffer: &LogBuffer) -> String {
    String::from_utf8_lossy(&buffer.lock().expect("log buffer")).into_owned()
}

/// Adapter turning a function pointer into an `std::io::Write` for tracing
/// subscribers that filter lines into custom storage.
pub struct FnWriter(pub fn(&[u8]));

impl std::io::Write for FnWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (self.0)(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
