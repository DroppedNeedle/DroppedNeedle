//! Search Soulseek for a target and pick the folder to fetch from.
//!
//! Albums and single tracks both search with the album query ladder and
//! rank folders with [`rank_folders`]. A single track only falls back to
//! the track query ladder when no album folder holds it, and a lone-track
//! share is taken only when nothing better exists; the caller records the
//! reason.

use super::SearchTarget;
use super::reasons::TrackReason;
use crate::client_error::ClientError;
use crate::downloads::TrackPosition;
use crate::landing::specs::EditionMarkerSeverity;
use crate::reason::Reason;
use crate::slskd::folders::{FolderPick, RankRequest, rank_folders, rank_listing};
use crate::slskd::query::LadderStage;
use crate::slskd::{DownloadPolicy, SearchResult, SlskdHttp, SlskdRepository};

/// The folder chosen, and why a lone-track share was used when it was.
#[derive(Debug, Clone)]
pub struct SoulseekChoice {
    /// The folder and the files to enqueue from it.
    pub pick: FolderPick,
    /// Set when the pick is a lone-track share.
    pub lone_reason: Option<TrackReason>,
}

/// Why nothing was picked.
#[derive(Debug)]
pub enum SoulseekMiss {
    /// slskd failed.
    Search(ClientError),
    /// Nothing usable was found: why, and the text the log keeps.
    Nothing { reason: Reason, detail: String },
}

const NO_FOLDER: &str = "slskd has no untried folder for this album";

/// Why no folder could be picked: the settings refused a relevant folder that
/// holds some of the release (excluding hard edition-marked copies), or else
/// `reason`.
pub(crate) fn miss(
    hits: &[SearchResult],
    request: RankRequest<'_>,
    policy: &DownloadPolicy,
    reason: Reason,
    detail: &str,
) -> SoulseekMiss {
    let listed = rank_listing(hits, request, policy);
    let relevant: Vec<&FolderPick> = listed
        .iter()
        .filter(|pick| {
            !pick.holds_nothing()
                && !matches!(pick.edition_marker, Some(EditionMarkerSeverity::Hard(_)))
        })
        .collect();
    if relevant.is_empty() {
        return SoulseekMiss::Nothing {
            reason,
            detail: detail.to_owned(),
        };
    }
    if relevant
        .iter()
        .any(|pick| !pick.not_an_upgrade && (pick.out_of_band || !pick.refusals.is_empty()))
    {
        return SoulseekMiss::Nothing {
            reason: Reason::NothingAllowed,
            detail: "slskd has folders for this, but none in your download settings".to_owned(),
        };
    }
    if relevant.iter().all(|pick| pick.not_an_upgrade) {
        return SoulseekMiss::Nothing {
            reason: Reason::NoBetterCopy,
            detail: "slskd has folders for this, but none better than the library copy".to_owned(),
        };
    }
    SoulseekMiss::Nothing {
        reason,
        detail: detail.to_owned(),
    }
}

