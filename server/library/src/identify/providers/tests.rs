use super::*;

/// A stored match stands in only for a scoring with recall's inputs:
/// fingerprint support or other aliases would change the score.
#[test]
fn scored_matches_are_reused_only_for_the_same_inputs() {
    let release = Release {
        id: "release-1".to_owned(),
        ..Release::default()
    };
    let local = LocalAlbum::default();
    let aliases = HashMap::from([("old".to_owned(), "new".to_owned())]);
    let matched = match_release(&local, &release, &aliases);
    let scored = keyed(
        std::slice::from_ref(&release),
        vec![matched.clone()],
        aliases.clone(),
    );
    let none = HashMap::new();
    let no_aliases = HashMap::new();
    let heard = HashMap::from([("t1".to_owned(), vec!["rec".to_owned()])]);

    assert_eq!(scored.clone().take(&release, &heard, &aliases), None);
    assert_eq!(scored.clone().take(&release, &none, &no_aliases), None);
    assert_eq!(
        scored.clone().take(&release, &none, &aliases),
        Some(matched)
    );
    // Junk symbols stand for no artist; a band's symbols do not.
    assert!(is_placeholder("????"));
    assert!(!is_placeholder("!!!"));
}

#[test]
fn distinctive_tracks_pick_first_non_generic_then_longest() {
    let track = |n: u32, title: &str| LocalTrackFacts {
        local_track_id: format!("t{n}"),
        title: title.to_owned(),
        artist_name: "Artist".to_owned(),
        track_number: n,
        disc_number: 1,
        ..LocalTrackFacts::default()
    };
    let tracks = vec![
        track(1, "Intro"),
        track(2, "Track 02"),
        track(3, "Short"),
        track(4, "The Longest Distinctive Title (Remastered)"),
        track(5, "The Longest Distinctive Title (Live)"),
        track(6, "Another Very Distinctive Track"),
    ];
    let picked = pick_distinctive_tracks(&tracks, false);
    assert_eq!(picked.len(), 2);
    assert_eq!(picked[0].0, "Short");
    assert_eq!(picked[1].0, "Another Very Distinctive Track");

    // All generic falls back to ordered non-empty tracks.
    let generic_only = vec![track(1, "Intro"), track(2, "Outro")];
    let fallback = pick_distinctive_tracks(&generic_only, false);
    assert_eq!(fallback.len(), 2);
    assert_eq!(fallback[0].0, "Intro");

    // In per_track mode, skip placeholder / VA artists before truncating.
    let mut va_track = track(1, "Very Long Compilation Track Without Real Artist");
    va_track.artist_name = "Various Artists".to_owned();
    let mut real_a = track(2, "Real Artist Track One");
    real_a.artist_name = "Artist A".to_owned();
    let mut real_b = track(3, "Real Artist Track Two");
    real_b.artist_name = "Artist B".to_owned();
    let per_track_items = [va_track, real_a, real_b];
    let per_track_picked = pick_distinctive_tracks(&per_track_items, true);
    assert_eq!(per_track_picked.len(), 2);
    assert_eq!(per_track_picked[0].0, "Real Artist Track One");
    assert_eq!(per_track_picked[1].0, "Real Artist Track Two");
}

