//! Order Usenet releases against the target. An NZB is opaque until it
//! downloads, so the evidence is what the indexer lists: the release
//! title, the file count and the size. Releases that name the album (and
//! its artist) come first, then those whose title carries no edition
//! marker (live, discography, box set), then those the download quality
//! recipe prefers, then those no larger than the tracklist can weigh, then
//! those whose file count matches the tracklist. Size comes before the file
//! count because the count is the weaker evidence: Newznab counts PAR2
//! files and RAR volumes with the audio, so the right release can report a
//! count that does not fit the album's tracklist, and an indexer may send
//! none. The size step is what sets a pack that names the album without
//! saying so in its title (a bundle of albums, a video) behind the release
//! that is the album. Size only ranks here. A release larger than the album
//! can be in any format ([`album_size_bound`]) is refused by the source, and
//! the download settings' size limit refuses what is above it. Ties keep the
//! indexer's order, so the list is the same on every failover.

use super::{SearchTarget, TrackWant};
use crate::downloads::plan::ExpectedTrack;
use crate::landing::specs::{EditionMarkerSeverity, preflight_edition_marker};
use crate::usenet::newznab::{IndexerResult, UsenetRelease};
use crate::usenet::policy::{UsenetPolicy, infer_usenet_quality};
use droppedneedle_library::matching::strings::fold;

/// The most one second of audio weighs, in bytes, in a release that says it
/// is lossy: 320 kbit/s.
const LOSSY_BYTE_RATE: f64 = 40_000.0;
/// The same for lossless: CD audio as raw PCM, which no FLAC of a CD tops.
const LOSSLESS_BYTE_RATE: f64 = 176_400.0;
/// The same for a release that says 24-bit, hi-res or a rate above CD's:
/// 24-bit/192 kHz stereo PCM.
const HI_RES_BYTE_RATE: f64 = 1_152_000.0;

/// How many times those rates a release may weigh before it is judged too
/// large: parity files, artwork and bonus tracks come on top of the audio.
const ROOM: f64 = 2.0;

/// How well one release's title, edition markers, recipe quality, size and
/// file count fit the target. Lower is better on every count, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReleaseFit {
    /// 0: names the album and artist; 1: the album only; 2: neither.
    pub names: u8,
    /// 0: unmarked; 1: soft edition marker; 2: hard edition marker.
    pub edition_rank: u8,
    /// Position in the download quality recipe (lower is preferred; unshown =
    /// `quality_recipe.len()`; outside = `usize::MAX`).
    pub quality_rank: usize,
    /// Whether the release is too large for the tracklist.
    pub size: SizeFit,
    /// 0: the file count fits the tracklist; 1: unknown; 2: it does not.
    pub files: u8,
}

/// Whether a release weighs more than the tracklist can.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SizeFit {
    /// No larger than the tracklist can weigh at the format the title
    /// names, or no way to tell: the indexer sent no size, or the
    /// tracklist has no lengths.
    Plausible,
    /// Larger than that, by this many bytes in all. Of two such releases
    /// the smaller is the likelier album.
    Over(u64),
}

/// Normalize an artist or album name for substring matching against a release
/// title: trims, lowercases, turns `&` into ` and `, strips a leading `"the "`
/// (protecting `"The The"` and empty remainders), then folds diacritics and
/// punctuation.
fn release_match_key(text: &str) -> String {
    let normalized = text.trim().to_lowercase().replace('&', " and ");
    let candidate = match normalized.strip_prefix("the ") {
        Some(rest) => {
            let trimmed = rest.trim();
            if !trimmed.is_empty() && trimmed != "the" && !fold(trimmed).is_empty() {
                trimmed
            } else {
                normalized.as_str()
            }
        }
        None => normalized.as_str(),
    };
    fold(candidate)
}

