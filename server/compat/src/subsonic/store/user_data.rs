//! Subsonic store user data and operational actions: playlists, favorites,
//! ratings, playback reports, queues, bookmarks, lyrics, scans, art, and transcode.

use crate::library::{CompatError, ImageBytes};
use crate::playback::Reporter;
use crate::subsonic::advanced;
use crate::subsonic::ids::IdKind;
use crate::subsonic::records::{
    BookmarkRecord, ClientInfo, LastScan, NowPlayingRow, PlaylistDetail, PlaylistEntry,
    PlaylistRecord, PlaylistSummary, QueueState, ScanStatusData, TranscodeDecisionData,
};
use crate::subsonic::views::ViewTrack;
use droppedneedle_catalog::collections::smart_playlists::app::{
    AppSmartPlaylist, AppSmartPlaylists,
};
use droppedneedle_catalog::local::view::LibraryView;
use droppedneedle_library::scan::Counter;
use droppedneedle_library::scan::models::{ScanKind, ScanRequest, ScanTrigger};
use droppedneedle_library::scan::store::ScanStoreError;
use droppedneedle_library::tags::lyrics::Lyrics;

use super::{SubsonicStore, entry, kind_name, rated_kind, record, saved_record, scan_kind_name};

impl SubsonicStore {
    /// Saved smart playlists, as apps see them.
    pub fn smart(&self) -> &AppSmartPlaylists {
        &self.library.smart
    }

    /// Cover of a saved smart playlist the caller owns, tiled like an
    /// ordinary playlist's; `None` when it is not theirs or has no cover.
    pub async fn smart_cover(
        &self,
        view: &LibraryView,
        id: &str,
    ) -> Result<Option<ImageBytes>, CompatError> {
        self.library.smart_cover(view, id).await
    }

    /// The playlists the user may read, with streamable counts (#181).
    /// `owner_name` is the owner's chosen name, the only one another user
    /// may see; the owner's own reads use their username. Also returns
    /// the caller's saved smart playlists when the Connect Apps switch is
    /// on.
    pub async fn get_all_playlists(
        &self,
    ) -> Result<(Vec<PlaylistSummary>, Vec<AppSmartPlaylist>), CompatError> {
        let playlists = self.library.playlists(self.view()?).await?;
        let summaries = playlists
            .shared
            .iter()
            .map(|visible| PlaylistSummary {
                record: record(visible),
                is_owner: visible.is_owner,
                can_edit: visible.can_edit(),
                owner_name: visible.row.owner_listed_name.clone().unwrap_or_default(),
                song_count: visible.row.streamable_count as i64,
                duration: visible.row.streamable_duration.round() as i64,
            })
            .collect();
        Ok((summaries, playlists.smart))
    }

    /// The chosen name of the owner of a playlist that is someone else's
    /// and the user may read, empty when they chose none; None when it is
    /// the user's own or they may not read it.
    pub async fn other_owner_name(
        &self,
        playlist_id: &str,
        user_id: &str,
    ) -> Result<Option<String>, CompatError> {
        Ok(self
            .library
            .playlist(user_id, playlist_id)
            .await?
            .filter(|visible| !visible.is_owner)
            .map(|visible| visible.row.owner_listed_name.unwrap_or_default()))
    }

    /// Playlist detail, or None. `owner_name` is as in `get_all_playlists`.
    pub async fn get_playlist_with_tracks(
        &self,
        playlist_id: &str,
        user_id: &str,
    ) -> Result<Option<PlaylistDetail>, CompatError> {
        let Some(visible) = self.library.playlist(user_id, playlist_id).await? else {
            return Ok(None);
        };
        let tracks = self
            .library
            .playlist_entries(user_id, playlist_id)
            .await?
            .into_iter()
            .map(entry)
            .collect();
        Ok(Some(PlaylistDetail {
            record: record(&visible),
            tracks,
            is_owner: visible.is_owner,
            can_edit: visible.can_edit(),
            owner_name: visible.row.owner_listed_name.clone().unwrap_or_default(),
        }))
    }

