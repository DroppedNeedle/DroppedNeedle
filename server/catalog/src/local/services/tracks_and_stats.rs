//! Track listing, smart-playlist reads, library stats, genres, decades,
//! suggestions, lyrics, membership, upgrade status, and track resolution.

use std::collections::{HashMap, HashSet};

use crate::local::LibraryDeps;
use crate::local::edition_tracks::{self, AlbumTracks, group_tracks};
use crate::local::models::{
    AlbumFormatCount, AlbumFormatCounts, AlbumPage, DecadeShelf, DecadesResponse, FormatMode,
    GenreView, GenresResponse, HeldTracks, LetterIndex, LibraryAlbumStatus,
    LibraryMembershipRequest, LibraryMembershipResponse, LibraryStatusTrack, ListPageQuery,
    LyricAgentRole, LyricAgentView, LyricCueLineView, LyricLayerKind, LyricLayerView, LyricLine,
    LyricWordView, LyricsView, RecentQuery, ResolveTracksRequest, ResolveTracksResponse,
    ResolvedTrack, StatsView, SuggestionReason, SuggestionTrack, SuggestionsQuery,
    SuggestionsResponse, TrackListPage, TrackQuery, TrackView,
};
use crate::local::rules::TrackRuleGroup;
use crate::local::rules::list::smart_page_start;
use crate::local::rules::sql::SmartSort;
use crate::local::sql;
use crate::local::stores::{
    After, KeyedPage, StoreError, TrackFilter, TrackRecord, TrackRulesFilter, TrackSort,
    UpgradePolicy,
};
use crate::local::view::LibraryView;
use crate::local::view::marks::{nearest, owned_places};

use super::views::{
    LibraryFailure, album_page, check_decade, clean_formats, clean_q, descending, favorites_of,
    letter_index, list_order, next_cursor, page, page_play_stats, rating_bound, start_with_clock,
    track_albums_missing_art, track_sort, track_views, track_views_for,
};

/// The track list's filter, checked.
fn track_filter(
    query: &TrackQuery,
    user_id: &str,
    now_ms: i64,
    sound_enabled: bool,
) -> Result<TrackFilter, LibraryFailure> {
    let rules = match query.rule_group.as_deref() {
        None => None,
        Some(raw) => Some(TrackRulesFilter {
            user_id: user_id.to_owned(),
            group: TrackRuleGroup::parse_query(raw).map_err(LibraryFailure::InvalidInput)?,
            now_ms,
            sound_enabled,
        }),
    };
    Ok(TrackFilter {
        q: clean_q(query.q.as_deref()),
        album_id: query.album_id.clone(),
        artist_id: query.artist_id.clone(),
        genre: clean_q(query.genre.as_deref()),
        formats: clean_formats(query.formats.as_deref(), None),
        without_formats: query.format_mode == Some(FormatMode::Without),
        lossless: query.lossless,
        rating: rating_bound(query.rating, query.rating_mode, user_id)?,
        favorites_of: favorites_of(query.favorites, user_id),
        rules,
    })
}

/// The track list's letter index for its filters and sort: by title,
/// artist or album, else no letters.
pub async fn track_letters(
    deps: &LibraryDeps,
    view: &LibraryView,
    query: &TrackQuery,
) -> Result<LetterIndex, LibraryFailure> {
    let filter = track_filter(
        query,
        view.user_id(),
        deps.clock.now_ms(),
        deps.sound_analysis_enabled(),
    )?;
    let sort = track_sort(query.sort, filter.favorites_of.is_some());
    if !matches!(
        sort,
        TrackSort::Title | TrackSort::Artist | TrackSort::Album
    ) {
        return Ok(letter_index(Vec::new(), false));
    }
    let counts = deps.catalog.track_letters(view, &filter, sort).await?;
    Ok(letter_index(counts, descending(query.order, false)))
}

