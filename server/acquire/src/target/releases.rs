//! Order Usenet releases against the target. An NZB is opaque until it
//! downloads, so the evidence is what the indexer lists: the release
//! title, the file count and the size. Releases that name the album (and
//! its artist) come first, then those whose file count matches the
//! tracklist, then those no larger than the tracklist can weigh. The last
//! step is what sets a discography or box-set pack, which names the album
//! too, behind the release that is the album. Size only ranks: no release
//! is left out for it (the download settings' size limit does that). Ties
//! keep the indexer's order, so the list is the same on every failover.

use super::SearchTarget;
use crate::downloads::plan::ExpectedTrack;
use crate::usenet::newznab::{IndexerResult, UsenetRelease};
use crate::usenet::policy::TitleWords;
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

/// How well one release's title, file count and size fit the target.
/// Lower is better on all three counts, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReleaseFit {
    /// 0: names the album and artist; 1: the album only; 2: neither.
    pub names: u8,
    /// 0: the file count fits the tracklist; 1: unknown; 2: it does not.
    pub files: u8,
    /// Whether the release is too large for the tracklist.
    pub size: SizeFit,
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

/// Judge one release against the target.
pub fn release_fit(hit: &IndexerResult, target: &SearchTarget) -> ReleaseFit {
    let album = fold(&target.album_title);
    let artist = fold(crate::slskd::query::primary_artist(&target.artist));
    let tracks = target.tracklist.len();
    let title = fold(&hit.usenet.title);
    let names = match (
        !album.is_empty() && title.contains(&album),
        !artist.is_empty() && title.contains(&artist),
    ) {
        (true, true) => 0,
        (true, false) => 1,
        _ => 2,
    };
    let files = match (hit.usenet.files, tracks) {
        (Some(files), tracks) if tracks > 0 => {
            let files = usize::try_from(files.max(0)).unwrap_or(0);
            // Releases often carry an .nfo, .sfv or cover besides the audio.
            if files >= tracks && files <= tracks + 4 {
                0
            } else {
                2
            }
        }
        _ => 1,
    };
    let said = TitleWords::new(
        &hit.usenet.title,
        &[target.artist.as_str(), target.album_title.as_str()],
    );
    let size = size_fit(&hit.usenet, &said, &target.tracklist);
    ReleaseFit { names, files, size }
}

/// The release's size against the most its tracklist can weigh at the
/// format it holds, read from the Newznab category (3040 lossless, 3010
/// MP3) or from the words of the title, less the artist and album asked
/// for. A release that names no format, or both, is judged at the lossless
/// rate, so only one that says it is lossy is held to the lower rate.
fn size_fit(release: &UsenetRelease, said: &TitleWords, tracklist: &[ExpectedTrack]) -> SizeFit {
    let lengths: Vec<f64> = tracklist
        .iter()
        .filter_map(|track| track.duration_seconds)
        .filter(|seconds| *seconds > 0.0)
        .collect();
    if lengths.is_empty() {
        return SizeFit::Plausible;
    }
    // A track with no length weighs as much as the average of the rest.
    let seconds = lengths.iter().sum::<f64>() / lengths.len() as f64 * tracklist.len() as f64;
    let lossless =
        release.category_ids.contains(&3040) || said.says("flac") || said.says("lossless");
    let lossy = release.category_ids.contains(&3010) || said.says("mp3");
    let rate = if said.says_above_cd() {
        HI_RES_BYTE_RATE
    } else if lossy && !lossless {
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

/// Best album fit first; stable.
pub fn order_releases(mut hits: Vec<IndexerResult>, target: &SearchTarget) -> Vec<IndexerResult> {
    hits.sort_by_key(|hit| release_fit(hit, target));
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
        order_releases(hits, target)
            .into_iter()
            .map(|hit| hit.usenet.title)
            .collect()
    }

    // Size breaks ties on title and file count and nothing else. Of the
    // releases that name the album and artist, one whose file count fits
    // goes first however large it is, then the plausibly sized ones in the
    // indexer's order, then the too large ones, smallest first (a pack that
    // names the album goes after the release that is the album), and a
    // large release that names both still goes before a small one that
    // names only the album.
    #[test]
    fn size_ranks_only_after_names_and_file_count() {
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
                "Portishead - Dummy [Remaster] [FLAC]",
                "Portishead - Dummy (1994) [FLAC]",
                "Portishead - Dummy [Deluxe] [FLAC]",
                "Portishead - Dummy [Discography] [FLAC]",
                "Portishead - Dummy [Box Set] [FLAC]",
                "Dummy [FLAC]",
            ]
        );

        // No size from the indexer, no lengths on the tracklist and no
        // tracklist at all leave the indexer's order alone.
        let pair = |mib| {
            vec![
                release(
                    "Portishead - Dummy [Discography] [FLAC]",
                    &[3040],
                    mib,
                    None,
                ),
                release("Portishead - Dummy (1994) [FLAC]", &[3040], 340, None),
            ]
        };
        let listed = [
            "Portishead - Dummy [Discography] [FLAC]",
            "Portishead - Dummy (1994) [FLAC]",
        ];
        assert_eq!(titles(pair(9000), &target(None)), listed);
        let mut empty = target(Some(240.0));
        empty.tracklist.clear();
        assert_eq!(titles(pair(9000), &empty), listed);
        let mut sizeless = pair(0);
        sizeless[1].usenet.size_bytes = 0;
        assert_eq!(titles(sizeless, &target(Some(240.0))), listed);
    }

    // What counts as too large depends on the format the release says it
    // holds, read from whole words of the title less the artist and album
    // asked for, and a track with no length weighs as much as the average
    // one.
    #[test]
    fn too_large_is_judged_at_the_releases_own_format() {
        let album = target(Some(240.0));
        let plausible = |title: &str, categories: &[i32], mib: u64| {
            release_fit(&release(title, categories, mib, None), &album).size == SizeFit::Plausible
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
        );
        assert_eq!(fit.size, SizeFit::Over(1200 * MIB));

        // Half the tracks have no length: the album is still 40 minutes.
        let mut partial = target(Some(240.0));
        for track in partial.tracklist.iter_mut().step_by(2) {
            track.duration_seconds = None;
        }
        let pack = release("Portishead - Dummy [FLAC]", &[3040], 2400, None);
        assert_eq!(release_fit(&pack, &partial).size, SizeFit::Over(2400 * MIB));
    }
}
