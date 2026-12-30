//! Subsonic info, lyrics, genres, user, scan, and similarity/discovery handlers.

use super::super::browse::validate_music_folder;
use super::super::error::{NOT_AUTHORIZED, NOT_FOUND, PARAM_MISSING, SubsonicError};
use super::super::ids::{IdKind, decode, decode_expect};
use super::super::models::{
    SAgent, SAlbumInfo, SArtistInfo, SChild, SCue, SCueLine, SLyrics, SLyricsLine, SScanStatus,
    SSimilarArtist, SSonicMatch, SStructuredLyrics, SUser, Wrap,
};
use super::super::picture::{INFO_SIZES, PictureKind};
use super::super::share::caller_may_share;
use super::super::views::{ViewTrack, iso, to_genre};
use super::super::{Ctx, Outcome};
use super::current_id;
use crate::library::SoundSeed;
use crate::subsonic::principal::CompatPrincipal;
use droppedneedle_library::tags::lyrics::{AgentRole, LyricsKind, LyricsTrack};

/// Login name, falling back to the display name in queue, bookmark and
/// user responses.
pub fn effective_username(user: &CompatPrincipal) -> String {
    if user.username().is_empty() {
        user.display_name().to_owned()
    } else {
        user.username().to_owned()
    }
}

/// Artist info: projected MBID or an empty string (else the raw mbid when
/// it looks like one) plus small/medium/large open picture links, and up
/// to `count` similar artists the library holds, from the similar-artists
/// answer Discover keeps (kept rows only: an artist with none has none,
/// and nothing is asked for). `includeNotPresent` is parsed and ignored:
/// an artist the library lacks has nothing to open.
pub async fn artist_info(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let mbid = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Artist)?;
    let mbid = current_id(ctx, IdKind::Artist, mbid).await?;
    let count = ctx
        .pint("count", Some(20), Some(0), Some(500))?
        .unwrap_or(20)
        .max(0) as usize;
    ctx.pbool("includeNotPresent", false)?;
    let (artist, _) = ctx
        .store
        .get_artist_with_albums(&mbid)
        .await
        .map_err(Ctx::store_err)?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Artist not found"))?;
    let music_brainz_id = if artist.provider_identity_projected {
        Some(artist.musicbrainz_artist_id.clone().unwrap_or_default())
    } else if artist.artist_mbid.contains('-') {
        Some(artist.artist_mbid.clone())
    } else {
        None
    };
    let [small, medium, large] = INFO_SIZES
        .map(|size| ctx.picture_link(PictureKind::Artist, &artist.artist_mbid, size, None));
    let id3 = ctx.endpoint_name == "getartistinfo2";
    let key = if id3 { "artistInfo2" } else { "artistInfo" };
    let similar = match artist
        .musicbrainz_artist_id
        .as_deref()
        .filter(|_| artist.provider_identity_projected && count > 0)
    {
        Some(artist_mbid) => ctx
            .store
            .similar_artists(artist_mbid, count)
            .await
            .map_err(Ctx::store_err)?,
        None => Vec::new(),
    };
    let similar_artist = similar
        .iter()
        .filter(|similar| similar.artist_mbid != artist.artist_mbid)
        .map(|similar| {
            if id3 {
                SSimilarArtist::Id3(ctx.artist_id3(similar))
            } else {
                SSimilarArtist::File(ctx.artist_file(similar))
            }
        })
        .collect();
    Outcome::keyed(
        key,
        SArtistInfo {
            biography: None,
            musicBrainzId: music_brainz_id,
            lastFmUrl: None,
            smallImageUrl: small,
            mediumImageUrl: medium,
            largeImageUrl: large,
            similarArtist: similar_artist,
        },
    )
}