#[test]
fn recall_query_builders_cover_identifiers_forgiving_and_filtered_group() {
    let id_q =
        super::super::sources::build_identifier_query(Some("0-12345 67890-5"), Some("CAT-001"))
            .expect("identifier query");
    assert!(id_q.contains(r#"barcode:"012345678905""#));
    assert!(id_q.contains(r#"catno:"CAT\-001""#));
    assert_eq!(
        super::super::sources::build_identifier_query(None, Some("[none]")),
        None
    );
    assert_eq!(
        super::super::sources::build_identifier_query(Some("none"), None),
        None
    );
    assert_eq!(
        super::super::sources::build_identifier_query(Some("N/A"), None),
        None
    );
    let upc_q =
        super::super::sources::build_identifier_query(Some("00602478153457"), Some("CAT-001"))
            .expect("upc query");
    assert!(
        upc_q.contains(r#"barcode:"00602478153457""#),
        "leading zeros must be preserved: {upc_q}"
    );
    assert!(upc_q.contains(r#"catno:"CAT\-001""#));

    let facts_with_upc = LocalAlbumFacts {
        local_album_id: "a-upc".to_owned(),
        title: "Album".to_owned(),
        album_artist_name: "Artist".to_owned(),
        tracks: vec![LocalTrackFacts {
            local_track_id: "t1".to_owned(),
            title: "Song".to_owned(),
            artist_name: "Artist".to_owned(),
            barcode: Some("00602478153457".to_owned()),
            catalog_number: Some("CAT-001".to_owned()),
            ..LocalTrackFacts::default()
        }],
        ..LocalAlbumFacts::default()
    };
    let local_upc = local_album(&facts_with_upc, &HashMap::new());
    let hints_upc = group_edition_hints(&local_upc, &facts_with_upc);
    assert_eq!(hints_upc.barcode.as_deref(), Some("00602478153457"));
    assert_eq!(hints_upc.catalog_number.as_deref(), Some("CAT-001"));

    let placeholder_filtered = super::super::sources::build_filtered_group_query(
        "11111111-1111-1111-1111-111111111111",
        &GroupEditionHints {
            barcode: Some("none".to_owned()),
            ..GroupEditionHints::default()
        },
    );
    assert_eq!(placeholder_filtered, None);

    let fuzzy = super::super::sources::build_forgiving_release_query(AlbumQuery {
        title: "Sunflwer",
        artist: "Post Malne",
        track_count: 10,
        various: false,
        words: false,
    })
    .expect("forgiving query");
    assert!(fuzzy.contains("release:"));
    assert!(fuzzy.contains("Sunflwer~"));
    assert!(fuzzy.contains("artist:"));
    let joined = super::super::sources::build_forgiving_release_query(AlbumQuery {
        title: "Single",
        artist: "Artist A x Artist B",
        track_count: 1,
        various: false,
        words: false,
    })
    .expect("forgiving query");
    assert_eq!(joined.matches("artist:").count(), 2, "{joined}");

    let filtered = super::super::sources::build_filtered_group_query(
        "11111111-1111-1111-1111-111111111111",
        &GroupEditionHints {
            barcode: Some("5099902987620".to_owned()),
            catalog_number: Some("EMI 001".to_owned()),
            track_count: Some(12),
            format: Some("CD".to_owned()),
            country: Some("GB".to_owned()),
            date: Some("1997".to_owned()),
        },
    )
    .expect("filtered group query");
    assert!(filtered.starts_with("rgid:11111111-1111-1111-1111-111111111111 AND ("));
    assert!(filtered.contains("tracks:12"));
    assert!(filtered.contains(r#"country:"GB""#));
}

#[tokio::test]
async fn recall_tiers_and_large_group_filter_orchestrate_correctly() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeSource {
        id_calls: AtomicUsize,
        album_calls: AtomicUsize,
        forgiving_calls: AtomicUsize,
        recording_calls: AtomicUsize,
        filtered_group_calls: AtomicUsize,
        mode: &'static str,
    }

    impl ReleaseSource for FakeSource {
        fn search<'a>(
            &'a self,
            _title: &'a str,
            _artist: &'a str,
        ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn search_by_identifiers<'a>(
            &'a self,
            _barcode: Option<&'a str>,
            _catno: Option<&'a str>,
        ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            self.id_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Vec::new()) })
        }

        fn search_album<'a>(
            &'a self,
            _query: AlbumQuery<'a>,
        ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            self.album_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Vec::new()) })
        }

        fn search_album_forgiving<'a>(
            &'a self,
            _query: AlbumQuery<'a>,
        ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            self.forgiving_calls.fetch_add(1, Ordering::SeqCst);
            let mode = self.mode;
            Box::pin(async move {
                if mode == "tier35" {
                    Ok(vec![ReleaseHit {
                        id: "rel-fuzzy".to_owned(),
                        release_group_id: "rg-fuzzy".to_owned(),
                        score: 90,
                        track_count: Some(1),
                        title: "Target Album".to_owned(),
                    }])
                } else {
                    Ok(Vec::new())
                }
            })
        }

        fn search_recording<'a>(
            &'a self,
            title: &'a str,
            _artist: &'a str,
        ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            let call = self.recording_calls.fetch_add(1, Ordering::SeqCst);
            let mode = self.mode;
            let title = title.to_owned();
            Box::pin(async move {
                if mode == "tier4_noisy" {
                    if call == 0 {
                        // 21 hits triggers second-track probe and intersection ranking.
                        let mut hits: Vec<ReleaseHit> = (0..21)
                            .map(|i| ReleaseHit {
                                id: format!("noise-{i}"),
                                release_group_id: format!("rg-noise-{i}"),
                                score: 80,
                                track_count: Some(2),
                                title: String::new(),
                            })
                            .collect();
                        hits[15].id = "shared-rel".to_owned();
                        Ok(hits)
                    } else {
                        assert_ne!(title, "Intro");
                        Ok(vec![ReleaseHit {
                            id: "shared-rel".to_owned(),
                            release_group_id: "rg-shared".to_owned(),
                            score: 95,
                            track_count: Some(2),
                            title: String::new(),
                        }])
                    }
                } else {
                    Ok(Vec::new())
                }
            })
        }

        fn search_editions<'a>(
            &'a self,
            query: &'a EditionQuery,
        ) -> futures_util::future::BoxFuture<'a, Result<EditionPage, SourceError>> {
            let offset = query.offset;
            Box::pin(async move {
                Ok(EditionPage {
                    total: 350,
                    offset: u64::from(offset),
                    items: vec![Edition {
                        release_mbid: format!("page-{offset}"),
                        release_group_mbid: "rg-huge".to_owned(),
                        title: "Huge".to_owned(),
                        artist_name: "Artist".to_owned(),
                        date: None,
                        country: None,
                        status: None,
                        media_formats: Vec::new(),
                        track_count: 1,
                        disc_count: 1,
                        barcode: None,
                        catalogue_number: None,
                        label: None,
                        packaging: None,
                        disambiguation: None,
                        score: 100,
                    }],
                })
            })
        }

        fn search_group_editions_filtered<'a>(
            &'a self,
            _group: &'a str,
            _hints: &'a GroupEditionHints,
        ) -> futures_util::future::BoxFuture<'a, Result<Vec<Edition>, SourceError>> {
            self.filtered_group_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                Ok(vec![Edition {
                    release_mbid: "filtered-hit".to_owned(),
                    release_group_mbid: "rg-huge".to_owned(),
                    title: "Huge".to_owned(),
                    artist_name: "Artist".to_owned(),
                    date: None,
                    country: Some("JP".to_owned()),
                    status: None,
                    media_formats: vec!["CD".to_owned()],
                    track_count: 1,
                    disc_count: 1,
                    barcode: Some("123456".to_owned()),
                    catalogue_number: None,
                    label: None,
                    packaging: None,
                    disambiguation: None,
                    score: 100,
                }])
            })
        }

        fn release<'a>(
            &'a self,
            _mbid: &'a str,
        ) -> futures_util::future::BoxFuture<'a, Result<Option<Release>, SourceError>> {
            Box::pin(async { Ok(None) })
        }

        fn canonical_recording<'a>(
            &'a self,
            _mbid: &'a str,
        ) -> futures_util::future::BoxFuture<'a, Result<Option<String>, SourceError>> {
            Box::pin(async { Ok(None) })
        }
    }

    // >300-edition group triggers filtered search and merges deduped result.
    let source = FakeSource {
        id_calls: AtomicUsize::new(0),
        album_calls: AtomicUsize::new(0),
        forgiving_calls: AtomicUsize::new(0),
        recording_calls: AtomicUsize::new(0),
        filtered_group_calls: AtomicUsize::new(0),
        mode: "large",
    };
    let hints = GroupEditionHints {
        country: Some("JP".to_owned()),
        ..GroupEditionHints::default()
    };
    let editions = group_editions_with_hints(&source, "rg-huge", &hints)
        .await
        .expect("group editions");
    assert_eq!(source.filtered_group_calls.load(Ordering::SeqCst), 1);
    assert!(editions.iter().any(|e| e.release_mbid == "filtered-hit"));

    // Tier 3.5 & Tier 4 intersection via Recall::search.
    let db = droppedneedle_kernel::db::Db::scratch("recall-tiers").expect("db");
    let store = Arc::new(SqliteIdentifyStore::new(
        db,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    ));
    let cpu = BlockingPool::new(1);
    struct NoAudio;
    impl FingerprintSource for NoAudio {
        fn identify<'a>(
            &'a self,
            _tracks: &'a [LocalTrackFacts],
            _priority: RequestPriority,
        ) -> futures_util::future::BoxFuture<
            'a,
            Result<super::super::sources::AudioMatches, super::super::sources::AcoustIdUnavailable>,
        > {
            Box::pin(async { Ok(super::super::sources::AudioMatches::default()) })
        }
    }

    let fuzzy_src = FakeSource {
        id_calls: AtomicUsize::new(0),
        album_calls: AtomicUsize::new(0),
        forgiving_calls: AtomicUsize::new(0),
        recording_calls: AtomicUsize::new(0),
        filtered_group_calls: AtomicUsize::new(0),
        mode: "tier35",
    };
    let recall_fuzzy = Recall {
        album: "a1",
        releases: &fuzzy_src,
        store: &store,
        audio: &NoAudio,
        cpu: &cpu,
        priority: RequestPriority::BackgroundSync,
        refused: Mutex::new(HashSet::new()),
    };
    let facts = LocalAlbumFacts {
        local_album_id: "a1".to_owned(),
        title: "Targt Album".to_owned(),
        album_artist_name: "Artist".to_owned(),
        tracks: vec![
            LocalTrackFacts {
                local_track_id: "t1".to_owned(),
                title: "Intro".to_owned(),
                artist_name: "Artist".to_owned(),
                track_number: 1,
                disc_number: 1,
                ..LocalTrackFacts::default()
            },
            LocalTrackFacts {
                local_track_id: "t2".to_owned(),
                title: "Very Distinctive Track One".to_owned(),
                artist_name: "Artist".to_owned(),
                track_number: 2,
                disc_number: 1,
                ..LocalTrackFacts::default()
            },
            LocalTrackFacts {
                local_track_id: "t3".to_owned(),
                title: "Second Distinctive Track Title".to_owned(),
                artist_name: "Artist".to_owned(),
                track_number: 3,
                disc_number: 1,
                ..LocalTrackFacts::default()
            },
        ],
        ..LocalAlbumFacts::default()
    };
    let fuzzy_hits = recall_fuzzy.search(&facts, 3).await.expect("fuzzy search");
    assert_eq!(fuzzy_src.forgiving_calls.load(Ordering::SeqCst), 1);
    assert_eq!(fuzzy_src.recording_calls.load(Ordering::SeqCst), 0);
    assert_eq!(fuzzy_hits[0].id, "rel-fuzzy");

    let tier4_src = FakeSource {
        id_calls: AtomicUsize::new(0),
        album_calls: AtomicUsize::new(0),
        forgiving_calls: AtomicUsize::new(0),
        recording_calls: AtomicUsize::new(0),
        filtered_group_calls: AtomicUsize::new(0),
        mode: "tier4_noisy",
    };
    let recall_t4 = Recall {
        album: "a1",
        releases: &tier4_src,
        store: &store,
        audio: &NoAudio,
        cpu: &cpu,
        priority: RequestPriority::BackgroundSync,
        refused: Mutex::new(HashSet::new()),
    };
    let t4_hits = recall_t4.search(&facts, 3).await.expect("tier4 search");
    assert_eq!(tier4_src.recording_calls.load(Ordering::SeqCst), 2);
    assert_eq!(t4_hits[0].id, "shared-rel", "intersection ranks first");
}

