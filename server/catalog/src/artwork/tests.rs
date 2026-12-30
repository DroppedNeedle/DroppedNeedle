use super::cache::sha256_hex;
use super::*;
use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
use droppedneedle_kernel::test_support::{ManualClock, ScratchDir};
use droppedneedle_providers::ProviderError;
use droppedneedle_providers::coverart::ArtworkBytes;

struct NoopRemoteCovers;
impl RemoteCovers for NoopRemoteCovers {
    fn front<'a>(
        &'a self,
        _entity: EntityKind,
        _mbid: &'a str,
        _size: DownloadSize,
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<ArtworkBytes>, ProviderError>> {
        Box::pin(async { Ok(None) })
    }
}

struct NoopArtistImages;
impl ArtistImageSource for NoopArtistImages {
    fn candidates<'a>(
        &'a self,
        _artist_mbid: &'a str,
        _priority: RequestPriority,
    ) -> BoxFuture<'a, ArtistImageCandidates> {
        Box::pin(async { ArtistImageCandidates::default() })
    }

    fn fill<'a>(&'a self, _artist_mbid: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
}

#[tokio::test]
async fn known_missing_release_group_cover_checks_shared_caa_miss_key() {
    const RG: &str = "b1392450-e666-3926-a536-22c65f834433";
    let dir = ScratchDir::new("artwork-known-missing").expect("scratch");
    let clock = Arc::new(ManualClock::at(1_000_000));
    let cache = ArtworkCache::new(dir.path().join("covers"), 1024 * 1024, clock);
    // Simulate a Size1200 404: writes Size1200 miss and shared caa_miss_key, not Size500.
    cache
        .put_miss(
            &caa_key(EntityKind::ReleaseGroup, RG, DownloadSize::Size1200),
            600,
        )
        .await;
    cache
        .put_miss(&caa_miss_key(EntityKind::ReleaseGroup, RG), 600)
        .await;

    assert!(
        KnownMissing::from_cache(&cache).release_group_cover(RG),
        "shared caa_miss_key must report release-group cover known missing"
    );

    // If an AudioDB cover stands in, release_group_cover must report false.
    cache
        .put(
            Some(&audiodb_cover_key(RG)),
            b"thumb".to_vec(),
            "image/jpeg",
        )
        .await;
    assert!(
        !KnownMissing::from_cache(&cache).release_group_cover(RG),
        "held AudioDB fallback must prevent known_missing"
    );

    // If Size500 is held (without AudioDB), release_group_cover must also report false.
    cache.forget_keys(&[audiodb_cover_key(RG)]).await;
    cache
        .put(
            Some(&caa_key(
                EntityKind::ReleaseGroup,
                RG,
                DownloadSize::Size500,
            )),
            b"cover".to_vec(),
            "image/jpeg",
        )
        .await;
    assert!(
        !KnownMissing::from_cache(&cache).release_group_cover(RG),
        "held Size500 cover must prevent known_missing"
    );
}