/// Search and rank. `keep` drops hits that may not be tried again
/// (quarantined files, peers this task already tried). The folders come
/// best first, never empty: the rest are for when a peer turns out to be
/// offline, so the next is tried without searching again.
pub async fn choose<H: SlskdHttp>(
    repo: &SlskdRepository<H>,
    target: &SearchTarget,
    keep: impl Fn(&SearchResult) -> bool,
) -> Result<Vec<SoulseekChoice>, SoulseekMiss> {
    let cooled_down_peers = repo.active_cooldown_peers();
    // Without a tracklist, wanted positions cannot be paired with folder
    // files; the caller matches them by file name instead.
    let wanted: &[TrackPosition] = if target.tracklist.is_empty() {
        &[]
    } else {
        &target.wanted
    };
    let request = RankRequest {
        tracklist: &target.tracklist,
        wanted,
        single_track: target.track.is_some(),
        artist_name: &target.artist,
        album_title: &target.album_title,
        edition_mode: target.edition_mode,
        cooled_down_peers: &cooled_down_peers,
        held_tier: target.held_tier,
    };
    let policy = repo.policy();
    let whole = |picks: Vec<FolderPick>| {
        picks
            .into_iter()
            .map(|pick| SoulseekChoice {
                pick,
                lone_reason: None,
            })
            .collect::<Vec<_>>()
    };
    let mut hits: Vec<SearchResult> = Vec::new();
    if target.has_album() {
        hits = repo
            .search_album_until(
                &target.artist,
                &target.album_title,
                target.year,
                |accumulated, stage| {
                    let filtered: Vec<SearchResult> = accumulated
                        .iter()
                        .filter(|hit| keep(hit))
                        .cloned()
                        .collect();
                    let ranked = rank_folders(&filtered, request, policy);
                    match stage {
                        LadderStage::Specific => ranked.first().is_some_and(|best| {
                            if target.track.is_some() {
                                !best.lone_track
                            } else if !wanted.is_empty() {
                                best.held >= wanted.len()
                            } else {
                                best.total == 0 || best.coverage == best.total
                            }
                        }),
                        LadderStage::ArtistOnly => !ranked.is_empty(),
                    }
                },
            )
            .await
            .map_err(SoulseekMiss::Search)?
            .into_iter()
            .filter(|hit| keep(hit))
            .collect();
        let ranked = rank_folders(&hits, request, policy);
        match (&target.track, ranked.first()) {
            (None, Some(_)) => return Ok(whole(ranked)),
            (None, None) => {
                return Err(miss(&hits, request, policy, Reason::NoSource, NO_FOLDER));
            }
            (Some(_), Some(best)) if !best.lone_track => {
                return Ok(whole(
                    ranked.into_iter().filter(|pick| !pick.lone_track).collect(),
                ));
            }
            (Some(_), _) => {}
        }
    }
    let Some(track) = target.track.as_ref() else {
        return Err(miss(&hits, request, policy, Reason::NoSource, NO_FOLDER));
    };
    // No album folder holds the track: search for the track itself. Its
    // results can still turn up an album folder, which wins as usual.
    let album = target.has_album().then_some(target.album_title.as_str());
    let more = repo
        .search_track_until(&track.artist, &track.title, album, |accumulated| {
            let filtered: Vec<SearchResult> = accumulated
                .iter()
                .filter(|hit| keep(hit))
                .cloned()
                .collect();
            let ranked = rank_folders(&filtered, request, policy);
            ranked.first().is_some_and(|best| !best.lone_track)
                || (!target.has_album() && !ranked.is_empty())
        })
        .await
        .map_err(SoulseekMiss::Search)?;
    for hit in more {
        let seen = hits
            .iter()
            .any(|known| known.username == hit.username && known.filename == hit.filename);
        if !seen && keep(&hit) {
            hits.push(hit);
        }
    }
    let ranked = rank_folders(&hits, request, policy);
    if ranked.is_empty() {
        return Err(miss(
            &hits,
            request,
            policy,
            TrackReason::TrackNotFound.into(),
            &TrackReason::TrackNotFound.to_string(),
        ));
    }
    Ok(ranked
        .into_iter()
        .map(|pick| {
            let lone_reason = (pick.lone_track || !target.has_album())
                .then(|| track.no_album.unwrap_or(TrackReason::NoAlbumFolder));
            SoulseekChoice { pick, lone_reason }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downloads::plan::ExpectedTrack;

    /// A folder that holds none of the release's tracks was not refused by
    /// the settings, so a miss keeps its own reason.
    #[test]
    fn a_folder_holding_no_track_is_not_blamed_on_settings() {
        let tracklist = [ExpectedTrack {
            track_number: 1,
            disc_number: 1,
            duration_seconds: Some(200.0),
            recording_mbid: None,
            title: Some("Alpha".to_owned()),
            release_track_mbid: None,
            isrcs: Vec::new(),
        }];
        let stranger = SearchResult {
            username: "stranger".to_owned(),
            filename: "M\\Other Album\\Unrelated Song.flac".to_owned(),
            parent_directory: String::new(),
            size: 1,
            extension: "flac".to_owned(),
            bitrate: None,
            bit_depth: Some(16),
            sample_rate: Some(44_100),
            duration: Some(500.0),
            has_free_slot: true,
            upload_speed: 1,
            queue_length: 0,
        };
        let no_cooldown = std::collections::HashSet::new();
        let request = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: crate::edition::EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let SoulseekMiss::Nothing { reason, .. } = miss(
            &[stranger],
            request,
            &DownloadPolicy::default(),
            Reason::NoSource,
            NO_FOLDER,
        ) else {
            panic!("no folder was picked, so the result is a miss");
        };
        assert_eq!(reason, Reason::NoSource);
    }

    #[test]
    fn miss_distinguishes_no_better_copy_from_nothing_allowed() {
        use crate::usenet::policy::QualityTier;

        let tracklist = [ExpectedTrack {
            track_number: 1,
            disc_number: 1,
            duration_seconds: Some(200.0),
            recording_mbid: None,
            title: Some("Alpha".to_owned()),
            release_track_mbid: None,
            isrcs: Vec::new(),
        }];
        let mp3_128 = SearchResult {
            username: "low-peer".to_owned(),
            filename: "M\\Album\\01 Alpha.mp3".to_owned(),
            parent_directory: String::new(),
            size: 3_000_000,
            extension: "mp3".to_owned(),
            bitrate: Some(128),
            bit_depth: None,
            sample_rate: Some(44_100),
            duration: Some(200.0),
            has_free_slot: true,
            upload_speed: 100_000,
            queue_length: 0,
        };
        let flac_hires = SearchResult {
            username: "hires-peer".to_owned(),
            filename: "M\\Album\\01 Alpha.flac".to_owned(),
            parent_directory: String::new(),
            size: 50_000_000,
            extension: "flac".to_owned(),
            bitrate: None,
            bit_depth: Some(24),
            sample_rate: Some(96_000),
            duration: Some(200.0),
            has_free_slot: true,
            upload_speed: 100_000,
            queue_length: 0,
        };
        let cd_only = DownloadPolicy {
            quality_recipe: serde_json::from_value(serde_json::json!([
                {"format": "flac", "quality": "cd"},
            ]))
            .expect("recipe"),
            ..DownloadPolicy::default()
        };
        let no_cooldown = std::collections::HashSet::new();
        let request = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: crate::edition::EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: Some(QualityTier::Mp3_320),
        };
        // Even though MP3 128 is outside the default band, it is also not an
        // upgrade over MP3 320, so miss reports NoBetterCopy (not NothingAllowed).
        let SoulseekMiss::Nothing { reason, .. } = miss(
            std::slice::from_ref(&mp3_128),
            request,
            &DownloadPolicy::default(),
            Reason::NoSource,
            NO_FOLDER,
        ) else {
            panic!("expected miss");
        };
        assert_eq!(reason, Reason::NoBetterCopy);

        // A genuine upgrade (24/96 FLAC) blocked by a CD-only recipe reports NothingAllowed.
        let SoulseekMiss::Nothing { reason, .. } = miss(
            &[mp3_128, flac_hires],
            request,
            &cd_only,
            Reason::NoSource,
            NO_FOLDER,
        ) else {
            panic!("expected miss");
        };
        assert_eq!(reason, Reason::NothingAllowed);
    }
}
