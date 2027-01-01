//! A download's plan: what it fetches beyond the task row's own columns.
//!
//! The plan is `download_tasks.plan_json`, written in the transaction
//! that creates the task (dispatch, a retry's successor) and in the one
//! that records the track's album or the release MusicBrainz redirected
//! to. Decoding is strict: an unknown field is an error, so a task whose
//! plan does not read waits instead of running as an empty plan. Every
//! field has a default, so `{}` is the empty plan of a plain download.

use serde::{Deserialize, Serialize};

use crate::edition::{EditionBasis, EditionMode};

/// The plan of one download task.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskPlan {
    /// The release the lists below belong to (after a MusicBrainz
    /// redirect, the id it redirected to). The lists are dropped when the
    /// row's asked release no longer answers to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_mbid: Option<String>,
    /// The release the row asked for when MusicBrainz answered it with
    /// `release_mbid`, so the asked id still answers to the lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirected_from: Option<String>,
    /// The release's tracklist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_tracks: Vec<ExpectedTrack>,
    /// The release's barcode, kept with its tracklist. Absent on a plan
    /// written before barcodes were kept, or when the release has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub barcode: Option<String>,
    /// For an album download: the only positions to fetch ("Get missing
    /// tracks"). Empty fetches the whole album.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub album_wanted: Vec<TrackPosition>,
    /// For an album download: the library copy it was fetched for, which
    /// the files join.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_album: Option<PlannedAlbum>,
    /// For a single-track download: the person chose to take the song from
    /// its album, so the album's track imports as the requested song when
    /// it is the right track.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub album_version: bool,
    /// For a single-track download: the album it was resolved to. The
    /// album's release, title and year are on the task row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_album: Option<TrackAlbum>,
    /// A person picked a candidate outside the quality band and confirmed
    /// it: the landing keeps its files whatever their quality, for the
    /// attempt that fetched that candidate only (its handle is `pinned`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quality_waived: bool,
    /// For an album download: no person chose `release_mbid`, so it is
    /// tried first and another release of the same release group is
    /// accepted. Never set with `planned_album`; absent means a pin.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub release_preferred: bool,
    /// Explicit edition-targeting mode. Absent on rows written before
    /// `EditionMode` existed, which resolve via [`Self::edition_mode`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edition_mode: Option<EditionMode>,
    /// Audio Health replacement targets fetched by this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_replace: Option<HealthReplacePlan>,
}

impl TaskPlan {
    /// Decode a stored plan, refusing unknown fields.
    pub fn decode(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// The stored form.
    pub fn encode(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Resolve the task's edition mode, preserving the hard pin guards for
    /// `planned_album` and a `details_release_mbid` the plan is not for, and
    /// falling back to legacy `release_preferred` / release presence when
    /// `edition_mode` is absent.
    pub fn edition_mode(&self, details_release_mbid: Option<&str>) -> EditionMode {
        let details = details_release_mbid
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let plan_rel = self
            .release_mbid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        // Hard pin guards (never overridden by a stale preference flag):
        if self.planned_album.is_some() {
            return EditionMode::Pinned;
        }
        if let Some(release) = details
            && !self.is_for(release)
        {
            return EditionMode::Pinned;
        }
        if let Some(mode) = self.edition_mode {
            return mode;
        }
        // Legacy row without edition_mode:
        if self.release_preferred {
            EditionMode::AnyOfGroup
        } else if details.is_some() || plan_rel.is_some() {
            EditionMode::Pinned
        } else {
            EditionMode::AnyOfGroup
        }
    }

    /// Whether this task fetches targeted Audio Health replacements.
    pub fn is_health_replace(&self) -> bool {
        self.health_replace
            .as_ref()
            .is_some_and(|plan| !plan.targets.is_empty())
    }

    /// What a retry carries over: the release and whether it is only a
    /// preference, the positions it asks for, the copy it is for and "Get
    /// it from the album". The tracklist with its barcode and a track's
    /// album are worked out again. A quality waiver is never
    /// carried over: it belongs to the pick a person confirmed.
    pub fn for_successor(&self) -> Self {
        let edition_mode = self.edition_mode;
        let release_preferred = match edition_mode {
            Some(mode) => mode == EditionMode::AnyOfGroup,
            None => self.release_preferred,
        };
        Self {
            release_mbid: self.release_mbid.clone(),
            redirected_from: self.redirected_from.clone(),
            album_wanted: self.album_wanted.clone(),
            planned_album: self.planned_album.clone(),
            album_version: self.album_version,
            release_preferred,
            edition_mode,
            health_replace: self.health_replace.clone(),
            ..Self::default()
        }
    }

    /// Whether the plan's lists belong to `release`: the plan's own
    /// release, or the one MusicBrainz redirected to it, compared without
    /// case.
    pub fn is_for(&self, release: &str) -> bool {
        [&self.release_mbid, &self.redirected_from]
            .into_iter()
            .flatten()
            .any(|held| held.trim().eq_ignore_ascii_case(release.trim()))
    }
}

/// One track from the task's exact edition, keyed by disc/position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedTrack {
    /// Position within the disc (1-based).
    pub track_number: i64,
    /// Disc number (1-based).
    #[serde(default = "default_disc")]
    pub disc_number: i64,
    /// Canonical length in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    /// Recording MBID for corroborating evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_mbid: Option<String>,
    /// Track title for corroborating evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Release-track MBID; makes attribution edition-specific.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_track_mbid: Option<String>,
    /// The recording's ISRCs, for matching a source's tracklist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isrcs: Vec<String>,
}

fn default_disc() -> i64 {
    1
}

/// One (disc, track) position on a release, both 1-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackPosition {
    /// Disc number.
    pub disc: u32,
    /// Position within the disc.
    pub track: u32,
}