/// Judge one release against the target and download policy.
pub fn release_fit(
    hit: &IndexerResult,
    target: &SearchTarget,
    policy: &UsenetPolicy,
) -> ReleaseFit {
    let album = release_match_key(&target.album_title);
    let artist = release_match_key(crate::slskd::query::primary_artist(&target.artist));
    let tracks = target.tracklist.len();
    let title = fold(&hit.usenet.title.replace('&', " and "));
    let names = match (
        !album.is_empty() && title.contains(&album),
        !artist.is_empty() && title.contains(&artist),
    ) {
        (true, true) => 0,
        (true, false) => 1,
        _ => 2,
    };
    let edition_rank =
        match preflight_edition_marker(&hit.usenet.title, &target.artist, &target.album_title) {
            None => 0,
            Some(EditionMarkerSeverity::Soft(_)) => 1,
            Some(EditionMarkerSeverity::Hard(_)) => 2,
        };
    let asked_names = [target.artist.as_str(), target.album_title.as_str()];
    let quality_rank =
        policy.recipe_rank_for(&hit.usenet.category_ids, &hit.usenet.title, &asked_names);
    let files = match (hit.usenet.files, tracks) {
        (Some(files), tracks) if tracks > 0 => {
            let files = usize::try_from(files.max(0)).unwrap_or(0);
            // Releases often carry .par2, .nfo, .sfv, .log, .cue or artwork alongside audio.
            if files >= tracks && files <= tracks * 2 + 12 {
                0
            } else {
                2
            }
        }
        _ => 1,
    };
    let size = size_fit(&hit.usenet, &asked_names, &target.tracklist);
    ReleaseFit {
        names,
        edition_rank,
        quality_rank,
        size,
        files,
    }
}

/// Seconds of audio on the tracklist. A track with no length counts as the
/// average of the rest; `None` when no track has one.
fn tracklist_seconds(tracklist: &[ExpectedTrack]) -> Option<f64> {
    let lengths: Vec<f64> = tracklist
        .iter()
        .filter_map(|track| track.duration_seconds)
        .filter(|seconds| *seconds > 0.0)
        .collect();
    if lengths.is_empty() {
        return None;
    }
    Some(lengths.iter().sum::<f64>() / lengths.len() as f64 * tracklist.len() as f64)
}

/// The release's size against the most its tracklist can weigh. A track
/// with no length counts as the average of the rest, and a tracklist with
/// no lengths at all leaves nothing to weigh.
fn size_fit(release: &UsenetRelease, names: &[&str], tracklist: &[ExpectedTrack]) -> SizeFit {
    tracklist_seconds(tracklist).map_or(SizeFit::Plausible, |seconds| {
        size_fit_for(release, names, seconds)
    })
}

/// The release's size against the most `seconds` of audio can weigh at the
/// format it holds, read from the Newznab category (3040 lossless, 3010
/// MP3) or from the words of the title, less the artist and album asked
/// for. A release that names no format, or both, is judged at the lossless
/// rate, so only one that says it is lossy is held to the lower rate.
fn size_fit_for(release: &UsenetRelease, names: &[&str], seconds: f64) -> SizeFit {
    let inferred = infer_usenet_quality(&release.category_ids, &release.title, names);
    let rate = if inferred.is_above_cd() {
        HI_RES_BYTE_RATE
    } else if inferred.format == Some("mp3") {
        LOSSY_BYTE_RATE
    } else {
        LOSSLESS_BYTE_RATE
    };
    if release.size_bytes as f64 > seconds * rate * ROOM {
        SizeFit::Over(release.size_bytes)
    } else {
        SizeFit::Plausible
    }
}

/// The most a release of the album can weigh in any format, in bytes
/// rounded down: its playing time as 24-bit/192 kHz stereo PCM, with the
/// same room for parity files and artwork (about 5.5 GB for 40 minutes). A
/// release above it is not the album, whatever its title says: an automatic
/// pick never takes one, a person still may. `None` when no track has a
/// length: there is nothing to weigh.
pub fn album_size_bound(tracklist: &[ExpectedTrack]) -> Option<u64> {
    tracklist_seconds(tracklist).map(|seconds| (seconds * HI_RES_BYTE_RATE * ROOM) as u64)
}