/// One page of the view's streamable tracks.
pub async fn list_tracks(
    deps: &LibraryDeps,
    view: &LibraryView,
    paging: &ListPageQuery,
    query: &TrackQuery,
    include_play_stats: bool,
    server_plays_admin: Option<&droppedneedle_auth::Admin>,
) -> Result<TrackListPage, LibraryFailure> {
    let (limit, _) = page(paging.limit, None, 50, 500)?;
    let user_id = view.user_id();
    let now_ms = deps.clock.now_ms();
    let mut filter = track_filter(query, user_id, now_ms, deps.sound_analysis_enabled())?;
    let favorites = filter.favorites_of.is_some();
    let sort = track_sort(query.sort, favorites);
    if sort == TrackSort::ServerPlays && server_plays_admin.is_none() {
        return Err(LibraryFailure::Forbidden(
            "Server play totals are restricted to administrators.".to_owned(),
        ));
    }
    let descending = descending(query.order, sort == TrackSort::Favorited);
    let rule_tag = filter
        .rules
        .as_ref()
        .map(|rules| format!("/rg:{}", rules.group.canonical_hash()))
        .unwrap_or_default();
    let order = list_order(
        format!("tracks/{sort:?}/{descending}{rule_tag}"),
        favorites,
        view,
    );
    let uses_clock = filter.rules.as_ref().is_some_and(|r| r.group.uses_clock());
    let (after, snapshot_at, pinned_at) = start_with_clock(
        paging,
        &order,
        sql::track_keys(sort, descending).len(),
        sort == TrackSort::Random,
        uses_clock,
        now_ms,
    )?;
    if let Some(rules) = &mut filter.rules {
        rules.now_ms = snapshot_at;
    }
    let page = deps
        .catalog
        .list_tracks(view, &filter, sort, descending, limit, &after)
        .await?;
    let ids: Vec<String> = page.items.iter().map(|record| record.id.clone()).collect();
    let server_plays = if let Some(admin) = server_plays_admin {
        Some(crate::local::play_totals::track_totals(deps, admin, ids.clone()).await?)
    } else {
        None
    };
    let play_stats = if include_play_stats {
        Some(page_play_stats(deps, user_id, "track", ids).await?)
    } else {
        None
    };
    Ok(TrackListPage {
        server_plays,
        play_stats,
        items: track_views_for(deps, view, page.items, true).await?,
        total: page.total,
        next: next_cursor(order, &after, pinned_at, page.next),
    })
}

/// One page of streamable tracks matching an already-parsed [`TrackRuleGroup`],
/// used directly by saved smart playlists without re-serializing JSON.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn list_smart_tracks(
    deps: &LibraryDeps,
    view: &LibraryView,
    rule_group: &TrackRuleGroup,
    now_ms: i64,
    sort: SmartSort,
    descending: bool,
    limit: u64,
    after: Option<String>,
    seed: Option<u32>,
) -> Result<TrackListPage, LibraryFailure> {
    let filter = TrackFilter {
        rules: Some(TrackRulesFilter {
            user_id: view.user_id().to_owned(),
            group: rule_group.clone(),
            now_ms,
            sound_enabled: deps.sound_analysis_enabled(),
        }),
        ..Default::default()
    };
    let paging = ListPageQuery {
        limit: Some(limit as i64),
        after,
        seed,
        ..Default::default()
    };
    let (order, after) = smart_page_start(&paging, sort, descending, &rule_group.canonical_hash())?;
    let page = deps
        .catalog
        .list_rule_tracks(view, &filter, sort, descending, limit, &after)
        .await?;
    Ok(TrackListPage {
        server_plays: None,
        play_stats: None,
        items: track_views_for(deps, view, page.items, true).await?,
        total: page.total,
        next: next_cursor(order, &after, None, page.next),
    })
}

/// The caller's library totals, favorite counts, lossless track count and
/// play count, then the server's review queue, unidentified albums and last
/// finished scan, which are work on the one set of files.
pub async fn stats(deps: &LibraryDeps, view: &LibraryView) -> Result<StatsView, LibraryFailure> {
    let (record, (albums, artists, tracks)) = deps.catalog.stats_and_favorites(view).await?;
    let extras = deps.catalog.stats_extras().await?;
    let your_plays = deps.catalog.user_play_count(view.user_id()).await?;
    let lossless_tracks = record
        .format_breakdown
        .iter()
        .filter(|(fmt, _)| LOSSLESS_FORMATS.contains(&fmt.to_ascii_lowercase().as_str()))
        .map(|(_, count)| *count)
        .sum();
    Ok(StatsView {
        total_albums: record.total_albums,
        total_artists: record.total_artists,
        total_tracks: record.total_tracks,
        total_size_bytes: record.total_size_bytes,
        format_breakdown: record.format_breakdown,
        lossless_tracks,
        your_plays,
        favorite_albums: albums,
        favorite_artists: artists,
        favorite_tracks: tracks,
        review_count: extras.review_count,
        guess_count: extras.guess_count,
        not_found_count: extras.not_found_count,
        looks_wrong_count: extras.looks_wrong_count,
        check_count: extras.check_count,
        local_only_count: extras.local_only_count,
        last_scan_at: extras.last_scan_at,
    })
}