/// Album info: projected MBID or an empty string (else the raw rg mbid)
/// plus sized open picture links.
pub async fn album_info(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let rg = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Album)?;
    let rg = current_id(ctx, IdKind::Album, rg).await?;
    let album = ctx
        .store
        .get_album(&rg)
        .await
        .map_err(Ctx::store_err)?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Album not found"))?;
    let [small, medium, large] = INFO_SIZES.map(|size| {
        ctx.picture_link(
            PictureKind::Album,
            &album.rg_mbid,
            size,
            album.cover_version.as_deref(),
        )
    });
    let music_brainz_id = if album.provider_identity_projected {
        Some(album.musicbrainz_album_id.clone().unwrap_or_default())
    } else {
        Some(album.rg_mbid.clone())
    };
    Outcome::keyed(
        "albumInfo",
        SAlbumInfo {
            notes: None,
            musicBrainzId: music_brainz_id,
            lastFmUrl: None,
            smallImageUrl: small,
            mediumImageUrl: medium,
            largeImageUrl: large,
        },
    )
}

/// Structured lyrics (extension songLyrics:1 and 2); no lyrics -> empty
/// list. Without `enhanced` the answer is songLyrics:1: the main track
/// only, lines with their starts. With it, the main track then each
/// translation and pronunciation, each with its kind, line ends and word
/// timing.
pub async fn lyrics_by_song_id(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let file_id = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Track)?;
    let enhanced = ctx.pbool("enhanced", false)?;
    let file_id = current_id(ctx, IdKind::Track, file_id).await?;
    let track = ctx
        .store
        .get_track(&file_id)
        .await
        .map_err(Ctx::store_err)?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Song not found"))?;
    let lyrics = ctx
        .store
        .get_lyrics(&file_id)
        .await
        .map_err(Ctx::store_err)?;
    let mut values = Vec::new();
    if let Some(lyrics) = lyrics {
        let layers = if enhanced {
            lyrics.layers.as_slice()
        } else {
            &[]
        };
        for lyrics_track in std::iter::once(&lyrics.main).chain(layers) {
            values.push(SStructuredLyrics {
                displayArtist: (!track.artist_name.is_empty()).then(|| track.artist_name.clone()),
                displayTitle: (!track.title.is_empty()).then(|| track.title.clone()),
                ..structured_lyrics(lyrics_track, enhanced)
            });
        }
    }
    Outcome::keyed("lyricsList", Wrap("structuredLyrics", values))
}

/// One lyrics track as a `structuredLyrics` entry. Under `enhanced`: its
/// kind, each line's end when it has a start, and its cue lines when it
/// is synced, with the agents they name. OpenSubsonic requires a start on
/// every line of a synced set (Music Assistant 2.10.13 drops its whole
/// track sync on one without), so a synced set with a line that has none
/// goes out unsynced, with no times and no cue lines.
fn structured_lyrics(lyrics: &LyricsTrack, enhanced: bool) -> SStructuredLyrics {
    let all_timed = lyrics.lines().iter().all(|line| line.start_ms().is_some());
    let timed = !lyrics.synced() || all_timed;
    let synced = lyrics.synced() && all_timed;
    let line = lyrics
        .lines()
        .iter()
        .map(|line| SLyricsLine {
            value: line.text().to_owned(),
            start: line.start_ms().filter(|_| timed),
            end: line
                .start_ms()
                .and(line.end_ms())
                .filter(|_| enhanced && timed),
        })
        .collect();
    let mut cue_lines = Vec::new();
    if enhanced && synced {
        for (index, line) in lyrics.lines().iter().enumerate() {
            for cue_line in line.cue_lines() {
                let (start, end) = cue_line.span(line.end_ms());
                let value = cue_line.text();
                cue_lines.push(SCueLine {
                    index,
                    agentId: cue_line
                        .agent()
                        .and_then(|agent| lyrics.agents().get(agent))
                        .map(|agent| agent.id().to_owned()),
                    start,
                    end,
                    value: value.to_owned(),
                    cue: cue_line
                        .cues()
                        .iter()
                        .map(|cue| SCue {
                            start: cue.start_ms(),
                            end: cue.end_ms(),
                            value: value
                                .get(cue.byte_start()..=cue.byte_end())
                                .unwrap_or_default()
                                .to_owned(),
                            byteStart: cue.byte_start(),
                            byteEnd: cue.byte_end(),
                        })
                        .collect(),
                });
            }
        }
    }
    let agents = if cue_lines.is_empty() {
        Vec::new()
    } else {
        lyrics
            .agents()
            .iter()
            .map(|agent| SAgent {
                id: agent.id().to_owned(),
                role: agent_role(agent.role()),
                name: agent.name().map(str::to_owned),
            })
            .collect()
    };
    SStructuredLyrics {
        kind: enhanced.then(|| lyrics_kind(lyrics.kind())),
        lang: lyrics.lang().unwrap_or("und").to_owned(),
        synced,
        line,
        agents,
        cueLine: cue_lines,
        displayArtist: None,
        displayTitle: None,
    }
}