/// The album a single-track download was resolved to. The track is
/// searched for as part of this album, and the landing checks it against
/// the plan's tracklist at `wanted` positions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackAlbum {
    /// Album artist, as searched.
    pub album_artist: String,
    /// Why this edition.
    pub basis: EditionBasis,
    /// Positions of the requested recording on the release.
    pub wanted: Vec<TrackPosition>,
}

/// The library copy an album download was fetched for, and its release as
/// the copy's identity row named it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedAlbum {
    pub album_id: String,
    pub release_mbid: String,
    /// The copy's files that are another version of a release track, to be
    /// replaced by this edition's version ("Replace tracks you have in
    /// another version"). Kept and dropped with the planned album.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replace: Vec<ReplaceVersion>,
}

/// One file of the copy and the release track whose version replaces it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplaceVersion {
    pub release_track_mbid: String,
    pub local_track_id: String,
}

/// Targeted Audio Health replacement targets for one task.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthReplacePlan {
    pub targets: Vec<HealthReplaceTarget>,
}

impl HealthReplacePlan {
    /// Distinct `(disc, track)` positions the remaining targets ask for.
    pub fn wanted_positions(&self) -> Vec<TrackPosition> {
        let mut wanted: Vec<TrackPosition> = Vec::new();
        for target in &self.targets {
            let position = TrackPosition {
                disc: target.disc,
                track: target.track,
            };
            if !wanted.contains(&position) {
                wanted.push(position);
            }
        }
        wanted
    }
}