/// Newest albums first, capped.
pub async fn recently_added(
    deps: &LibraryDeps,
    view: &LibraryView,
    query: &RecentQuery,
) -> Result<AlbumPage, LibraryFailure> {
    let (limit, _) = page(query.limit, None, 20, 50)?;
    let items = deps.catalog.recently_added(view, limit).await?;
    let page = KeyedPage {
        total: items.len() as u64,
        items,
        next: None,
    };
    album_page(deps, view, String::new(), &After::default(), page).await
}

/// How many albums each primary format has, over the view's album list.
pub async fn album_format_counts(
    deps: &LibraryDeps,
    view: &LibraryView,
) -> Result<AlbumFormatCounts, LibraryFailure> {
    let counts = deps.catalog.album_format_counts(view).await?;
    Ok(AlbumFormatCounts {
        items: counts
            .into_iter()
            .map(|(format, album_count)| AlbumFormatCount {
                format,
                album_count,
            })
            .collect(),
    })
}

/// The view's genres by descending track count, name tiebreak.
pub async fn genres(
    deps: &LibraryDeps,
    view: &LibraryView,
) -> Result<GenresResponse, LibraryFailure> {
    let records = deps.catalog.genres(view).await?;
    Ok(GenresResponse {
        items: records
            .into_iter()
            .map(|record| GenreView {
                name: record.name,
                track_count: record.track_count,
                album_count: record.album_count,
            })
            .collect(),
    })
}

/// Decade shelves, oldest first. Only decades the shelf filter accepts
/// are listed, so a `0` year tag never shows a card that opens empty.
pub async fn decades(
    deps: &LibraryDeps,
    view: &LibraryView,
) -> Result<DecadesResponse, LibraryFailure> {
    let records = deps.catalog.decades(view).await?;
    Ok(DecadesResponse {
        items: records
            .iter()
            .filter(|record| check_decade(Some(record.decade)).is_ok())
            .map(|record| DecadeShelf {
                decade: record.decade,
                label: format!("{}s", record.decade),
                album_count: record.album_count,
                cover_album_id: record.cover_album_id.clone(),
            })
            .collect(),
    })
}

/// Deal up to `limit` distinct picks across shuffled import-order windows,
/// random Surprise, and optional Same era, reading the chosen rows once.
pub(crate) async fn deal_suggestions(
    catalog: &crate::local::store::LocalCatalog,
    view: &LibraryView,
    limit: u64,
    decade: Option<i64>,
) -> Result<Vec<(TrackRecord, SuggestionReason)>, StoreError> {
    use crate::discover::queue::select::Shuffler;
    use SuggestionReason::{Recent, Rediscover, SameEra, Surprise};

    let mut raw = catalog.suggestion_pools(view, limit, decade).await?;
    let mut shuffler = Shuffler::random();
    shuffler.shuffle(&mut raw[0]);
    shuffler.shuffle(&mut raw[1]);
    let mut iters = raw.map(Vec::into_iter);
    let reasons = [Recent, Rediscover, Surprise, SameEra];
    let (mut seen, mut chosen, target) = (HashSet::new(), Vec::new(), limit as usize);
    for _ in 0..target {
        for (reason, iter) in reasons.into_iter().zip(&mut iters) {
            if chosen.len() < target
                && let Some(id) = iter.find(|id| seen.insert(id.clone()))
            {
                chosen.push((id, reason));
            }
        }
    }
    let ids: Vec<String> = chosen.iter().map(|(id, _)| id.clone()).collect();
    let mut by_id = catalog.tracks_for_ids(&ids).await?;
    Ok(chosen
        .into_iter()
        .filter_map(|(id, r)| by_id.remove(&id).map(|t| (t, r)))
        .collect())
}

