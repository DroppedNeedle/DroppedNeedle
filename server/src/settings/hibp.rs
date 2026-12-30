//! Non-blocking local HIBP hash-list file verification.
//!
//! Pure filesystem check used by `POST /api/v3/settings/security/verify-hibp`
//! inside `spawn_blocking`. Opens non-blocking without acquiring a controlling
//! terminal, verifies the opened descriptor is a regular file (`fstat`), and
//! reads at most 128 bytes so FIFOs, device nodes, directories, and giant
//! single-line files fail immediately without hanging or exhausting memory.

use std::io::Read as _;

use super::verify::ProbeVerdict;

const MAX_HEADER_BYTES: u64 = 128;
const OPEN_FAILED: &str = "The configured HIBP file could not be opened.";

/// Check a submitted HIBP hash-list path: it must open as a regular file,
/// contain a valid `40-hex-SHA1:count` first line within the first 128 bytes,
/// and never echo the submitted path or file contents in errors.
pub fn check_hibp_file(path: &str) -> ProbeVerdict {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return ProbeVerdict::failed("No path provided.");
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let Ok(file) = opts.open(trimmed) else {
        return ProbeVerdict::failed(OPEN_FAILED);
    };
    let Ok(meta) = file.metadata() else {
        return ProbeVerdict::failed(OPEN_FAILED);
    };
    if !meta.is_file() {
        return ProbeVerdict::failed(OPEN_FAILED);
    }
    let mut buf = Vec::with_capacity(MAX_HEADER_BYTES as usize);
    if file.take(MAX_HEADER_BYTES).read_to_end(&mut buf).is_err() {
        return ProbeVerdict::failed(OPEN_FAILED);
    }
    if buf.is_empty() {
        return ProbeVerdict::failed("File is empty.");
    }
    let first = buf
        .split(|&b| b == b'\n' || b == b'\r')
        .next()
        .unwrap_or(&[]);
    let valid_first = std::str::from_utf8(first)
        .ok()
        .and_then(|line| line.trim().split_once(':'))
        .is_some_and(|(hash, count)| {
            hash.len() == 40
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && !count.is_empty()
                && count.bytes().all(|b| b.is_ascii_digit())
        });
    if !valid_first {
        return ProbeVerdict::failed(
            "File does not look like a HIBP SHA-1 hash list (expected HASH:COUNT lines).",
        );
    }
    ProbeVerdict::ok(format!(
        "File looks valid. Size: {}.",
        format_bytes(meta.len())
    ))
}

/// Human byte size, v2's `_fmt_size` units.
fn format_bytes(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if size < 1024.0 {
            return format!("{size:.1} {unit}");
        }
        size /= 1024.0;
    }
    format!("{size:.1} TB")
}
