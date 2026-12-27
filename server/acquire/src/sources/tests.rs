//! Unit tests for Usenet release selection and candidate partitioning.

use std::collections::HashSet;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::usenet::{UsenetCandidates, list_usenet_releases, partition_candidates};
use crate::downloads::plan::ExpectedTrack;
use crate::downloads::quarantine::Blocklist;
use crate::downloads::source_tag::SourceTag;
use crate::reason::Reason;
use crate::target::SearchTarget;
use crate::target::reasons::TrackReason;
use crate::target::releases::order_track_releases;
use crate::usenet::indexer::{Indexer, IndexerQuery, IndexerSearch};
use crate::usenet::newznab::{IndexerResult, usenet_identity};
use crate::usenet::policy::{QualityTier, UsenetPolicy};
use droppedneedle_providers::RequestPriority;

async fn usenet_candidates(
    indexers: &[Arc<dyn Indexer>],
    policy: &UsenetPolicy,
    now: f64,
    query: &IndexerQuery<'_>,
    target: &SearchTarget,
) -> UsenetCandidates {
    let search = list_usenet_releases(
        indexers,
        policy,
        now,
        query,
        RequestPriority::BackgroundSync,
    )
    .await;
    partition_candidates(search, policy, query, target)
}

async fn pick_usenet_releases(
    indexers: &[Arc<dyn Indexer>],
    policy: &UsenetPolicy,
    now: f64,
    target: &SearchTarget,
    blocked: &Blocklist,
    tried: &HashSet<String>,
) -> Result<(Vec<IndexerResult>, Option<TrackReason>), Reason> {
    let usable = |hit: &IndexerResult| {
        let identity = usenet_identity(&hit.usenet.title, hit.usenet.size_bytes);
        !blocked.blocks(&identity) && !tried.contains(&identity)
    };
    let mut album_hits = if target.has_album() {
        usenet_candidates(indexers, policy, now, &IndexerQuery::Album(target), target).await
    } else {
        UsenetCandidates {
            allowed: Vec::new(),
            refused: Vec::new(),
            not_upgrade: Vec::new(),
            complete: true,
        }
    };
    let album_count = album_hits.allowed.len();
    let albums: Vec<IndexerResult> = std::mem::take(&mut album_hits.allowed)
        .into_iter()
        .filter(usable)
        .collect();
    if !albums.is_empty() {
        return Ok((albums, None));
    }
    let miss = |pool: &UsenetCandidates| {
        if pool.refused.iter().any(usable) {
            Reason::NothingAllowed
        } else if !pool.complete {
            Reason::SourceUnanswered
        } else if pool.not_upgrade.iter().any(usable) {
            Reason::NoBetterCopy
        } else {
            Reason::NoSource
        }
    };
    let Some(track) = target.track.as_ref() else {
        return Err(miss(&album_hits));
    };
    let track_hits = usenet_candidates(
        indexers,
        policy,
        now,
        &IndexerQuery::Track {
            artist: &track.artist,
            title: &track.title,
            duration_seconds: track.duration_seconds,
        },
        target,
    )
    .await;
    album_hits.complete &= track_hits.complete;
    album_hits.refused.extend(track_hits.refused);
    album_hits.not_upgrade.extend(track_hits.not_upgrade);
    let found: Vec<IndexerResult> = track_hits.allowed.into_iter().filter(usable).collect();
    if found.is_empty() {
        return Err(miss(&album_hits));
    }
    let found = order_track_releases(found, track);
    let reason = match (track.no_album, album_count) {
        (Some(reason), _) => reason,
        (None, 0) => TrackReason::NoAlbumRelease,
        (None, _) => TrackReason::AlbumReleasesExhausted,
    };
    Ok((found, Some(reason)))
}

use crate::edition::EditionMode;
use crate::target::TrackWant;
use crate::usenet::newznab::UsenetRelease;

struct StaticIndexer {
    album_hits: Vec<IndexerResult>,
    track_hits: Vec<IndexerResult>,
    complete: bool,
}