/// Maximum acoustic `by_ear` picks prepended to Crate suggestions.
const BY_EAR_SUGGESTIONS: usize = 3;

/// Acoustically close tracks from the caller's own sound index for Crate
/// `by_ear` suggestions. Degrades cleanly to empty when sound analysis is off,
/// the seed is unanalysed, or the sound index is unavailable.
async fn by_ear_suggestions(
    deps: &LibraryDeps,
    view: &LibraryView,
    seed_track_id: &str,
    cap: usize,
) -> Vec<(TrackRecord, SuggestionReason)> {
    let seed = seed_track_id.trim();
    if seed.is_empty() || cap == 0 || !deps.sound_analysis_enabled() {
        return Vec::new();
    }
    let user_id = view.user_id();
    let now_ms = deps.clock.now_ms();
    let skips =
        match crate::discover::skips::SkipProfile::load(deps.catalog.db(), user_id, now_ms).await {
            Ok(skips) => skips,
            Err(error) => {
                tracing::warn!(%error, "by_ear suggestions skipped: skip profile read failed");
                return Vec::new();
            }
        };
    let feedback =
        match crate::discover::feedback::Feedback::load(deps.catalog.db(), user_id, now_ms).await {
            Ok(feedback) => feedback,
            Err(error) => {
                tracing::warn!(%error, "by_ear suggestions skipped: feedback read failed");
                return Vec::new();
            }
        };
    let scope = if view.kind() == crate::local::models::LibraryViewKind::Server {
        droppedneedle_library::sound::SoundViewScope::Server
    } else {
        droppedneedle_library::sound::SoundViewScope::Mine
    };
    let seed_owned = seed.to_owned();
    let want = cap.min(BY_EAR_SUGGESTIONS);
    let feedback_for_cpu = feedback.clone();
    let picked_ids = match deps
        .sound
        .query_index_for_user(user_id, scope, move |index, allow| {
            let Some(seed_track) = index.track(&seed_owned) else {
                return Vec::new();
            };
            let seed_album_idx = seed_track.album_idx;
            // Close `Keep::Mine` seed-visibility leak: never query neighbours of an album
            // hidden from the caller's own library view.
            if scope == droppedneedle_library::sound::SoundViewScope::Mine
                && !allow.allows_track(seed_track)
            {
                return Vec::new();
            }
            index
                .similar_in(&seed_owned, allow, want * 3, &|track| {
                    track.album_idx == seed_album_idx
                        || skips.is_rested(&track.track_id)
                        || feedback_for_cpu.hides_artist(index.track_artist_mbid(track))
                })
                .unwrap_or_default()
                .into_iter()
                .map(|hit| hit.track_id)
                .collect::<Vec<String>>()
        })
        .await
    {
        Ok(Some(ids)) => ids,
        Ok(None) => return Vec::new(),
        Err(error) => {
            tracing::warn!(%error, "by_ear suggestions skipped: sound search failed");
            return Vec::new();
        }
    };
    if picked_ids.is_empty() {
        return Vec::new();
    }
    let mut by_id = match deps.catalog.tracks_for_ids(&picked_ids).await {
        Ok(by_id) => by_id,
        Err(error) => {
            tracing::warn!(%error, "by_ear suggestions skipped: track hydration failed");
            return Vec::new();
        }
    };
    picked_ids
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .filter(|track| {
            !feedback.hides_album(
                track.release_group_mbid.as_deref(),
                track.artist_mbid.as_deref(),
            )
        })
        .take(want)
        .map(|track| (track, SuggestionReason::ByEar))
        .collect()
}

