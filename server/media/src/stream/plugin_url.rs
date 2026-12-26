//! Byte plumbing for `streaming_source` plugins that answer with a URL,
//! and the temp-file spool that plugin URL and media server transcodes
//! share.
//!
//! A direct play is proxied by range through [`super::ranged`]. A
//! transcode spools the bytes into a temp file first, because ffmpeg only
//! ever reads local files; the file lives as long as the transcode body
//! and is removed when it ends.

use std::path::{Path, PathBuf};

use futures_util::StreamExt as _;

use super::engine::{ChunkStream, SpanOpener};
use super::ranged;
use droppedneedle_plugins::capabilities::stream::{PROXY_MAX_BYTES, open_url, proxy_chunks};

/// The audio format a plugin URL carries: the URL path's extension, else
/// the content type hint, else empty.
pub fn url_format(url: &reqwest::Url, content_type: &str) -> String {
    let suffix = Path::new(url.path())
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_lowercase)
        .filter(|ext| !ext.is_empty());
    if let Some(suffix) = suffix {
        return suffix;
    }
    let media = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let known = match media.as_str() {
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/ogg" | "audio/opus" => "opus",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/mp4" => "mp4",
        "audio/aac" => "aac",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_owned();
    }
    media
        .strip_prefix("audio/")
        .map(|rest| rest.split('+').next().unwrap_or_default().trim().to_owned())
        .unwrap_or_default()
}

/// Span opener over a sized plugin URL; every range request re-checks
/// each redirect hop, like the first open.
pub fn spans(
    client: reqwest::Client,
    url: reqwest::Url,
    first: reqwest::Response,
    initial: ranged::InitialSpan,
) -> SpanOpener {
    ranged::spans(
        first,
        initial,
        |response| proxy_chunks(response).boxed(),
        Box::new(move |range| {
            Box::pin(async move {
                open_url(&client, url, Some(&range))
                    .await
                    .map_err(|error| error.to_string())
            })
        }),
    )
}

/// Name prefix of spool files, so a startup sweep finds ones a crash left.
const SPOOL_PREFIX: &str = "droppedneedle-plugin-stream-";

/// Temp disk all transcode spools may hold at once.
pub const SPOOL_BUDGET_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Bytes currently held by live spools.
static SPOOLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Remove spool files a previous run left behind (a crash or kill skips
/// the drop that would have removed them). Called once at startup.
pub fn sweep_stale_spools(dir: &Path) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(dir = %dir.display(), %error, "could not list the temp folder for old plugin stream files");
            return;
        }
    };
    for entry in entries.flatten() {
        let stale = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(SPOOL_PREFIX))
            && entry.file_type().is_ok_and(|kind| kind.is_file());
        if stale && let Err(error) = std::fs::remove_file(entry.path()) {
            tracing::warn!(path = %entry.path().display(), %error, "could not remove an old plugin stream file");
        }
    }
}

/// A plugin URL or media server stream copied to a local temp file for
/// ffmpeg, readable by the server's user only. Dropping it (the transcode
/// ended, or the client went away mid-copy or mid-play) removes the file
/// and frees its share of [`SPOOL_BUDGET_BYTES`].
pub struct Spool {
    path: PathBuf,
    held: u64,
}

impl Spool {
    /// Copy the whole body into a new file in `dir` named with `format` as
    /// its extension. Fails once the body passes [`PROXY_MAX_BYTES`] or all
    /// spools together would pass [`SPOOL_BUDGET_BYTES`].
    pub async fn fill(mut chunks: ChunkStream, format: &str, dir: &Path) -> std::io::Result<Self> {
        let extension = if !format.is_empty()
            && format.len() <= 8
            && format.chars().all(|c| c.is_ascii_alphanumeric())
        {
            format
        } else {
            "bin"
        };
        let mut spool = Self {
            path: dir.join(format!(
                "{SPOOL_PREFIX}{}.{extension}",
                uuid::Uuid::new_v4().simple()
            )),
            held: 0,
        };
        let target = spool.path.clone();
        let mut file = tokio::task::spawn_blocking(move || create_private(&target))
            .await
            .map_err(std::io::Error::other)??;
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            if spool.held + chunk.len() as u64 > PROXY_MAX_BYTES {
                return Err(std::io::Error::other("the stream is over 500 MiB"));
            }
            spool.reserve(chunk.len() as u64)?;
            file = tokio::task::spawn_blocking(move || {
                use std::io::Write as _;
                file.write_all(&chunk).map(|()| file)
            })
            .await
            .map_err(std::io::Error::other)??;
        }
        Ok(spool)
    }

    /// Count `bytes` more against the shared budget.
    fn reserve(&mut self, bytes: u64) -> std::io::Result<()> {
        use std::sync::atomic::Ordering;
        let total = SPOOLED.fetch_add(bytes, Ordering::SeqCst) + bytes;
        self.held += bytes;
        if total > SPOOL_BUDGET_BYTES {
            return Err(std::io::Error::other(
                "transcodes are using all of their temp disk space",
            ));
        }
        Ok(())
    }

    /// The spooled file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Create a new file only the server's user can read and write.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

impl Drop for Spool {
    fn drop(&mut self) {
        SPOOLED.fetch_sub(self.held, std::sync::atomic::Ordering::SeqCst);
        let path = std::mem::take(&mut self.path);
        if path.as_os_str().is_empty() {
            return;
        }
        let unlink = move || {
            if let Err(error) = std::fs::remove_file(&path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %path.display(), %error, "could not remove a stream spool file");
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(unlink);
            }
            Err(_) => unlink(),
        }
    }
}

/// True when an upstream's declared size is one the proxy will carry.
pub fn within_cap(len: u64) -> bool {
    len > 0 && len <= PROXY_MAX_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[tokio::test]
    async fn spool_drop_inside_tokio_frees_budget_immediately_and_unlinks_async() {
        let dir = droppedneedle_kernel::test_support::ScratchDir::new("spool-drop-async")
            .expect("scratch dir");
        let before = SPOOLED.load(Ordering::SeqCst);
        let chunks: ChunkStream =
            futures_util::stream::once(async { Ok::<_, std::io::Error>(b"hello-spool".to_vec()) })
                .boxed();
        let spool = Spool::fill(chunks, "flac", dir.path())
            .await
            .expect("spool fills");
        let path = spool.path().to_path_buf();
        assert!(path.is_file());
        assert_eq!(SPOOLED.load(Ordering::SeqCst), before + 11);

        drop(spool);
        assert_eq!(
            SPOOLED.load(Ordering::SeqCst),
            before,
            "SPOOLED byte budget must decrement synchronously in Drop"
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while path.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("offloaded spawn_blocking unlinks spool file");
    }

    #[test]
    fn spool_drop_outside_tokio_unlinks_synchronously() {
        let dir = droppedneedle_kernel::test_support::ScratchDir::new("spool-drop-sync")
            .expect("scratch dir");
        let path = dir.path().join("plugin-stream-sync-test.flac");
        std::fs::write(&path, b"abc").expect("write");
        let before = SPOOLED.fetch_add(3, Ordering::SeqCst);
        let spool = Spool {
            path: path.clone(),
            held: 3,
        };
        drop(spool);
        assert_eq!(SPOOLED.load(Ordering::SeqCst), before);
        assert!(!path.exists(), "sync fallback unlinks spool outside Tokio");
    }
}