    /// Entries of a playlist the user may change the songs of, in order;
    /// None when they may not.
    pub async fn get_playlist_tracks(
        &self,
        playlist_id: &str,
        user_id: &str,
    ) -> Result<Option<Vec<PlaylistEntry>>, CompatError> {
        Ok(self
            .library
            .editable_entries(user_id, playlist_id)
            .await?
            .map(|entries| entries.into_iter().map(entry).collect()))
    }

    /// Create a playlist holding the library files `file_ids`, as one
    /// write. Nothing is read back.
    pub async fn create_playlist(
        &self,
        name: &str,
        user_id: &str,
        file_ids: &[String],
    ) -> Result<PlaylistRecord, CompatError> {
        let saved = self
            .library
            .create_playlist(user_id, name, file_ids)
            .await?;
        Ok(saved_record(saved))
    }

    /// Rewrite a playlist's `served` entries (those the app was shown) as
    /// the library files `file_ids` and, when `name` is given, rename it,
    /// as one write. Nothing is read back.
    pub async fn replace_playlist(
        &self,
        playlist_id: &str,
        user_id: &str,
        name: Option<&str>,
        served: Vec<String>,
        file_ids: &[String],
    ) -> Result<PlaylistRecord, CompatError> {
        let saved = self
            .library
            .replace_playlist(user_id, playlist_id, name, served, file_ids)
            .await?;
        Ok(saved_record(saved))
    }

    /// Rename a playlist.
    pub async fn update_playlist(
        &self,
        playlist_id: &str,
        user_id: &str,
        name: &str,
    ) -> Result<(), CompatError> {
        self.library
            .rename_playlist(user_id, playlist_id, name)
            .await
    }

    /// Flip playlist visibility.
    pub async fn set_playlist_public(
        &self,
        playlist_id: &str,
        user_id: &str,
        public: bool,
    ) -> Result<(), CompatError> {
        self.library
            .set_playlist_public(user_id, playlist_id, public)
            .await
    }

    /// Remove entries by entry id.
    pub async fn remove_playlist_tracks(
        &self,
        playlist_id: &str,
        user_id: &str,
        entry_ids: &[String],
    ) -> Result<(), CompatError> {
        self.library
            .remove_entries(user_id, playlist_id, entry_ids)
            .await
    }

    /// Append library files to a playlist, as one write.
    pub async fn add_playlist_files(
        &self,
        playlist_id: &str,
        file_ids: &[String],
        user_id: &str,
    ) -> Result<(), CompatError> {
        self.library.add_files(user_id, playlist_id, file_ids).await
    }

    /// Delete a playlist.
    pub async fn delete_playlist(
        &self,
        playlist_id: &str,
        user_id: &str,
    ) -> Result<(), CompatError> {
        self.library.delete_playlist(user_id, playlist_id).await
    }

    /// Cover bytes + content type of a playlist the user may read: the
    /// uploaded one, else one made from its tracks. None when there is
    /// neither or the playlist is not theirs to read.
    pub async fn playlist_cover(
        &self,
        playlist_id: &str,
        user_id: &str,
    ) -> Result<Option<ImageBytes>, CompatError> {
        self.library.playlist_cover(user_id, playlist_id).await
    }

    /// Star or unstar targets.
    pub async fn apply_favorites(
        &self,
        user_id: &str,
        targets: &[(IdKind, String)],
        add: bool,
    ) -> Result<(), CompatError> {
        let targets = targets
            .iter()
            .map(|(kind, id)| (kind_name(*kind).to_owned(), id.clone()))
            .collect::<Vec<_>>();
        self.library.set_favorites(user_id, &targets, add).await
    }

    /// Starred (internal id, starred unix seconds) for a kind.
    pub async fn list_favorites(
        &self,
        user_id: &str,
        kind: IdKind,
    ) -> Result<Vec<(String, i64)>, CompatError> {
        self.library.favorite_ids(user_id, kind_name(kind)).await
    }

    /// Set the user's rating of an artist, album or track, 1 to 5, or
    /// clear it with 0.
    pub async fn set_rating(
        &self,
        user_id: &str,
        kind: IdKind,
        id: &str,
        rating: u8,
    ) -> Result<(), CompatError> {
        let kind = rated_kind(kind).ok_or(CompatError::NotFound)?;
        self.library.set_rating(user_id, kind, id, rating).await
    }

