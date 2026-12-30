//! Cache admin: stats and clears.
//!
//! v3 keeps two caches: provider answers (MusicBrainz, ListenBrainz,
//! Last.fm, TheAudioDB and the rest) in their own cache file, and the cover
//! image cache on disk (album covers and artist images). Discover also
//! keeps some provider facts in the database (similar artists, listener
//! counts, album lists). The stats give rows and bytes per provider, the
//! kept facts and the images on disk; a clear drops provider data, images,
//! or both. Clearing provider data also drops the kept facts and the
//! discover, home and queue pages built from it, but not the count of
//! background reads already sent. Anything cleared is fetched or built
//! again.

use std::path::Path;

use droppedneedle_kernel::db::cache::CacheError;

use super::{
    AdminDb,
    error::AdminError,
    models::{
        CacheClearBody, CacheClearResponse, CacheClearScope, CacheStatsResponse,
        ProviderSourceStats,
    },
};
use droppedneedle_catalog::artwork::cache::ArtworkCache;
use droppedneedle_catalog::discover::cache as discover_pages;
use droppedneedle_catalog::discover::facts as kept_facts;
use droppedneedle_media::stream::whole::WholeFiles;
use droppedneedle_providers::ProviderCacheStore;

/// Rows and bytes per provider, whether the cache file is working, the kept
/// facts, the images on disk and their bound, speaker audio cache usage, and
/// the size of the database and its write-ahead log.
pub async fn cache_stats(
    cache: &ProviderCacheStore,
    db: &AdminDb,
    covers: &ArtworkCache,
    speaker_audio: &WholeFiles,
) -> CacheStatsResponse {
    let (database_bytes, wal_bytes) = database_sizes(db.db.path()).await;
    let (cover_images, cover_bytes) = covers.usage().await;
    let limit = covers.limit();
    let (speaker_audio_files, speaker_audio_bytes) = speaker_audio.usage().await;
    // The count is for display: one that cannot be read shows as none.
    let kept = kept_facts::kept_rows(&db.db).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "kept facts uncounted for the cache stats");
        0
    });
    let sources: Vec<ProviderSourceStats> = cache
        .stats()
        .await
        .into_iter()
        .map(|stats| ProviderSourceStats {
            source: stats.source,
            rows: stats.rows,
            bytes: stats.bytes,
        })
        .collect();
    CacheStatsResponse {
        entries: sources.iter().map(|source| source.rows).sum(),
        sources,
        provider_data_on: cache.is_on(),
        kept_facts: kept,
        cover_images,
        cover_bytes,
        cover_limit_bytes: limit.bytes,
        cover_limit_automatic: limit.automatic,
        database_bytes,
        wal_bytes,
        speaker_audio_files,
        speaker_audio_bytes,
        speaker_audio_limit_bytes: speaker_audio.limit_bytes(),
    }
}

/// The database file's size and its `-wal` file's size. A file that cannot
/// be read counts as 0: the numbers are for display only.
async fn database_sizes(path: &Path) -> (u64, u64) {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    (file_size(path).await, file_size(Path::new(&wal)).await)
}

async fn file_size(path: &Path) -> u64 {
    tokio::fs::metadata(path)
        .await
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

/// Clear provider data, the images, or both (the default). Provider data
/// takes the kept facts and the built discover pages in `db` with it.
pub async fn clear_cache(
    cache: &ProviderCacheStore,
    db: &AdminDb,
    covers: &ArtworkCache,
    speaker_audio: &WholeFiles,
    body: &CacheClearBody,
) -> Result<CacheClearResponse, AdminError> {
    let clear_rows = || async {
        discover_pages::clear_all(&db.db)
            .await
            .map_err(|error| AdminError::internal(&error))?;
        kept_facts::clear(&db.db)
            .await
            .map_err(|error| AdminError::internal(&error))?;
        match cache.clear().await {
            Ok(cleared) => Ok(cleared),
            // An off cache holds nothing to clear.
            Err(CacheError::Off) => Ok(0),
            Err(error) => Err(AdminError::internal(&error)),
        }
    };
    let clear_covers = || covers.clear();
    let clear_speaker = || async { speaker_audio.clear().await.0 };
    let (cleared, cleared_cover_images, cleared_speaker_audio_files) = match body.scope {
        CacheClearScope::All => (
            clear_rows().await?,
            clear_covers().await,
            clear_speaker().await,
        ),
        CacheClearScope::ProviderData => (clear_rows().await?, 0, 0),
        CacheClearScope::Covers => (0, clear_covers().await, 0),
        CacheClearScope::SpeakerAudio => (0, 0, clear_speaker().await),
    };
    let remaining = cache.stats().await.iter().map(|stats| stats.rows).sum();
    let entries = if cleared == 1 {
        "1 provider answer".to_owned()
    } else {
        format!("{cleared} provider answers")
    };
    let message = match body.scope {
        CacheClearScope::Covers => format!("Cleared {cleared_cover_images} cached images"),
        CacheClearScope::ProviderData => format!("Cleared {entries}"),
        CacheClearScope::SpeakerAudio => {
            format!("Cleared {cleared_speaker_audio_files} cached speaker audio files")
        }
        CacheClearScope::All => {
            if cleared_speaker_audio_files > 0 {
                format!(
                    "Cleared {entries}, {cleared_cover_images} cached images and {cleared_speaker_audio_files} speaker audio files"
                )
            } else {
                format!("Cleared {entries} and {cleared_cover_images} cached images")
            }
        }
    };
    Ok(CacheClearResponse {
        message,
        cleared_entries: cleared,
        remaining_entries: remaining,
        cleared_cover_images,
        cleared_speaker_audio_files,
    })
}