/// Best album fit first; stable.
pub fn order_releases(
    mut hits: Vec<IndexerResult>,
    target: &SearchTarget,
    policy: &UsenetPolicy,
) -> Vec<IndexerResult> {
    hits.sort_by_key(|hit| release_fit(hit, target, policy));
    hits
}

/// Order the releases found for a track's own title, which is searched when
/// no release of its album is left, or when it has no album. Those no larger
/// than the track can weigh at the format they name, at the same rates as
/// for an album, come first in the indexer's order; the rest follow,
/// smallest first. So a single usually goes before an album and an album
/// before a discography. Without a length for the track (a track with no
/// album has none) there is nothing to weigh, and the order is the
/// indexer's.
pub fn order_track_releases(mut hits: Vec<IndexerResult>, track: &TrackWant) -> Vec<IndexerResult> {
    let Some(seconds) = track.duration_seconds.filter(|seconds| *seconds > 0.0) else {
        return hits;
    };
    let asked_names = [track.artist.as_str(), track.title.as_str()];
    hits.sort_by_key(|hit| size_fit_for(&hit.usenet, &asked_names, seconds));
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downloads::source_tag::SourceTag;

    const MIB: u64 = 1024 * 1024;

    /// Ten tracks of four minutes each, 40 minutes in all.
    fn target(length: Option<f64>) -> SearchTarget {
        SearchTarget {
            artist: "Portishead".to_owned(),
            album_title: "Dummy".to_owned(),
            year: Some(1994),
            tracklist: (1..=10)
                .map(|number| ExpectedTrack {
                    track_number: number,
                    disc_number: 1,
                    duration_seconds: length,
                    recording_mbid: None,
                    title: None,
                    release_track_mbid: None,
                    isrcs: Vec::new(),
                })
                .collect(),
            barcode: None,
            wanted: Vec::new(),
            track: None,
            edition_mode: crate::edition::EditionMode::Pinned,
            tracklist_unread: false,
            is_upgrade: false,
            held_tier: None,
        }
    }

    fn release(title: &str, categories: &[i32], mib: u64, files: Option<i64>) -> IndexerResult {
        IndexerResult {
            source: SourceTag::Usenet,
            usenet: UsenetRelease {
                indexer_id: "indexer".to_owned(),
                indexer_name: "Indexer".to_owned(),
                guid: title.to_owned(),
                title: title.to_owned(),
                nzb_url: "http://indexer.invalid/get".to_owned(),
                size_bytes: mib * MIB,
                category_ids: categories.to_vec(),
                grabs: None,
                files,
                usenet_date: None,
                password: 0,
            },
        }
    }

    fn titles(hits: Vec<IndexerResult>, target: &SearchTarget) -> Vec<String> {
        let policy = UsenetPolicy::v2_defaults();
        order_releases(hits, target, &policy)
            .into_iter()
            .map(|hit| hit.usenet.title)
            .collect()
    }

    // Size ranks after the title, the edition markers and the recipe rank, and
    // before the file count. Unmarked titles outrank soft markers ([Box Set])
    // and hard markers ([Discography]), and a release that names both artist
    // and album still outranks one that names only the album. Among the
    // unmarked ones that name both, the plausibly sized go first, then the too
    // large ones, smallest first, whatever the file count of either.
    #[test]
    fn size_ranks_after_names_and_before_file_count() {
        let hits = vec![
            release("Portishead - Dummy [Box Set] [FLAC]", &[3040], 9000, None),
            release("Dummy [FLAC]", &[3040], 340, Some(12)),
            release("Portishead - Dummy [Deluxe] [FLAC]", &[3040], 1200, None),
            release("Portishead - Dummy (1994) [FLAC]", &[3040], 340, None),
            release(
                "Portishead - Dummy [Discography] [FLAC]",
                &[3040],
                2400,
                None,
            ),
            release(
                "Portishead - Dummy [Remaster] [FLAC]",
                &[3040],
                4000,
                Some(12),
            ),
        ];
        assert_eq!(
            titles(hits, &target(Some(240.0))),
            [
                "Portishead - Dummy (1994) [FLAC]",
                "Portishead - Dummy [Deluxe] [FLAC]",
                "Portishead - Dummy [Remaster] [FLAC]",
                "Portishead - Dummy [Box Set] [FLAC]",
                "Portishead - Dummy [Discography] [FLAC]",
                "Dummy [FLAC]",
            ]
        );

        // Newznab counts PAR2 files and RAR volumes with the audio, so the
        // right release can report a count outside what ten tracks need (45
        // for a release split into RAR volumes), while an indexer that sends
        // none leaves the count unknown. The title of a bundle of albums
        // carries no edition marker, so only its size sets it after the
        // album, even when the indexer lists the bundle first.
        let counted = vec![
            release(
                "Portishead - Dummy + Third + Portishead [FLAC]",
                &[3040],
                1100,
                None,
            ),
            release("Portishead - Dummy (1994) [FLAC]", &[3040], 340, Some(45)),
        ];
        assert_eq!(
            titles(counted, &target(Some(240.0))),
            [
                "Portishead - Dummy (1994) [FLAC]",
                "Portishead - Dummy + Third + Portishead [FLAC]",
            ]
        );

        // Between releases of a plausible size the file count still decides:
        // one that fits goes before one that does not, and one that is
        // unknown goes between them.
        let plausible = vec![
            release(
                "Portishead - Dummy (Reissue) [FLAC]",
                &[3040],
                340,
                Some(45),
            ),
            release("Portishead - Dummy (Promo) [FLAC]", &[3040], 340, None),
            release("Portishead - Dummy (1994) [FLAC]", &[3040], 340, Some(12)),
        ];
        assert_eq!(
            titles(plausible, &target(Some(240.0))),
            [
                "Portishead - Dummy (1994) [FLAC]",
                "Portishead - Dummy (Promo) [FLAC]",
                "Portishead - Dummy (Reissue) [FLAC]",
            ]
        );

        // No size from the indexer, no lengths on the tracklist and no
        // tracklist at all leave unmarked titles in the indexer's order.
        let pair = |mib| {
            vec![
                release("Portishead - Dummy [WEB] [FLAC]", &[3040], mib, None),
                release("Portishead - Dummy (1994) [FLAC]", &[3040], 340, None),
            ]
        };
        let listed = [
            "Portishead - Dummy [WEB] [FLAC]",
            "Portishead - Dummy (1994) [FLAC]",
        ];
        assert_eq!(titles(pair(9000), &target(None)), listed);
        let mut empty = target(Some(240.0));
        empty.tracklist.clear();
        assert_eq!(titles(pair(9000), &empty), listed);
        let mut sizeless = pair(0);
        sizeless[1].usenet.size_bytes = 0;
        assert_eq!(titles(sizeless, &target(Some(240.0))), listed);

        // Hard-marked [Discography] ranks after an unmarked studio copy even
        // when neither sizes nor tracklist lengths are known.
        let marked_pair = vec![
            release("Portishead - Dummy [Discography] [FLAC]", &[3040], 0, None),
            release("Portishead - Dummy (1994) [FLAC]", &[3040], 0, None),
        ];
        assert_eq!(
            titles(marked_pair, &target(None)),
            [
                "Portishead - Dummy (1994) [FLAC]",
                "Portishead - Dummy [Discography] [FLAC]",
            ]
        );
    }

    // What counts as too large depends on the format the release says it
    // holds, read from whole words of the title less the artist and album
    // asked for, and a track with no length weighs as much as the average
    // one.
    #[test]
    fn too_large_is_judged_at_the_releases_own_format() {
        let album = target(Some(240.0));
        let policy = UsenetPolicy::v2_defaults();
        let plausible = |title: &str, categories: &[i32], mib: u64| {
            release_fit(&release(title, categories, mib, None), &album, &policy).size
                == SizeFit::Plausible
        };
        let rows: &[(&str, &[i32], u64, bool)] = &[
            // 40 minutes of lossless: up to about 800 MiB.
            ("Portishead - Dummy [FLAC]", &[3040], 340, true),
            ("Portishead - Dummy [FLAC]", &[3040], 700, true),
            ("Portishead - Dummy [FLAC]", &[3040], 1000, false),
            // A title that names no format gets the lossless room.
            ("Portishead - Dummy (1994)", &[3000], 700, true),
            ("Portishead - Dummy (1994)", &[], 1000, false),
            // Lossy: up to about 180 MiB. A FLAC-sized MP3 is not one.
            ("Portishead - Dummy [MP3 320]", &[3010], 110, true),
            ("Portishead - Dummy", &[3010], 400, false),
            ("Portishead - Dummy [MP3]", &[], 400, false),
            // Both formats in one release get the roomier rate.
            ("Portishead - Dummy [FLAC] [MP3]", &[3040], 700, true),
            // A rate that CD has stays at the CD room.
            ("Portishead - Dummy [FLAC 44.1kHz]", &[3040], 1200, false),
            // Above CD quality: up to about 5 GiB.
            ("Portishead - Dummy [Hi-Res]", &[3040], 6000, false),
            // Part of a word is not a format: hire-s, jump-3.
            (
                "Portishead - Dummy (Yorkshire Sessions)",
                &[3000],
                1200,
                false,
            ),
            ("Portishead - Dummy (Jump 3 Live)", &[3000], 700, true),
        ];
        for (title, categories, mib, want) in rows {
            assert_eq!(
                plausible(title, categories, *mib),
                *want,
                "{title} at {mib} MiB"
            );
        }
        // However a title says it is above CD quality, 24/96 FLAC and the
        // like are not held to the CD room.
        for form in [
            "[24bit FLAC]",
            "[FLAC 24-96]",
            "[24/192]",
            "[FLAC 96kHz]",
            "[FLAC 192 kHz]",
            "[24 bit]",
            "[24-bit]",
            "[24 bits]",
            "[Hi-Res]",
            "[HiRes]",
        ] {
            let title = format!("Portishead - Dummy {form}");
            assert!(plausible(&title, &[3040], 1200), "{title}");
        }

        // An album called Hi-Res does not make its release one.
        let mut named = target(Some(240.0));
        named.album_title = "Hi-Res".to_owned();
        let fit = release_fit(
            &release("Portishead - Hi Res [FLAC]", &[3040], 1200, None),
            &named,
            &policy,
        );
        assert_eq!(fit.size, SizeFit::Over(1200 * MIB));

        // Half the tracks have no length: the album is still 40 minutes.
        let mut partial = target(Some(240.0));
        for track in partial.tracklist.iter_mut().step_by(2) {
            track.duration_seconds = None;
        }
        let pack = release("Portishead - Dummy [FLAC]", &[3040], 2400, None);
        assert_eq!(
            release_fit(&pack, &partial, &policy).size,
            SizeFit::Over(2400 * MIB)
        );

        // Whatever the format, the album's bound is its playing time as
        // 24-bit/192 kHz stereo PCM with the same room: 40 minutes allow
        // 5,529,600,000 bytes, also with half the lengths missing. No
        // lengths, lengths of zero or no tracklist leave no bound.
        assert_eq!(album_size_bound(&album.tracklist), Some(5_529_600_000));
        assert_eq!(album_size_bound(&partial.tracklist), Some(5_529_600_000));
        assert_eq!(album_size_bound(&target(None).tracklist), None);
        assert_eq!(album_size_bound(&target(Some(0.0)).tracklist), None);
        assert_eq!(album_size_bound(&[]), None);
    }

    #[test]
    fn order_releases_ranks_by_quality_recipe_before_indexer_order() {
        let hits = vec![
            release("Portishead - Dummy (1994) [MP3 320]", &[3010], 110, None),
            release("Portishead - Dummy (1994)", &[3000], 340, None),
            release("Portishead - Dummy (1994) [FLAC]", &[3040], 340, None),
        ];
        assert_eq!(
            titles(hits, &target(Some(240.0))),
            [
                "Portishead - Dummy (1994) [FLAC]",
                "Portishead - Dummy (1994) [MP3 320]",
                "Portishead - Dummy (1994)",
            ]
        );
    }

    fn song(length: Option<f64>) -> TrackWant {
        TrackWant {
            artist: "Portishead".to_owned(),
            title: "Glory Box".to_owned(),
            duration_seconds: length,
            no_album: None,
        }
    }

    // The releases found for a track's own title are weighed against the
    // track's length, at the rates an album's releases are: 30 MiB is too
    // much for four minutes of MP3 but not of FLAC, and 300 MiB is not too
    // much for 24-bit. The plausibly sized ones keep the indexer's order,
    // the rest follow, smallest first, so a single goes before an album and
    // an album before a discography. With no length, the order is the
    // indexer's.
    #[test]
    fn track_releases_are_ordered_by_size_against_the_tracks_length() {
        let listed = || {
            vec![
                release("Portishead - Discography [FLAC]", &[3040], 9000, None),
                release("Portishead - Dummy (1994) [FLAC]", &[3040], 340, None),
                release("Portishead - Glory Box [MP3 320]", &[3010], 30, None),
                release("Portishead - Glory Box [24bit FLAC]", &[3040], 300, None),
                release("Portishead - Glory Box [FLAC]", &[3040], 40, None),
            ]
        };
        let ordered = |track: &TrackWant| -> Vec<String> {
            order_track_releases(listed(), track)
                .into_iter()
                .map(|hit| hit.usenet.title)
                .collect()
        };
        assert_eq!(
            ordered(&song(Some(240.0))),
            [
                "Portishead - Glory Box [24bit FLAC]",
                "Portishead - Glory Box [FLAC]",
                "Portishead - Glory Box [MP3 320]",
                "Portishead - Dummy (1994) [FLAC]",
                "Portishead - Discography [FLAC]",
            ]
        );
        let as_listed = ordered(&song(None));
        assert_eq!(as_listed[0], "Portishead - Discography [FLAC]");
        assert_eq!(ordered(&song(Some(0.0))), as_listed);
    }

    #[test]
    fn release_fit_widened_files_window_and_the_ampersand_normalization() {
        let policy = UsenetPolicy::v2_defaults();
        let album = target(Some(240.0));

        // 10-track album: 22 files (PAR2/NFO/CUE/LOG/artwork) fits (<= 10*2 + 12 = 32),
        // while 2-file stubs and 80-file discographies do not.
        assert_eq!(
            release_fit(
                &release("Portishead - Dummy [FLAC]", &[3040], 340, Some(22)),
                &album,
                &policy,
            )
            .files,
            0
        );
        assert_eq!(
            release_fit(
                &release("Portishead - Dummy [FLAC]", &[3040], 340, Some(2)),
                &album,
                &policy,
            )
            .files,
            2
        );
        assert_eq!(
            release_fit(
                &release("Portishead - Dummy [FLAC]", &[3040], 340, Some(80)),
                &album,
                &policy,
            )
            .files,
            2
        );

        // Leading "The" and "&"/"and" normalize symmetrically.
        let mut the_target = target(Some(240.0));
        the_target.artist = "The Beatles".to_owned();
        the_target.album_title = "The Dark Side and Roll".to_owned();
        assert_eq!(
            release_fit(
                &release("Beatles - Dark Side & Roll [FLAC]", &[3040], 340, None),
                &the_target,
                &policy,
            )
            .names,
            0
        );

        // "The The" stays protected and never collapses to bare "the".
        let mut the_the = target(Some(240.0));
        the_the.artist = "The The".to_owned();
        the_the.album_title = "Soul Mining".to_owned();
        assert_eq!(
            release_fit(
                &release("The The - Soul Mining [FLAC]", &[3040], 340, None),
                &the_the,
                &policy,
            )
            .names,
            0
        );
        assert_eq!(
            release_fit(
                &release("Other Artist - The Soul Mining [FLAC]", &[3040], 340, None),
                &the_the,
                &policy,
            )
            .names,
            1
        );
    }
}