    /// Record a scrobble.
    pub async fn scrobble(
        &self,
        file_id: &str,
        user_id: &str,
        _client: Option<&str>,
        played_at: Option<f64>,
        _user_name: &str,
    ) -> Result<(), CompatError> {
        if !self.playback.scrobble(file_id, user_id, played_at) {
            tracing::warn!(
                file_id,
                "compat scrobble was refused by the playback service"
            );
        }
        Ok(())
    }

    /// Record now-playing presence.
    pub async fn now_playing(
        &self,
        file_id: &str,
        user_id: &str,
        client: Option<&str>,
        _user_name: &str,
    ) -> Result<(), CompatError> {
        self.playback
            .now_playing(Reporter::Subsonic, file_id, user_id, client, None, false);
        Ok(())
    }

    /// Current presence rows.
    pub async fn compat_now_playing(&self) -> Result<Vec<NowPlayingRow>, CompatError> {
        Ok(self.playback.compat_rows())
    }

    /// Record a playback report (extension playbackReport:1).
    #[allow(clippy::too_many_arguments)]
    pub async fn report_playback(
        &self,
        file_id: &str,
        user_id: &str,
        _user_name: &str,
        client: &str,
        position_ms: i64,
        state: &str,
        ignore_scrobble: bool,
    ) -> Result<(), CompatError> {
        if !self.playback.report_playback(
            file_id,
            user_id,
            client,
            state,
            position_ms,
            ignore_scrobble,
        ) {
            tracing::warn!(file_id, state, "compat playback report was refused");
        }
        if state != "stopped" {
            let report = droppedneedle_catalog::jam::AppReport {
                track_id: file_id.to_owned(),
                position_ms: (state != "starting").then_some(position_ms),
                playing: state != "paused",
            };
            if let Err(error) = self.jams().app_plays(user_id, client, report).await {
                tracing::warn!(%error, "jam could not take app playback report");
            }
        }
        Ok(())
    }

    /// Saved play queue.
    pub async fn get_play_queue(&self, user_id: &str) -> Result<QueueState, CompatError> {
        Ok(self.queues.get_queue(user_id).await?)
    }

    /// Replace the saved play queue; when it was saved, unix milliseconds.
    pub async fn replace_play_queue(
        &self,
        user_id: &str,
        file_ids: &[String],
        current_index: Option<usize>,
        position_ms: i64,
        changed_by_client: &str,
    ) -> Result<i64, CompatError> {
        let now_ms = self.users.clock.now_ms();
        self.queues
            .replace_queue(
                user_id,
                file_ids,
                current_index,
                position_ms,
                changed_by_client,
                now_ms,
            )
            .await?;
        Ok(now_ms)
    }

    /// Bookmarks for the user.
    pub async fn list_bookmarks(&self, user_id: &str) -> Result<Vec<BookmarkRecord>, CompatError> {
        Ok(self.queues.list_bookmarks(user_id).await?)
    }

    /// Create or update a bookmark.
    pub async fn upsert_bookmark(
        &self,
        user_id: &str,
        file_id: &str,
        position_ms: i64,
        comment: &str,
    ) -> Result<(), CompatError> {
        Ok(self
            .queues
            .upsert_bookmark(
                user_id,
                file_id,
                position_ms,
                comment,
                self.users.clock.now_ms(),
            )
            .await?)
    }

    /// Delete a bookmark.
    pub async fn delete_bookmark(&self, user_id: &str, file_id: &str) -> Result<(), CompatError> {
        Ok(self.queues.delete_bookmark(user_id, file_id).await?)
    }

    /// Lyrics for a track, or None. The caller's online lookups are
    /// capped, as every player app's are.
    pub async fn get_lyrics(&self, file_id: &str) -> Result<Option<Lyrics>, CompatError> {
        match &self.caller {
            Some(user_id) => self.library.app_lyrics(file_id, user_id).await,
            None => self.library.lyrics(file_id).await,
        }
    }

    /// Avatar bytes + content type, or None.
    pub async fn resolve_avatar(&self, user_id: &str) -> Result<Option<ImageBytes>, CompatError> {
        self.users
            .avatars
            .load(user_id)
            .await
            .map_err(|error| CompatError::Internal(format!("avatar load failed: {error:?}")))
    }