/// Reason-tagged track suggestions, pools interleaved.
pub async fn suggestions(
    deps: &LibraryDeps,
    view: &LibraryView,
    query: &SuggestionsQuery,
) -> Result<SuggestionsResponse, LibraryFailure> {
    let (limit, _) = page(query.limit, None, 12, 40)?;
    let decade = check_decade(query.decade)?;
    let target = limit as usize;
    let mut picked = match query.seed_track_id.as_deref() {
        Some(seed_id) => by_ear_suggestions(deps, view, seed_id, target).await,
        None => Vec::new(),
    };
    let mut seen: HashSet<String> = picked.iter().map(|(t, _)| t.id.clone()).collect();
    if let Some(seed_id) = query.seed_track_id.as_deref().map(str::trim)
        && !seed_id.is_empty()
    {
        seen.insert(seed_id.to_owned());
    }
    if picked.len() < target {
        let rest = deal_suggestions(&deps.catalog, view, limit, decade).await?;
        for (track, reason) in rest {
            if picked.len() >= target {
                break;
            }
            if seen.insert(track.id.clone()) {
                picked.push((track, reason));
            }
        }
    }
    let (records, reasons): (Vec<_>, Vec<_>) = picked.into_iter().unzip();
    let missing = track_albums_missing_art(deps, &records).await?;
    let items = records.into_iter().zip(reasons).map(|(r, reason)| {
        let miss = missing.contains(&r.album_id);
        SuggestionTrack::from((r, reason, miss))
    });
    Ok(SuggestionsResponse {
        items: items.collect(),
    })
}

fn ms_to_secs(ms: i64) -> f64 {
    ms as f64 / 1000.0
}

fn map_agent_role(role: droppedneedle_library::tags::lyrics::AgentRole) -> LyricAgentRole {
    match role {
        droppedneedle_library::tags::lyrics::AgentRole::Main => LyricAgentRole::Main,
        droppedneedle_library::tags::lyrics::AgentRole::Voice => LyricAgentRole::Voice,
        droppedneedle_library::tags::lyrics::AgentRole::Bg => LyricAgentRole::Bg,
        droppedneedle_library::tags::lyrics::AgentRole::Group => LyricAgentRole::Group,
    }
}

/// Slice a cue line's text on valid UTF-8 character boundaries into ordered
/// word and gap segments so spaces and punctuation are preserved and byte
/// offsets never leak across the wire to UTF-16 callers.
fn slice_cue_words(cue_line: &droppedneedle_library::tags::lyrics::CueLine) -> Vec<LyricWordView> {
    let text = cue_line.text();
    let mut words = Vec::with_capacity(cue_line.cues().len() * 2);
    let mut cursor = 0_usize;

    for cue in cue_line.cues() {
        let start = cue.byte_start();
        let Some(end) = cue.byte_end().checked_add(1) else {
            continue;
        };
        if start < cursor {
            continue;
        }
        let Some(slice) = text.get(start..end) else {
            continue;
        };
        let cue_start = ms_to_secs(cue.start_ms());
        let cue_end = ms_to_secs(cue.end_ms());
        if start > cursor
            && let Some(gap) = text.get(cursor..start)
            && !gap.is_empty()
        {
            let gap_time = words
                .last()
                .map_or(cue_start, |prev: &LyricWordView| prev.end_seconds);
            words.push(LyricWordView {
                text: gap.to_owned(),
                start_seconds: gap_time,
                end_seconds: gap_time,
            });
        }
        words.push(LyricWordView {
            text: slice.to_owned(),
            start_seconds: cue_start,
            end_seconds: cue_end,
        });
        cursor = end;
    }

    if !words.is_empty()
        && cursor < text.len()
        && let Some(tail) = text.get(cursor..)
        && !tail.is_empty()
    {
        let tail_time = words.last().map_or(0.0, |prev| prev.end_seconds);
        words.push(LyricWordView {
            text: tail.to_owned(),
            start_seconds: tail_time,
            end_seconds: tail_time,
        });
    }

    words
}

fn map_lyric_line(
    line: &droppedneedle_library::tags::lyrics::LyricLine,
    agent_count: usize,
) -> LyricLine {
    let cue_lines = line
        .cue_lines()
        .iter()
        .filter_map(|cue_line| {
            let words = slice_cue_words(cue_line);
            (!words.is_empty()).then(|| LyricCueLineView {
                agent: cue_line.agent().filter(|&idx| idx < agent_count),
                text: cue_line.text().to_owned(),
                words,
            })
        })
        .collect();
    LyricLine {
        text: line.text().to_owned(),
        start_seconds: line.start_ms().map(ms_to_secs),
        end_seconds: line.end_ms().map(ms_to_secs),
        cue_lines,
    }
}