impl Indexer for StaticIndexer {
    fn search<'a>(
        &'a self,
        query: &'a IndexerQuery<'a>,
        _priority: RequestPriority,
    ) -> BoxFuture<'a, IndexerSearch> {
        let hits = match query {
            IndexerQuery::Album(_) => self.album_hits.clone(),
            IndexerQuery::Track { .. } => self.track_hits.clone(),
        };
        let complete = self.complete;
        Box::pin(async move { IndexerSearch { hits, complete } })
    }
}

fn hit(title: &str, category_ids: &[i32]) -> IndexerResult {
    IndexerResult {
        source: SourceTag::Usenet,
        usenet: UsenetRelease {
            indexer_id: "idx".to_owned(),
            indexer_name: "Idx".to_owned(),
            guid: title.to_owned(),
            title: title.to_owned(),
            nzb_url: "http://idx.invalid/nzb".to_owned(),
            size_bytes: 300_000_000,
            category_ids: category_ids.to_vec(),
            grabs: None,
            files: None,
            usenet_date: None,
            password: 0,
        },
    }
}

fn base_target() -> SearchTarget {
    SearchTarget {
        artist: "Portishead".to_owned(),
        album_title: "Dummy".to_owned(),
        release_group_mbid: String::new(),
        year: Some(1994),
        tracklist: Vec::new(),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    }
}