/// A lyrics track's kind as songLyrics:2 spells it.
fn lyrics_kind(kind: LyricsKind) -> &'static str {
    match kind {
        LyricsKind::Main => "main",
        LyricsKind::Translation => "translation",
        LyricsKind::Pronunciation => "pronunciation",
    }
}

/// An agent's role as songLyrics:2 spells it.
fn agent_role(role: AgentRole) -> &'static str {
    match role {
        AgentRole::Main => "main",
        AgentRole::Voice => "voice",
        AgentRole::Bg => "bg",
        AgentRole::Group => "group",
    }
}

/// Legacy flat lyrics: exact title (+artist) match, deterministic by
/// file id; a miss renders an empty value (not an error).
pub async fn lyrics(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let artist = ctx.p("artist")?;
    let title = ctx.p("title")?.unwrap_or_default();
    if title.is_empty() {
        return Err(SubsonicError::missing("title"));
    }
    let tracks = ctx
        .store
        .get_tracks_by_title(&title)
        .await
        .map_err(Ctx::store_err)?;
    let mut candidates: Vec<_> = tracks
        .into_iter()
        .filter(|track| track.title.to_lowercase() == title.to_lowercase())
        .collect();
    if let Some(artist) = artist.as_deref() {
        candidates.retain(|track| track.artist_name.to_lowercase() == artist.to_lowercase());
    }
    if candidates.is_empty() {
        return Outcome::keyed(
            "lyrics",
            SLyrics {
                artist: artist.unwrap_or_default(),
                title,
                value: String::new(),
            },
        );
    }
    candidates.sort_by(|a, b| a.file_id.cmp(&b.file_id));
    let track = &candidates[0];
    let lyrics = ctx
        .store
        .get_lyrics(&track.file_id)
        .await
        .map_err(Ctx::store_err)?;
    let value = lyrics
        .map(|lyrics| {
            lyrics
                .main
                .lines()
                .iter()
                .map(|line| line.text())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    Outcome::keyed(
        "lyrics",
        SLyrics {
            artist: track.artist_name.clone(),
            title: track.title.clone(),
            value,
        },
    )
}

/// An empty list under `key`, its items named `item`: podcasts and
/// internet radio, which the server does not keep. Music Assistant syncs
/// both and logs a failed step on the unknown-method 404.
pub async fn nothing_kept(key: &'static str, item: &'static str) -> Result<Outcome, SubsonicError> {
    Outcome::keyed(key, Wrap(item, Vec::<SChild>::new()))
}

/// Genre list.
pub async fn genres(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let genres = ctx.store.get_genres().await.map_err(Ctx::store_err)?;
    Outcome::keyed(
        "genres",
        Wrap("genre", genres.iter().map(to_genre).collect::<Vec<_>>()),
    )
}

/// Songs of a genre page.
pub async fn songs_by_genre(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    validate_music_folder(&ctx.params)?;
    let genre = ctx.p("genre")?.unwrap_or_default();
    if genre.is_empty() {
        return Err(SubsonicError::missing("genre"));
    }
    let count = ctx
        .pint("count", Some(10), Some(1), Some(500))?
        .unwrap_or(10)
        .max(1) as usize;
    let offset = ctx
        .pint("offset", Some(0), Some(0), Some(2_147_483_647))?
        .unwrap_or(0)
        .max(0) as usize;
    let tracks = ctx
        .store
        .get_songs_by_genre(&genre, count, offset)
        .await
        .map_err(Ctx::store_err)?;
    Outcome::keyed(
        "songsByGenre",
        Wrap(
            "song",
            tracks
                .iter()
                .map(|track| ctx.child(track))
                .collect::<Vec<_>>(),
        ),
    )
}

/// Caller user object; the `username` param is required but ignored.
pub async fn user(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    if ctx.p("username")?.unwrap_or_default().is_empty() {
        return Err(SubsonicError::missing("username"));
    }
    let caller = ctx.user()?;
    Outcome::keyed(
        "user",
        SUser::caller(
            effective_username(caller),
            caller.is_admin(),
            ctx.settings.download_access.admits(caller.role()),
            caller_may_share(ctx.settings, caller.role()),
            ctx.settings.transcode_max_bitrate_kbps,
        ),
    )
}

/// Scan status. Before the first finished scan the three keys about the
/// last one are left out: Navidrome 0.62.0 leaves `scanType` and
/// `elapsedTime` out then (`omitempty` in `responses.ScanStatus`) and
/// sends a zero date for `lastScan`, which would not be true here.
pub async fn scan_status(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let status = ctx.store.scan_status().await.map_err(Ctx::store_err)?;
    let last = status.last.as_ref();
    Outcome::keyed(
        "scanStatus",
        SScanStatus {
            scanning: status.scanning,
            count: Some(status.count),
            folderCount: Some(status.folder_count),
            lastScan: last.and_then(|last| iso(Some(last.finished_at))),
            scanType: last.map(|last| last.kind.clone()),
            elapsedTime: last.and_then(|last| last.elapsed_nanos),
        },
    )
}

/// Start a scan (admin-only -> 50).
pub async fn start_scan(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    if !ctx.user()?.is_admin() {
        return Err(SubsonicError::new(
            NOT_AUTHORIZED,
            "Administrator role is required to start a scan",
        ));
    }
    ctx.store.start_scan().await.map_err(Ctx::store_err)?;
    Outcome::keyed(
        "scanStatus",
        SScanStatus {
            scanning: true,
            count: Some(0),
            ..SScanStatus::default()
        },
    )
}

/// Top songs: the artist name must match exactly (case-insensitive),
/// else 70.
pub async fn top_songs(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let artist = ctx.p("artist")?.unwrap_or_default();
    if artist.is_empty() {
        return Err(SubsonicError::missing("artist"));
    }
    let count = ctx
        .pint("count", Some(50), Some(1), Some(500))?
        .unwrap_or(50)
        .max(1) as usize;
    let artists = ctx
        .store
        .get_artists(10, 0, Some(&artist))
        .await
        .map_err(Ctx::store_err)?;
    if !artists
        .iter()
        .any(|item| item.name.to_lowercase() == artist.to_lowercase())
    {
        return Err(SubsonicError::new(NOT_FOUND, "Artist not found"));
    }
    let user_id = ctx.user()?.user_id().to_owned();
    let tracks = ctx
        .store
        .get_top_songs(&artist, &user_id, count)
        .await
        .map_err(Ctx::store_err)?;
    Outcome::keyed(
        "topSongs",
        Wrap(
            "song",
            tracks
                .iter()
                .map(|track| ctx.child(track))
                .collect::<Vec<_>>(),
        ),
    )
}

/// Similar songs for an artist, album or song id (shared by both
/// spellings). While the sound engine answers apps, the library's tracks
/// that sound like the song, the album's tracks or some of the artist's,
/// in a station's walking order. Otherwise, or when nothing sounds near
/// enough, an album or song stands for its album artist (a song without
/// one, for its own artist) and the artist's tracks answer; Music
/// Assistant sends a song id for track radio.
pub async fn similar_songs_query(ctx: &Ctx<'_>) -> Result<Vec<ViewTrack>, SubsonicError> {
    let (kind, internal) = decode(&ctx.p("id")?.unwrap_or_default())?;
    let internal = current_id(ctx, kind, internal).await?;
    let mbid = similar_seed_artist(ctx, kind, &internal).await?;
    let count = ctx
        .pint("count", Some(50), Some(1), Some(500))?
        .unwrap_or(50)
        .max(1) as usize;
    if ctx
        .store
        .get_artist_with_albums(&mbid)
        .await
        .map_err(Ctx::store_err)?
        .is_none()
    {
        return Err(SubsonicError::new(NOT_FOUND, "Artist not found"));
    }
    let user_id = ctx.user()?.user_id().to_owned();
    let seed = match kind {
        IdKind::Track => Some(SoundSeed::Track(&internal)),
        IdKind::Album => Some(SoundSeed::Album(&internal)),
        IdKind::Artist => Some(SoundSeed::Artist(&internal)),
        IdKind::Playlist | IdKind::SmartPlaylist | IdKind::Jam | IdKind::Genre => None,
    };
    if let Some(seed) = seed {
        let found = ctx
            .store
            .sound_similar(seed, count)
            .await
            .map_err(Ctx::store_err)?;
        if !found.is_empty() {
            return Ok(found);
        }
    }
    ctx.store
        .get_similar_songs(&mbid, &user_id, count)
        .await
        .map_err(Ctx::store_err)
}

/// The artist a getSimilarSongs id stands for; 70 for any other kind of
/// id, or one that names nothing.
async fn similar_seed_artist(
    ctx: &Ctx<'_>,
    kind: IdKind,
    internal: &str,
) -> Result<String, SubsonicError> {
    let not_found = || SubsonicError::new(NOT_FOUND, "Artist not found");
    match kind {
        IdKind::Artist => Ok(internal.to_owned()),
        IdKind::Album => ctx
            .store
            .get_album(internal)
            .await
            .map_err(Ctx::store_err)?
            .and_then(|album| album.artist_mbid)
            .ok_or_else(not_found),
        IdKind::Track => ctx
            .store
            .get_tracks_in_order(&[internal.to_owned()])
            .await
            .map_err(Ctx::store_err)?
            .into_iter()
            .next()
            .and_then(|track| track.album_artist_mbid.or(track.artist_mbid))
            .ok_or_else(not_found),
        IdKind::Playlist | IdKind::SmartPlaylist | IdKind::Jam | IdKind::Genre => Err(
            SubsonicError::new(NOT_FOUND, "Expected an artist, album or song id"),
        ),
    }
}

/// The song a sonicSimilarity parameter names, as it is now; 10 when it
/// is missing, 70 for another kind of id or a song the library does not
/// hold.
async fn sonic_song(ctx: &Ctx<'_>, key: &str) -> Result<String, SubsonicError> {
    let raw = ctx
        .p(key)?
        .ok_or_else(|| SubsonicError::code_only(PARAM_MISSING))?;
    let internal = decode_expect(&raw, IdKind::Track)?;
    let internal = current_id(ctx, IdKind::Track, internal).await?;
    if ctx
        .store
        .get_tracks_in_order(std::slice::from_ref(&internal))
        .await
        .map_err(Ctx::store_err)?
        .is_empty()
    {
        return Err(SubsonicError::new(NOT_FOUND, "Song not found"));
    }
    Ok(internal)
}

/// `matches` as `sonicMatch` entries, in order.
async fn sonic_matches(
    ctx: &Ctx<'_>,
    matches: Vec<crate::sound::Match>,
) -> Result<Outcome, SubsonicError> {
    let ids: Vec<String> = matches.iter().map(|found| found.track_id.clone()).collect();
    let tracks: std::collections::HashMap<String, ViewTrack> = ctx
        .store
        .get_tracks_in_order(&ids)
        .await
        .map_err(Ctx::store_err)?
        .into_iter()
        .map(|track| (track.file_id.clone(), track))
        .collect();
    let entries: Vec<SSonicMatch> = matches
        .iter()
        .filter_map(|found| {
            Some(SSonicMatch {
                entry: ctx.child(tracks.get(&found.track_id)?),
                similarity: found.similarity,
            })
        })
        .collect();
    Outcome::keyed("sonicMatch", entries)
}

/// OpenSubsonic `getSonicSimilarTracks` (extension `sonicSimilarity` 1):
/// up to `count` (10) library songs that sound like `id`, nearest first.
/// Served only while the sound engine answers apps; otherwise a plain 404
/// as for an unknown method. A song with no sound yet answers none.
pub async fn sonic_similar_tracks(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    if !ctx.store.sound().serves().await {
        return Ok(Outcome::NotServed);
    }
    let song = sonic_song(ctx, "id").await?;
    let count = ctx
        .pint("count", Some(10), Some(1), Some(500))?
        .unwrap_or(10) as usize;
    let user_id = ctx.user()?.user_id().to_owned();
    let matches = ctx
        .store
        .sound()
        .nearest(&user_id, &song, count)
        .await
        .map_err(Ctx::store_err)?
        .unwrap_or_default();
    sonic_matches(ctx, matches).await
}

/// The most songs one `findSonicPath` answers, whatever `count` asks: each
/// step scans every sound.
const PATH_MOST: i64 = 100;

/// OpenSubsonic `findSonicPath` (extension `sonicSimilarity` 1): up to
/// `count` (25, at most [`PATH_MOST`]) library songs leading from `startSongId` to `endSongId` by
/// how they sound, the start first and the end last, each with how alike
/// it sounds to the start. Served only while the sound engine answers
/// apps. Either end with no sound yet answers the two ends alone.
pub async fn find_sonic_path(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    if !ctx.store.sound().serves().await {
        return Ok(Outcome::NotServed);
    }
    let start = sonic_song(ctx, "startSongId").await?;
    let end = sonic_song(ctx, "endSongId").await?;
    let count = ctx
        .pint("count", Some(25), Some(2), Some(500))?
        .unwrap_or(25)
        .min(PATH_MOST) as usize;
    let user_id = ctx.user()?.user_id().to_owned();
    let matches = match ctx
        .store
        .sound()
        .path(&user_id, &start, &end, count)
        .await
        .map_err(Ctx::store_err)?
    {
        Some(matches) => matches,
        None => {
            let mut ends = vec![start.clone()];
            if end != start {
                ends.push(end.clone());
            }
            ends.into_iter()
                .map(|track_id| crate::sound::Match {
                    similarity: if track_id == start { 1.0 } else { 0.0 },
                    track_id,
                })
                .collect()
        }
    };
    sonic_matches(ctx, matches).await
}

/// Similar songs (ID3 key).
pub async fn similar_songs2(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let tracks = similar_songs_query(ctx).await?;
    Outcome::keyed(
        "similarSongs2",
        Wrap(
            "song",
            tracks
                .iter()
                .map(|track| ctx.child(track))
                .collect::<Vec<_>>(),
        ),
    )
}

/// Similar songs (file key).
pub async fn similar_songs(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let tracks = similar_songs_query(ctx).await?;
    Outcome::keyed(
        "similarSongs",
        Wrap(
            "song",
            tracks
                .iter()
                .map(|track| ctx.child(track))
                .collect::<Vec<_>>(),
        ),
    )
}