/// Stored lyrics for one track. Unknown tracks, unstreamable tracks, and
/// tracks without stored lyrics are all 404.
pub async fn lyrics(deps: &LibraryDeps, track_id: &str) -> Result<LyricsView, LibraryFailure> {
    let track = deps
        .catalog
        .get_track(track_id)
        .await?
        .ok_or(LibraryFailure::NotFound)?;
    let doc = deps
        .lyrics
        .get(&track.id)
        .await?
        .ok_or(LibraryFailure::NotFound)?;
    let main = &doc.main;
    let agent_count = main.agents().len();
    let lines: Vec<LyricLine> = main
        .lines()
        .iter()
        .map(|line| map_lyric_line(line, agent_count))
        .collect();
    let has_cues = lines.iter().any(|line| !line.cue_lines.is_empty());
    let agents = if has_cues {
        main.agents()
            .iter()
            .map(|agent| LyricAgentView {
                id: agent.id().to_owned(),
                role: map_agent_role(agent.role()),
                name: agent.name().map(str::to_owned),
            })
            .collect()
    } else {
        Vec::new()
    };
    let layers = doc
        .layers
        .iter()
        .filter_map(|layer| {
            let kind = match layer.kind() {
                droppedneedle_library::tags::lyrics::LyricsKind::Translation => {
                    LyricLayerKind::Translation
                }
                droppedneedle_library::tags::lyrics::LyricsKind::Pronunciation => {
                    LyricLayerKind::Pronunciation
                }
                droppedneedle_library::tags::lyrics::LyricsKind::Main => return None,
            };
            let layer_lines: Vec<LyricLine> = layer
                .lines()
                .iter()
                .map(|line| map_lyric_line(line, 0))
                .collect();
            (!layer_lines.is_empty()).then(|| LyricLayerView {
                kind,
                lang: layer.lang().map(str::to_owned),
                lines: layer_lines,
            })
        })
        .collect();
    Ok(LyricsView {
        text: main
            .lines()
            .iter()
            .map(|line| line.text())
            .collect::<Vec<_>>()
            .join("\n"),
        is_synced: main.synced(),
        lines,
        agents,
        layers,
    })
}

/// Most album ids one membership check accepts.
const MEMBERSHIP_MAX_IDS: usize = 500;

/// Most positions one track resolution answers.
const RESOLVE_MAX_ITEMS: usize = 200;

/// Which asked album ids the library holds and which have an open request.
/// Ids are trimmed, lowercased and de-duplicated before the cap applies.
pub async fn membership(
    deps: &LibraryDeps,
    view: &LibraryView,
    request: &LibraryMembershipRequest,
) -> Result<LibraryMembershipResponse, LibraryFailure> {
    let mut seen = HashSet::new();
    let ids: Vec<String> = request
        .album_ids
        .iter()
        .map(|id| id.trim().to_lowercase())
        .filter(|id| !id.is_empty() && seen.insert(id.clone()))
        .collect();
    if ids.len() > MEMBERSHIP_MAX_IDS {
        return Err(LibraryFailure::InvalidInput(format!(
            "Library membership accepts at most {MEMBERSHIP_MAX_IDS} album ids."
        )));
    }
    if ids.is_empty() {
        return Ok(LibraryMembershipResponse {
            owned_ids: Vec::new(),
            places: Vec::new(),
            requested_ids: Vec::new(),
            held_tracks: Vec::new(),
        });
    }
    let asked: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let keep = |found: HashSet<String>| {
        let mut kept: Vec<String> = found
            .into_iter()
            .filter(|id| asked.contains(id.as_str()))
            .collect();
        kept.sort();
        kept
    };
    let owned = deps.catalog.owned_albums(&ids).await?;
    let requested = deps.catalog.requested_albums(&ids).await?;
    let owners = deps.catalog.group_owners(&ids).await?;
    let owned_ids = keep(owned);
    let places = owned_places(deps, view, &owned_ids, &owners).await?;
    Ok(LibraryMembershipResponse {
        owned_ids,
        places,
        requested_ids: keep(requested),
        held_tracks: held_tracks(deps, owners).await?,
    })
}