#[tokio::test]
async fn identifier_fallback_skips_strong_match_resolves_aliases_and_ignores_text_per_group_cap() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matching::{CreditedArtist, ReleaseMedium, ReleaseTrack};

    const OLD_REC: &str = "11111111-1111-4111-8111-111111111111";
    const NEW_REC: &str = "22222222-2222-4222-8222-222222222222";

    fn make_release(
        id: &str,
        group: &str,
        album_title: &str,
        track_title: &str,
        recording_id: &str,
        length_ms: u64,
    ) -> Release {
        Release {
            id: id.to_owned(),
            release_group_id: group.to_owned(),
            title: album_title.to_owned(),
            artists: vec![CreditedArtist {
                id: "art-1".to_owned(),
                name: "Exact Artist".to_owned(),
                ..CreditedArtist::default()
            }],
            status: Some("Official".to_owned()),
            media: vec![ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                title: None,
                track_count: 1,
            }],
            tracks: vec![ReleaseTrack {
                id: format!("trk-{id}"),
                recording_id: recording_id.to_owned(),
                title: track_title.to_owned(),
                artists: vec![CreditedArtist {
                    id: "art-1".to_owned(),
                    name: "Exact Artist".to_owned(),
                    ..CreditedArtist::default()
                }],
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: Some(length_ms),
                ..ReleaseTrack::default()
            }],
            ..Release::default()
        }
    }

    struct FallbackSource {
        text_hits: Vec<ReleaseHit>,
        id_hits: Vec<ReleaseHit>,
        releases: HashMap<String, Release>,
        aliases: HashMap<String, String>,
        id_calls: AtomicUsize,
        canonical_calls: AtomicUsize,
    }

    impl ReleaseSource for FallbackSource {
        fn search<'a>(
            &'a self,
            _title: &'a str,
            _artist: &'a str,
        ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            let hits = self.text_hits.clone();
            Box::pin(async move { Ok(hits) })
        }

        fn search_by_identifiers<'a>(
            &'a self,
            _barcode: Option<&'a str>,
            _catno: Option<&'a str>,
        ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            self.id_calls.fetch_add(1, Ordering::SeqCst);
            let hits = self.id_hits.clone();
            Box::pin(async move { Ok(hits) })
        }

        fn search_album<'a>(
            &'a self,
            _query: AlbumQuery<'a>,
        ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            let hits = self.text_hits.clone();
            Box::pin(async move { Ok(hits) })
        }

        fn search_recording<'a>(
            &'a self,
            _title: &'a str,
            _artist: &'a str,
        ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn search_editions<'a>(
            &'a self,
            _query: &'a EditionQuery,
        ) -> futures_util::future::BoxFuture<'a, Result<EditionPage, SourceError>> {
            Box::pin(async {
                Ok(EditionPage {
                    total: 0,
                    offset: 0,
                    items: Vec::new(),
                })
            })
        }

        fn release<'a>(
            &'a self,
            mbid: &'a str,
        ) -> futures_util::future::BoxFuture<'a, Result<Option<Release>, SourceError>> {
            let found = self.releases.get(mbid).cloned();
            Box::pin(async move { Ok(found) })
        }

        fn canonical_recording<'a>(
            &'a self,
            mbid: &'a str,
        ) -> futures_util::future::BoxFuture<'a, Result<Option<String>, SourceError>> {
            self.canonical_calls.fetch_add(1, Ordering::SeqCst);
            let found = self.aliases.get(mbid).cloned();
            Box::pin(async move { Ok(found) })
        }
    }

    struct NoAudio;
    impl FingerprintSource for NoAudio {
        fn identify<'a>(
            &'a self,
            _tracks: &'a [LocalTrackFacts],
            _priority: RequestPriority,
        ) -> futures_util::future::BoxFuture<
            'a,
            Result<super::super::sources::AudioMatches, super::super::sources::AcoustIdUnavailable>,
        > {
            Box::pin(async { Ok(super::super::sources::AudioMatches::default()) })
        }
    }

    let db = droppedneedle_kernel::db::Db::scratch("recall-id-fallback").expect("db");
    let store = Arc::new(SqliteIdentifyStore::new(
        db,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    ));
    let cpu = BlockingPool::new(1);

    let facts_with_barcode = |recording_mbid: Option<&str>| LocalAlbumFacts {
        local_album_id: "alb-1".to_owned(),
        title: "Exact Album".to_owned(),
        album_artist_name: "Exact Artist".to_owned(),
        tracks: vec![LocalTrackFacts {
            local_track_id: "t1".to_owned(),
            title: "Exact Song".to_owned(),
            artist_name: "Exact Artist".to_owned(),
            track_number: 1,
            disc_number: 1,
            duration_secs: Some(240),
            duration_exact: Some(240.0),
            duration_measured: true,
            recording_mbid: recording_mbid.map(str::to_owned),
            barcode: Some("012345678905".to_owned()),
            ..LocalTrackFacts::default()
        }],
        ..LocalAlbumFacts::default()
    };

    // 1. A strong title/artist match skips search_by_identifiers completely.
    let strong_rel = make_release(
        "rel-strong",
        "rg-strong",
        "Exact Album",
        "Exact Song",
        NEW_REC,
        240_000,
    );
    let strong_src = FallbackSource {
        text_hits: vec![ReleaseHit {
            id: "rel-strong".to_owned(),
            release_group_id: "rg-strong".to_owned(),
            score: 100,
            track_count: Some(1),
            title: "Exact Album".to_owned(),
        }],
        id_hits: Vec::new(),
        releases: HashMap::from([("rel-strong".to_owned(), strong_rel)]),
        aliases: HashMap::new(),
        id_calls: AtomicUsize::new(0),
        canonical_calls: AtomicUsize::new(0),
    };
    let recall_strong = Recall {
        album: "alb-strong",
        releases: &strong_src,
        store: &store,
        audio: &NoAudio,
        cpu: &cpu,
        priority: RequestPriority::BackgroundSync,
        refused: Mutex::new(HashSet::new()),
    };
    let strong_out = recall_strong
        .recall(&facts_with_barcode(None), None)
        .await
        .expect("strong recall");
    assert_eq!(
        strong_src.id_calls.load(Ordering::SeqCst),
        0,
        "strong text match must skip barcode/catno lookup"
    );
    assert_eq!(strong_out.result.releases.len(), 1);

    // 2. When text search finds nothing, identifier fallback runs, resolves
    //    merged recording aliases against the newly fetched release, and
    //    re-scores it without a Recording conflict.
    let fallback_rel = make_release(
        "rel-id-only",
        "rg-id-only",
        "Exact Album",
        "Exact Song",
        NEW_REC,
        240_000,
    );
    let empty_text_src = FallbackSource {
        text_hits: Vec::new(),
        id_hits: vec![ReleaseHit {
            id: "rel-id-only".to_owned(),
            release_group_id: "rg-id-only".to_owned(),
            score: 100,
            track_count: Some(1),
            title: "Exact Album".to_owned(),
        }],
        releases: HashMap::from([("rel-id-only".to_owned(), fallback_rel.clone())]),
        aliases: HashMap::from([(OLD_REC.to_owned(), NEW_REC.to_owned())]),
        id_calls: AtomicUsize::new(0),
        canonical_calls: AtomicUsize::new(0),
    };
    let recall_empty = Recall {
        album: "alb-empty-text",
        releases: &empty_text_src,
        store: &store,
        audio: &NoAudio,
        cpu: &cpu,
        priority: RequestPriority::BackgroundSync,
        refused: Mutex::new(HashSet::new()),
    };
    let mut empty_out = recall_empty
        .recall(&facts_with_barcode(Some(OLD_REC)), None)
        .await
        .expect("fallback recall");
    assert_eq!(empty_text_src.id_calls.load(Ordering::SeqCst), 1);
    assert_eq!(empty_text_src.canonical_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        empty_out
            .result
            .recording_aliases
            .get(OLD_REC)
            .map(String::as_str),
        Some(NEW_REC),
        "merged recording alias must be resolved for identifier-fallback release"
    );
    let fallback_match = empty_out
        .scored
        .take(
            &fallback_rel,
            &empty_out.result.fingerprint_support,
            &empty_out.result.recording_aliases,
        )
        .expect("identifier-fallback release scored with resolved aliases");
    assert!(
        fallback_match.conflicts.is_empty(),
        "resolved alias must clear Recording conflict on identifier-fallback release: {:?}",
        fallback_match.conflicts
    );

    // 3. When earlier text search already loaded >= PER_GROUP (3) weak
    //    releases in group `rg-same`, an exact barcode/catno hit in
    //    `rg-same` is still fetched and scored (not dropped by PER_GROUP),
    //    and already-checked aliases are not re-queried.
    let mut group_releases = HashMap::new();
    let mut weak_hits = Vec::new();
    for idx in 1..=PER_GROUP {
        let id = format!("rel-weak-{idx}");
        weak_hits.push(ReleaseHit {
            id: id.clone(),
            release_group_id: "rg-same".to_owned(),
            score: 90,
            track_count: Some(1),
            title: "Exact Album".to_owned(),
        });
        // Different track title & duration so text candidates fail STRONG.
        group_releases.insert(
            id.clone(),
            make_release(
                &id,
                "rg-same",
                "Exact Album",
                "Completely Different Track",
                "33333333-3333-4333-8333-333333333333",
                480_000,
            ),
        );
    }
    let exact_id_rel = make_release(
        "rel-exact-barcode",
        "rg-same",
        "Exact Album",
        "Exact Song",
        NEW_REC,
        240_000,
    );
    group_releases.insert("rel-exact-barcode".to_owned(), exact_id_rel.clone());
    let saturated_src = FallbackSource {
        text_hits: weak_hits,
        id_hits: vec![ReleaseHit {
            id: "rel-exact-barcode".to_owned(),
            release_group_id: "rg-same".to_owned(),
            score: 100,
            track_count: Some(1),
            title: "Exact Album".to_owned(),
        }],
        releases: group_releases,
        aliases: HashMap::from([(OLD_REC.to_owned(), NEW_REC.to_owned())]),
        id_calls: AtomicUsize::new(0),
        canonical_calls: AtomicUsize::new(0),
    };
    let recall_sat = Recall {
        album: "alb-saturated",
        releases: &saturated_src,
        store: &store,
        audio: &NoAudio,
        cpu: &cpu,
        priority: RequestPriority::BackgroundSync,
        refused: Mutex::new(HashSet::new()),
    };
    let mut sat_out = recall_sat
        .recall(&facts_with_barcode(Some(OLD_REC)), None)
        .await
        .expect("saturated group recall");
    assert_eq!(saturated_src.id_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        saturated_src.canonical_calls.load(Ordering::SeqCst),
        1,
        "already-resolved alias must not be queried twice"
    );
    assert!(
        sat_out
            .result
            .releases
            .iter()
            .any(|release| release.id == "rel-exact-barcode"),
        "exact barcode hit in already-saturated group must not be dropped by PER_GROUP"
    );
    let exact_match = sat_out
        .scored
        .take(
            &exact_id_rel,
            &sat_out.result.fingerprint_support,
            &sat_out.result.recording_aliases,
        )
        .expect("barcode hit scored");
    assert!(
        exact_match.conflicts.is_empty(),
        "barcode hit scored cleanly with resolved alias: {:?}",
        exact_match.conflicts
    );
}