    /// Whether a scan runs, the library's size and the last finished scan.
    pub async fn scan_status(&self) -> Result<ScanStatusData, CompatError> {
        let (tracks, folder_count) = self.library.playable_counts().await?;
        let current = self.scan.coordinator.current();
        let scanning = !current.is_empty();
        let count = if scanning {
            current
                .iter()
                .map(|run| run.counters.get(Counter::Inspected))
                .sum()
        } else {
            tracks
        };
        let store = self.scan.scan_store.clone();
        let last = tokio::task::spawn_blocking(move || store.list_history(1, None))
            .await
            .map_err(|error| CompatError::Internal(format!("scan history task: {error}")))?
            .map_err(|error| match error {
                ScanStoreError::Busy { .. } => CompatError::Busy(format!("scan history: {error}")),
                error => CompatError::Internal(format!("scan history: {error}")),
            })?
            .into_iter()
            .next()
            .and_then(|run| {
                let finished_at = run.terminal_at?;
                Some(LastScan {
                    finished_at: finished_at as i64,
                    kind: scan_kind_name(run.kind).to_owned(),
                    elapsed_nanos: run
                        .started_at
                        .map(|started_at| ((finished_at - started_at).max(0.0) * 1e9) as i64)
                        .filter(|nanos| *nanos > 0),
                })
            });
        Ok(ScanStatusData {
            scanning,
            count,
            folder_count,
            last,
        })
    }

    /// Start a scan (admin gate lives in the handler).
    pub async fn start_scan(&self) -> Result<(), CompatError> {
        let registry = self.scan.core.live_registry();
        let outcome = self.scan.coordinator.request_run(&ScanRequest {
            kind: ScanKind::Incremental,
            trigger: ScanTrigger::Subsonic,
            scopes: registry.scheduled_root_scopes(),
            requested_by_user_id: self.caller.clone(),
            policy_revision: registry.fingerprint().to_owned(),
        });
        if let Err(error) = outcome {
            tracing::warn!(?error, "subsonic scan request was not admitted");
        }
        Ok(())
    }

    /// Release-group cover bytes + content type for a size bucket, or None.
    pub async fn release_group_cover(
        &self,
        rg_mbid: &str,
        bucket: &str,
    ) -> Result<Option<ImageBytes>, CompatError> {
        self.library.album_cover(rg_mbid, Some(bucket)).await
    }

    /// Artist image bytes + content type for a pixel size, or None.
    pub async fn artist_image(
        &self,
        artist_mbid: &str,
        px: Option<i64>,
    ) -> Result<Option<ImageBytes>, CompatError> {
        let px = px.and_then(|value| u32::try_from(value).ok());
        let bucket = px.map_or_else(|| "500".to_owned(), |px| px.to_string());
        self.library.artist_cover(artist_mbid, px, &bucket).await
    }

    /// Advanced transcode decision for a client description.
    pub async fn advanced_decide(
        &self,
        track: &ViewTrack,
        client: &ClientInfo,
        user_id: &str,
    ) -> Result<TranscodeDecisionData, CompatError> {
        let settings = self.settings.subsonic();
        let policy = advanced::Policy {
            transcoding_enabled: settings.transcoding_enabled,
            ffmpeg_available: settings.ffmpeg_available,
            max_bitrate_kbps: settings.transcode_max_bitrate_kbps,
        };
        let decision = advanced::negotiate(track, client, policy);
        let mut answer = decision.answer;
        answer.transcode_params = decision.grant.and_then(|grant| {
            advanced::seal(
                &self.crypto,
                user_id,
                &track.file_id,
                grant,
                self.now() as i64,
            )
        });
        Ok(answer)
    }

    /// Decode signed transcode params: (direct, out format, bitrate kbps).
    pub async fn decode_transcode_params(
        &self,
        params: &str,
        user_id: &str,
        file_id: &str,
    ) -> Result<(bool, Option<String>, Option<i64>), CompatError> {
        // Forged, expired or foreign parameters grant nothing.
        Ok(
            advanced::open(&self.crypto, params, user_id, file_id, self.now() as i64)
                .unwrap_or((false, None, None)),
        )
    }
}