/// What the library holds of each release group (lowercase) among `owners`,
/// over every album that owns it, as [`group_tracks`] adds them.
async fn held_tracks(
    deps: &LibraryDeps,
    owners: Vec<(String, String)>,
) -> Result<Vec<HeldTracks>, LibraryFailure> {
    let mut albums: Vec<String> = owners.iter().map(|(album, _)| album.clone()).collect();
    albums.sort_unstable();
    albums.dedup();
    let tracks = edition_tracks::album_tracks(&deps.catalog, &deps.releases, &albums).await?;
    let mut by_group: HashMap<String, Vec<AlbumTracks>> = HashMap::new();
    for (album, group) in owners {
        if let Some(album) = tracks.get(&album) {
            by_group.entry(group).or_default().push(*album);
        }
    }
    let mut held: Vec<HeldTracks> = by_group
        .into_iter()
        .filter_map(|(id, owners)| {
            let tracks = group_tracks(&owners)?;
            Some(HeldTracks {
                id,
                held: tracks.held,
                expected: tracks.expected,
            })
        })
        .collect();
    held.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(held)
}

/// Lossless containers/codecs by canonical label.
pub(crate) const LOSSLESS_FORMATS: [&str; 7] = ["flac", "alac", "wav", "aiff", "aif", "ape", "wv"];

/// MP4-family containers: lossless only with bit-depth evidence (ALAC),
/// otherwise lossy AAC on the bitrate bands.
const MP4_FORMATS: [&str; 3] = ["m4a", "mp4", "mov"];

/// Quality tier of one file, the same reading the acquisition side uses:
/// lossless containers, then lossy bitrate bands whatever the codec.
pub fn tier_for(format: &str, bit_rate_kbps: Option<i64>, bit_depth: Option<i64>) -> &'static str {
    let format = format.trim().trim_start_matches('.').to_lowercase();
    if LOSSLESS_FORMATS.contains(&format.as_str())
        || (MP4_FORMATS.contains(&format.as_str()) && bit_depth.is_some())
    {
        return "lossless";
    }
    match bit_rate_kbps.unwrap_or(0) {
        rate if rate >= 320 => "mp3_320",
        rate if rate >= 256 => "mp3_256",
        rate if rate >= 192 => "mp3_192",
        _ => "low",
    }
}

/// True when upgrades are on and `tier` ranks below a known cutoff tier.
pub(super) fn below_cutoff(tier: &str, policy: &UpgradePolicy) -> bool {
    let Some(cutoff) = policy.quality_cutoff.as_deref() else {
        return false;
    };
    let rank = |label: &str| droppedneedle_kernel::runtime_config::sections::tier_rank(label);
    policy.upgrade_allowed
        && rank(cutoff).is_some_and(|cutoff_rank| rank(tier).unwrap_or(0) < cutoff_rank)
}

/// What the library holds for one album: by local id or alias, else the
/// `Pick::Shown` leader copy holding the MusicBrainz release group (or
/// release). Each track carries its quality tier and whether it sits below
/// the upgrade cutoff. An album the library lacks answers `in_library: false`.
pub async fn album_status(
    deps: &LibraryDeps,
    view: &LibraryView,
    identifier: &str,
) -> Result<LibraryAlbumStatus, LibraryFailure> {
    let identifier = identifier.trim();
    if identifier.is_empty() {
        return Err(LibraryFailure::InvalidInput(
            "album id must not be blank".to_owned(),
        ));
    }
    let album_ids = deps.catalog.status_albums(identifier).await?;
    // `status_albums` places the `Pick::Shown` leader copy first; load only
    // the first copy that still holds indexed tracks so sibling copies never
    // inflate `track_count` or bleed `below_cutoff` into the shown copy.
    let mut album_id = album_ids.first().cloned();
    let mut records = Vec::new();
    for id in &album_ids {
        let copy_tracks = deps
            .catalog
            .album_tracks_batch(std::slice::from_ref(id))
            .await?;
        if !copy_tracks.is_empty() {
            album_id = Some(id.clone());
            records = copy_tracks;
            break;
        }
    }
    let policy = UpgradePolicy::read(&deps.upgrade_policy);
    let tracks: Vec<LibraryStatusTrack> = track_views(deps, view, records)
        .await?
        .into_iter()
        .map(|track| {
            let tier = tier_for(&track.format, track.bit_rate, track.bit_depth);
            LibraryStatusTrack {
                current_tier: tier.to_owned(),
                below_cutoff: below_cutoff(tier, &policy),
                track,
            }
        })
        .collect();
    Ok(LibraryAlbumStatus {
        in_library: !tracks.is_empty(),
        place: nearest(tracks.iter().map(|status| status.track.place)),
        album_id,
        track_count: tracks.len() as u64,
        tracks,
    })
}