/// One damaged library track to replace from a release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthReplaceTarget {
    pub local_track_id: String,
    pub disc: u32,
    pub track: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_track_mbid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_mbid: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::TaskPlan;

    fn round_trip(stored: &str) -> serde_json::Value {
        let plan = TaskPlan::decode(stored).expect("the stored plan decodes");
        serde_json::from_str(&plan.encode().expect("the plan encodes")).expect("encoded JSON")
    }

    fn json(text: &str) -> serde_json::Value {
        serde_json::from_str(text).expect("test JSON")
    }

    #[test]
    fn a_plan_keeps_its_barcode_and_isrcs_and_an_older_plan_still_reads() {
        let kept = r#"{"release_mbid":"rel","barcode":"888880520562","expected_tracks":[
            {"track_number":1,"disc_number":1,"isrcs":["USSM11200001","USSM11200002"]},
            {"track_number":2,"disc_number":1}]}"#;
        assert_eq!(round_trip(kept), json(kept));

        let older = r#"{"release_mbid":"rel","expected_tracks":[{"track_number":1}]}"#;
        assert_eq!(
            round_trip(older),
            json(
                r#"{"release_mbid":"rel","expected_tracks":[{"track_number":1,"disc_number":1}]}"#
            ),
            "an older plan reads with no barcode and no ISRCs, and writes none"
        );
    }

    #[test]
    fn a_successor_keeps_the_preference_but_not_the_waiver() {
        let plan = TaskPlan {
            release_mbid: Some("rel".to_owned()),
            release_preferred: true,
            edition_mode: Some(super::EditionMode::AnyOfGroup),
            quality_waived: true,
            ..TaskPlan::default()
        };
        let next = plan.for_successor();
        assert!(next.release_preferred);
        assert_eq!(next.edition_mode, Some(super::EditionMode::AnyOfGroup));
        assert!(!next.quality_waived);
        assert_eq!(next.release_mbid.as_deref(), Some("rel"));
    }

    #[tokio::test]
    async fn plan_json_legacy_decode_and_edition_mode_guards() {
        use super::{EditionMode, PlannedAlbum};
        use crate::db::AcquireDb;
        use crate::downloads::sql;
        use crate::downloads::store::{DownloadStore, NewTask, TaskDetails};

        // (a) Legacy rows without edition_mode:
        let legacy_pref = TaskPlan::decode(r#"{"release_mbid":"rel","release_preferred":true}"#)
            .expect("legacy preferred decodes");
        assert_eq!(legacy_pref.edition_mode(None), EditionMode::AnyOfGroup);
        assert_eq!(legacy_pref.edition_mode(Some("")), EditionMode::AnyOfGroup);
        assert_eq!(
            legacy_pref.edition_mode(Some("   ")),
            EditionMode::AnyOfGroup
        );
        assert_eq!(
            legacy_pref.edition_mode(Some("rel")),
            EditionMode::AnyOfGroup
        );

        let legacy_pin = TaskPlan::decode(r#"{"release_mbid":"rel"}"#).expect("legacy pin decodes");
        assert_eq!(legacy_pin.edition_mode(None), EditionMode::Pinned);
        assert_eq!(legacy_pin.edition_mode(Some("rel")), EditionMode::Pinned);

        let legacy_empty = TaskPlan::decode("{}").expect("empty legacy plan decodes");
        assert_eq!(legacy_empty.edition_mode(None), EditionMode::AnyOfGroup);
        assert_eq!(
            legacy_empty.edition_mode(Some("  ")),
            EditionMode::AnyOfGroup
        );
        assert_eq!(legacy_empty.edition_mode(Some("rel")), EditionMode::Pinned);

        // (b) Hard pin guards: planned_album and !is_for(details_release) ALWAYS win.
        let with_planned = TaskPlan {
            release_mbid: Some("rel".to_owned()),
            release_preferred: true,
            edition_mode: Some(EditionMode::AnyOfGroup),
            planned_album: Some(PlannedAlbum {
                album_id: "alb-1".to_owned(),
                release_mbid: "rel".to_owned(),
                replace: Vec::new(),
            }),
            ..TaskPlan::default()
        };
        assert_eq!(with_planned.edition_mode(None), EditionMode::Pinned);
        assert_eq!(with_planned.edition_mode(Some("rel")), EditionMode::Pinned);

        let stale_pref = TaskPlan {
            release_mbid: Some("rel-old".to_owned()),
            release_preferred: true,
            edition_mode: Some(EditionMode::AnyOfGroup),
            ..TaskPlan::default()
        };
        assert_eq!(
            stale_pref.edition_mode(Some("rel-other")),
            EditionMode::Pinned,
            "!is_for(details_release) must always return Pinned"
        );

        // (c) Explicit edition_mode round-trips under deny_unknown_fields.
        let with_mode =
            r#"{"release_mbid":"rel","release_preferred":true,"edition_mode":"any_of_group"}"#;
        assert_eq!(round_trip(with_mode), json(with_mode));
        let pinned_mode = r#"{"release_mbid":"rel","edition_mode":"pinned"}"#;
        assert_eq!(round_trip(pinned_mode), json(pinned_mode));

        // (d) QueueTask::from_row survives malformed plan_json without failing the list.
        let db = AcquireDb::scratch().expect("scratch db");
        db.add_user("u1", "Ada", "user").await.expect("user");
        db.write("test.seed_malformed", |tx| {
            let store = DownloadStore::new(tx);
            for (id, rel) in [("t-corrupt-pin", Some("rel-1")), ("t-corrupt-none", None)] {
                store
                    .insert_task(
                        &NewTask {
                            id: id.to_owned(),
                            user_id: "u1".to_owned(),
                            artist_name: "Artist".to_owned(),
                            album_title: "Album".to_owned(),
                            release_group_mbid: "rg-1".to_owned(),
                            origin: "user".to_owned(),
                            retry_count: 0,
                        },
                        1.0,
                    )
                    .expect("insert");
                if let Some(rel) = rel {
                    store
                        .set_task_details(
                            id,
                            &TaskDetails {
                                release_mbid: Some(rel.to_owned()),
                                ..TaskDetails::default()
                            },
                            1.0,
                        )
                        .expect("details");
                }
                tx.execute(
                    sql::SET_TASK_PLAN.text(),
                    rusqlite::params!["{not valid json", 1000i64, id],
                )?;
            }
            // Valid AnyOfGroup album row with a preferred plan.release_mbid.
            store
                .insert_task(
                    &NewTask {
                        id: "t-any-pref".to_owned(),
                        user_id: "u1".to_owned(),
                        artist_name: "Artist".to_owned(),
                        album_title: "Album".to_owned(),
                        release_group_mbid: "rg-2".to_owned(),
                        origin: "user".to_owned(),
                        retry_count: 0,
                    },
                    1.0,
                )
                .expect("insert any_of_group");
            store
                .set_task_plan(
                    "t-any-pref",
                    &TaskPlan {
                        release_mbid: Some("rel-pref".to_owned()),
                        release_preferred: true,
                        edition_mode: Some(EditionMode::AnyOfGroup),
                        ..TaskPlan::default()
                    },
                    1.0,
                )
                .expect("set any_of_group plan");
            // Track task row carrying a resolved release_mbid.
            store
                .insert_track_task(
                    &NewTask {
                        id: "t-track-rel".to_owned(),
                        user_id: "u1".to_owned(),
                        artist_name: "Artist".to_owned(),
                        album_title: "Album".to_owned(),
                        release_group_mbid: "rg-3".to_owned(),
                        origin: "user".to_owned(),
                        retry_count: 0,
                    },
                    "rec-1",
                    1.0,
                )
                .expect("insert track");
            store
                .set_task_details(
                    "t-track-rel",
                    &TaskDetails {
                        release_mbid: Some("rel-track".to_owned()),
                        ..TaskDetails::default()
                    },
                    1.0,
                )
                .expect("track details");
            Ok(())
        })
        .await
        .expect("seeded");
        let (corrupt_pin, corrupt_none, any_pref, track_rel) = db
            .db()
            .read("test.read_malformed", |conn| {
                let store = DownloadStore::new(conn);
                Ok::<_, droppedneedle_kernel::db::DbError>((
                    store
                        .queue_task("t-corrupt-pin")
                        .expect("queue_task survives bad json")
                        .expect("row exists"),
                    store
                        .queue_task("t-corrupt-none")
                        .expect("queue_task survives bad json")
                        .expect("row exists"),
                    store
                        .queue_task("t-any-pref")
                        .expect("queue_task reads valid any_of_group")
                        .expect("row exists"),
                    store
                        .queue_task("t-track-rel")
                        .expect("queue_task reads track task")
                        .expect("row exists"),
                ))
            })
            .await
            .expect("read");
        assert!(
            corrupt_pin.extras.edition_pinned,
            "corrupt plan_json with release_mbid falls back to pinned"
        );
        assert!(
            !corrupt_none.extras.edition_pinned,
            "corrupt plan_json without release_mbid falls back to unpinned"
        );
        assert!(
            !any_pref.extras.edition_pinned,
            "valid AnyOfGroup album row with preferred plan.release_mbid must not report edition_pinned"
        );
        assert!(
            !track_rel.extras.edition_pinned,
            "track row with release_mbid must not report edition_pinned"
        );
    }
}