#[tokio::test]
async fn embedded_art_rendition_key_stays_warm_across_non_art_file_changes() {
    let dir = ScratchDir::new("artwork-embedded-hash-key").expect("scratch");
    let music_root = dir.path().join("music");
    std::fs::create_dir_all(&music_root).unwrap();
    let track = music_root.join("01.flac");
    let fixture = format!(
        "{}/../tests/fixtures/library/management_full.flac",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::copy(&fixture, &track).expect("copy flac fixture");

    let clock = Arc::new(ManualClock::at(1_000_000));
    let cache = ArtworkCache::new(dir.path().join("covers"), 8 * 1024 * 1024, clock);
    let db = Db::scratch("artwork-embedded-hash-key").expect("db");
    let crypto = Crypto::from_key_bytes(&[3u8; 32]).expect("crypto");
    let settings = ConfigStore::scratch(&dir.path().join("cfg"), crypto).expect("cfg");
    let service = ArtworkService::new(
        cache,
        LocalArtwork::new(db, dir.path().join("manual-covers")),
        Arc::new(NoopRemoteCovers),
        settings.live(),
        Arc::new(droppedneedle_providers::Providers::closed().images),
        Arc::new(NoopArtistImages),
    );

    let art = LocalArt {
        album_id: "alb-1".to_owned(),
        source: "embedded".to_owned(),
        path: track.clone(),
        root: Some(music_root.clone()),
        content_hash: Some("deadbeef01234567".to_owned()),
        version: 1,
        stand_in_track: None,
    };
    let first = service
        .serve_local(&art, Some("250"))
        .await
        .expect("first embedded render");

    // Mutate the file's size and contents (simulating non-art tag rewrite)
    // while keeping the embedded art content_hash unchanged: if the cache
    // keys on file stat, it will miss and fail to decode the dummy bytes.
    std::fs::write(&track, b"not-audio-but-file-still-exists").unwrap();
    let second = service
        .serve_local(&art, Some("250"))
        .await
        .expect("embedded art must hit cached rendition by content_hash without re-reading audio");
    assert_eq!(first.bytes, second.bytes);
    assert_eq!(first.hash, second.hash);
}

#[tokio::test]
async fn playlist_mosaic_caches_by_ordered_hashes_and_rejects_under_four_covers() {
    let dir = ScratchDir::new("artwork-playlist-mosaic-ordered").expect("scratch");
    let clock = Arc::new(ManualClock::at(1_000_000));
    let cache = ArtworkCache::new(dir.path().join("covers"), 8 * 1024 * 1024, clock);
    let db = Db::scratch("artwork-playlist-mosaic-ordered").expect("db");
    let crypto = Crypto::from_key_bytes(&[4u8; 32]).expect("crypto");
    let settings = ConfigStore::scratch(&dir.path().join("cfg"), crypto).expect("cfg");
    let service = ArtworkService::new(
        cache,
        LocalArtwork::new(db, dir.path().join("manual-covers")),
        Arc::new(NoopRemoteCovers),
        settings.live(),
        Arc::new(droppedneedle_providers::Providers::closed().images),
        Arc::new(NoopArtistImages),
    );

    let solid_jpeg = |rgb: [u8; 3]| -> (Vec<u8>, String) {
        let img = image::RgbImage::from_pixel(64, 64, image::Rgb(rgb));
        let mut out = Vec::new();
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
        img.write_with_encoder(encoder).expect("encode jpeg");
        (out, "image/jpeg".to_owned())
    };

    let a = solid_jpeg([220, 20, 20]);
    let b = solid_jpeg([20, 220, 20]);
    let c = solid_jpeg([20, 20, 220]);
    let d = solid_jpeg([220, 220, 20]);

    // Fewer than 4 covers returns None.
    assert!(
        service
            .playlist_mosaic(vec![a.clone(), b.clone(), c.clone()], 64)
            .await
            .is_none()
    );

    let (ha, hb, hc, hd) = (
        sha256_hex(&a.0),
        sha256_hex(&b.0),
        sha256_hex(&c.0),
        sha256_hex(&d.0),
    );
    let key_abcd = format!("playlist-mosaic:{RENDITION_VERSION}:64:{ha}:{hb}:{hc}:{hd}");
    let key_bacd = format!("playlist-mosaic:{RENDITION_VERSION}:64:{hb}:{ha}:{hc}:{hd}");
    assert_ne!(key_abcd, key_bacd);

    let (bytes_abcd, ct_abcd) = service
        .playlist_mosaic(vec![a.clone(), b.clone(), c.clone(), d.clone()], 64)
        .await
        .expect("4-cover mosaic builds");
    assert_eq!(ct_abcd, "image/jpeg");
    assert!(
        matches!(
            service.cache().key(&key_abcd).await,
            Some(KeyEntry::Hit { .. })
        ),
        "ordered mosaic must populate disk cache under ordered key"
    );

    // Second call with identical order hits cache and returns identical bytes.
    let (cached_abcd, _) = service
        .playlist_mosaic(vec![a.clone(), b.clone(), c.clone(), d.clone()], 64)
        .await
        .expect("cached mosaic");
    assert_eq!(cached_abcd, bytes_abcd);

    // Swapping tiles [A, B] -> [B, A] must NOT alias the cached key and must
    // render distinct output bytes.
    let (bytes_bacd, ct_bacd) = service
        .playlist_mosaic(vec![b, a, c, d], 64)
        .await
        .expect("reordered mosaic builds");
    assert_eq!(ct_bacd, "image/jpeg");
    assert!(
        matches!(
            service.cache().key(&key_bacd).await,
            Some(KeyEntry::Hit { .. })
        ),
        "reordered mosaic must store under its own ordered cache key"
    );
    assert_ne!(
        bytes_bacd, bytes_abcd,
        "reordered covers must produce distinct mosaic output bytes"
    );
}