/// The track `id` names now, over an alias. Unknown and unplayable tracks
/// are 404.
pub async fn track(
    deps: &LibraryDeps,
    view: &LibraryView,
    id: &str,
) -> Result<TrackView, LibraryFailure> {
    let Some(record) = deps.catalog.get_track(id).await? else {
        return Err(LibraryFailure::NotFound);
    };
    let track = track_views(deps, view, vec![record])
        .await?
        .pop()
        .ok_or(LibraryFailure::NotFound)?;
    if view.is_restricted() && track.place != crate::local::models::LibraryPlace::Yours {
        return Err(LibraryFailure::NotFound);
    }
    Ok(track)
}

/// Resolve track positions (album id, disc, track) to playable local
/// files, for lists like an artist's top songs. Positions without an album
/// or track number, albums the library lacks, and MusicBrainz ids several
/// local albums hold all answer unresolved. Two lookups serve the whole
/// batch whatever its size.
pub async fn resolve_tracks(
    deps: &LibraryDeps,
    request: &ResolveTracksRequest,
) -> Result<ResolveTracksResponse, LibraryFailure> {
    let asked = &request.items[..request.items.len().min(RESOLVE_MAX_ITEMS)];
    let mut items: Vec<ResolvedTrack> = asked
        .iter()
        .map(|item| ResolvedTrack {
            release_group_mbid: item.release_group_mbid.clone(),
            disc_number: item.disc_number,
            track_number: item.track_number,
            source: None,
            track_source_id: None,
            stream_url: None,
            format: None,
            duration: None,
        })
        .collect();
    let identifiers: Vec<String> = asked
        .iter()
        .filter(|item| item.track_number.is_some())
        .filter_map(|item| item.release_group_mbid.clone())
        .filter(|id| !id.trim().is_empty())
        .collect();
    if identifiers.is_empty() {
        return Ok(ResolveTracksResponse { items });
    }
    let canonical = deps.catalog.resolve_albums(&identifiers).await?;
    let mut album_ids: Vec<String> = canonical.values().cloned().collect();
    album_ids.sort();
    album_ids.dedup();
    if album_ids.is_empty() {
        return Ok(ResolveTracksResponse { items });
    }
    let tracks = deps.catalog.album_tracks_batch(&album_ids).await?;
    // First file wins per position: albums sort by disc, track, then id.
    let mut by_position: std::collections::HashMap<(&str, i64, i64), &TrackRecord> =
        std::collections::HashMap::new();
    for track in &tracks {
        by_position
            .entry((
                track.album_id.as_str(),
                track.disc_number,
                track.track_number,
            ))
            .or_insert(track);
    }
    for (item, answer) in asked.iter().zip(items.iter_mut()) {
        let (Some(identifier), Some(track_number)) =
            (item.release_group_mbid.as_ref(), item.track_number)
        else {
            continue;
        };
        let Some(album_id) = canonical.get(identifier) else {
            continue;
        };
        let disc = item.disc_number.unwrap_or(1);
        if let Some(track) = by_position.get(&(album_id.as_str(), disc, track_number)) {
            answer.source = Some("local".to_owned());
            answer.track_source_id = Some(track.id.clone());
            answer.stream_url = Some(format!("/api/v3/stream/local/{}", track.id));
            answer.format = Some(track.format.clone());
            answer.duration = track.duration_seconds;
        }
    }
    Ok(ResolveTracksResponse { items })
}