#[tokio::test]
async fn edition_markers_hard_excluded_before_album_count_and_refusals() {
    let policy = UsenetPolicy::v2_defaults();
    let blocked = Blocklist::default();
    let tried = HashSet::new();

    // Ten four-minute tracks: the album can weigh 5,529,600,000 bytes.
    let sized = |title: &str, bytes: u64| {
        let mut hit = hit(title, &[3040]);
        hit.usenet.size_bytes = bytes;
        hit
    };
    let mut timed = base_target();
    timed.tracklist = (1..=10)
        .map(|number| ExpectedTrack {
            track_number: number,
            disc_number: 1,
            duration_seconds: Some(240.0),
            recording_mbid: None,
            title: None,
            release_track_mbid: None,
            isrcs: Vec::new(),
        })
        .collect();

    // Single-track fallback records NoAlbumRelease (not AlbumReleasesExhausted)
    // when only [Discography] / [Karaoke] album releases existed. Of the
    // track's own releases the discography is larger than the album can be
    // and goes; the rest are ordered by size against the track's length.
    let track_indexer: Arc<dyn Indexer> = Arc::new(StaticIndexer {
        album_hits: vec![
            hit("Portishead - Dummy [Discography] [FLAC]", &[3040]),
            hit("Portishead - Dummy [Karaoke] [FLAC]", &[3040]),
        ],
        track_hits: vec![
            sized("Portishead - Discography [FLAC]", 9_000_000_000),
            sized("Portishead - Sour Times EP [FLAC]", 300_000_000),
            sized("Portishead - Sour Times [FLAC]", 40_000_000),
        ],
        complete: true,
    });
    let mut single_track = timed.clone();
    single_track.track = Some(TrackWant {
        artist: "Portishead".to_owned(),
        title: "Sour Times".to_owned(),
        duration_seconds: Some(251.0),
        no_album: None,
    });
    let (picked, lone_reason) = pick_usenet_releases(
        &[track_indexer],
        &policy,
        1_700_000_000.0,
        &single_track,
        &blocked,
        &tried,
    )
    .await
    .expect("falls back to single track");
    let titles: Vec<&str> = picked.iter().map(|hit| hit.usenet.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "Portishead - Sour Times [FLAC]",
            "Portishead - Sour Times EP [FLAC]",
        ]
    );
    assert_eq!(lone_reason, Some(TrackReason::NoAlbumRelease));

    // One byte over the album's bound goes and one at it stays; alone, the
    // one over leaves nothing allowed. With one length unknown there is no
    // bound and it is taken.
    let over = sized("Portishead - Dummy [WEB] [FLAC]", 5_529_600_001);
    let at = sized("Portishead - Dummy (1994) [FLAC]", 5_529_600_000);
    let mut gap = timed.clone();
    gap.tracklist[0].duration_seconds = None;
    for (listed, target, expected) in [
        (
            vec![over.clone(), at.clone()],
            &timed,
            Ok(vec![at.usenet.title]),
        ),
        (vec![over.clone()], &timed, Err(Reason::NothingAllowed)),
        (
            vec![over.clone()],
            &gap,
            Ok(vec![over.usenet.title.clone()]),
        ),
    ] {
        let indexer: Arc<dyn Indexer> = Arc::new(StaticIndexer {
            album_hits: listed,
            track_hits: Vec::new(),
            complete: true,
        });
        let picked = pick_usenet_releases(
            &[indexer],
            &policy,
            1_700_000_000.0,
            target,
            &blocked,
            &tried,
        )
        .await
        .map(|(hits, _)| hits.into_iter().map(|hit| hit.usenet.title).collect());
        assert_eq!(picked, expected);
    }

    // [Discography] [OGG] is filtered by Hard marker before refusals,
    // returning Reason::NoSource (never Reason::NothingAllowed).
    let ogg_pack: Arc<dyn Indexer> = Arc::new(StaticIndexer {
        album_hits: vec![hit("Portishead - Dummy [Discography] [OGG]", &[3000])],
        track_hits: Vec::new(),
        complete: true,
    });
    let err = pick_usenet_releases(
        &[ogg_pack],
        &policy,
        1_700_000_000.0,
        &base_target(),
        &blocked,
        &tried,
    )
    .await
    .expect_err("no eligible album release");
    assert_eq!(err, Reason::NoSource);

    // [MP3 128] on upgrade with held_tier = Some(Mp3_320) partitions into
    // not_upgrade before refusals, returning Reason::NoBetterCopy (not NothingAllowed).
    let mp3_128: Arc<dyn Indexer> = Arc::new(StaticIndexer {
        album_hits: vec![hit("Portishead - Dummy [MP3 128]", &[3010])],
        track_hits: Vec::new(),
        complete: true,
    });
    let mut upgrade = base_target();
    upgrade.is_upgrade = true;
    upgrade.held_tier = Some(QualityTier::Mp3_320);
    let err = pick_usenet_releases(
        &[mp3_128],
        &policy,
        1_700_000_000.0,
        &upgrade,
        &blocked,
        &tried,
    )
    .await
    .expect_err("not an upgrade");
    assert_eq!(err, Reason::NoBetterCopy);

    // Completeness precedence table across silent and healthy indexers.
    let mk = |hits: Vec<IndexerResult>, complete: bool| -> Arc<dyn Indexer> {
        Arc::new(StaticIndexer {
            album_hits: hits,
            track_hits: Vec::new(),
            complete,
        })
    };
    let flac = hit("Portishead - Dummy (1994) [FLAC]", &[3040]);
    let mp3_hit = hit("Portishead - Dummy [MP3 128]", &[3010]);
    let cases = [
        (
            "silent + empty",
            vec![mk(vec![], false), mk(vec![], true)],
            &timed,
            Err(Reason::SourceUnanswered),
        ),
        (
            "silent + hit",
            vec![mk(vec![], false), mk(vec![flac], true)],
            &timed,
            Ok(1),
        ),
        (
            "all empty",
            vec![mk(vec![], true)],
            &timed,
            Err(Reason::NoSource),
        ),
        ("none on", vec![], &timed, Err(Reason::NoSource)),
        (
            "silent + refused",
            vec![mk(vec![], false), mk(vec![over], true)],
            &timed,
            Err(Reason::NothingAllowed),
        ),
        (
            "silent + not an upgrade",
            vec![mk(vec![], false), mk(vec![mp3_hit], true)],
            &upgrade,
            Err(Reason::SourceUnanswered),
        ),
    ];
    for (label, indexers, target, expected) in cases {
        let got = pick_usenet_releases(
            &indexers,
            &policy,
            1_700_000_000.0,
            target,
            &blocked,
            &tried,
        )
        .await
        .map(|(hits, _)| hits.len());
        assert_eq!(got, expected, "{label}");
    }
}
