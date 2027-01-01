//! MusicBrainz `/ws/2/url` Spotify album proof: one batched lookup per pass
//! for the album links MusicBrainz keeps from open.spotify.com album pages.

use std::collections::{BTreeSet, HashMap};

use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_providers::cache::{CacheKey, Fetched, Source};
use droppedneedle_providers::musicbrainz::models::Relation;
use droppedneedle_providers::musicbrainz::{
    Criticality, MAX_URL_BATCH, is_valid_mbid, normalize_mb_id,
};
use droppedneedle_providers::{ProviderError, RequestPriority};

use super::matching::{credited_various_artists, kind_of};
use super::{
    AlbumResolver, GroupKind, ISRC_POLICY, RESOLVE_POLICY, cache_group_kind, spotify_id_from_url,
};

impl AlbumResolver {
    /// The release group of each Spotify album id proven by the links
    /// MusicBrainz keeps from its Spotify album page: either one release
    /// group linked directly, or one release group among at most five linked
    /// releases, all agreeing on the same group. Ambiguous links, missing
    /// linked releases and releases without a group resolve to none.
    ///
    /// Serves each id from `metadata-cache.db` (30 days fresh / 24 hours
    /// miss under [`ISRC_POLICY`], keyed separately from the positive-only
    /// `spotify_album_id` proof) before dialing out, batches uncached ids by
    /// [`MAX_URL_BATCH`] (25) via `/ws/2/url?resource=...`, and checks
    /// `cancel` before each batch (returning `Ok(None)` when cancelled).
    /// Positive hits, cached or fresh, are also written to `spotify_album_id`
    /// for [`RESOLVE_POLICY`]'s fresh TTL so URL-proven albums stay proven for
    /// the full 30-day URL TTL; negative misses only to `spotify_album_url`.
    ///
    /// # Errors
    ///
    /// A MusicBrainz failure, or settings that cannot be read. Failed
    /// batches store nothing in the cache.
    pub async fn spotify_album_urls(
        &self,
        spotify_ids: &[String],
        priority: RequestPriority,
        cancel: &CancellationToken,
    ) -> Result<Option<HashMap<String, String>>, ProviderError> {
        const CACHE_BATCH_SIZE: usize = 500;
        const MAX_LINKED_RELEASES: usize = 5;
        let reads = self.isrc_reads(priority)?;
        let mut proven = HashMap::new();
        let mut seen = BTreeSet::new();
        let mut valid_ids = Vec::new();

        for raw in spotify_ids {
            let id = raw.trim();
            if !(1..=64).contains(&id.len())
                || !id.bytes().all(|byte| byte.is_ascii_alphanumeric())
                || !seen.insert(id.to_owned())
            {
                continue;
            }
            valid_ids.push(id.to_owned());
        }

        let mut uncached = Vec::new();
        for chunk in valid_ids.chunks(CACHE_BATCH_SIZE) {
            let (held, missing) = self
                .cache
                .held_each::<String>(chunk, |id| {
                    CacheKey::new(
                        Source::MusicBrainz,
                        &[&reads.namespace, "spotify_album_url", id],
                    )
                })
                .await;
            for (id, group) in held {
                let id_key = CacheKey::new(
                    Source::MusicBrainz,
                    &[&reads.namespace, "spotify_album_id", id.as_str()],
                );
                if let Ok(bytes) = serde_json::to_vec(&group) {
                    self.cache.set_bytes(&id_key, bytes, RESOLVE_POLICY.fresh);
                }
                proven.insert(id, group);
            }
            uncached.extend(missing);
        }

        type UrlOutcome = (String, Option<String>, Option<(String, GroupKind)>);
        for chunk in uncached.chunks(MAX_URL_BATCH) {
            if cancel.is_cancelled() {
                return Ok(None);
            }
            let urls: Vec<String> = chunk
                .iter()
                .map(|id| format!("https://open.spotify.com/album/{id}"))
                .collect();
            let resolved = reads
                .view
                .resolve_urls(
                    &urls,
                    &["release-group-rels", "release-rels"],
                    Criticality::IdentityCritical,
                )
                .await?;
            let mut by_id: HashMap<String, Vec<Relation>> = HashMap::new();
            for entry in resolved {
                if let Some(id) = entry
                    .resource
                    .as_deref()
                    .and_then(|resource| spotify_id_from_url(resource, "album"))
                {
                    by_id.entry(id).or_default().extend(entry.relations);
                }
            }
            let mut outcomes: Vec<UrlOutcome> = Vec::with_capacity(chunk.len());
            for id in chunk {
                let relations = by_id.get(id).map(Vec::as_slice).unwrap_or(&[]);
                let mut group_ids: BTreeSet<String> = BTreeSet::new();
                let mut release_ids: BTreeSet<String> = BTreeSet::new();
                for relation in relations {
                    if let Some(group) = &relation.release_group {
                        let mbid = normalize_mb_id(&group.id);
                        if is_valid_mbid(&mbid) {
                            group_ids.insert(mbid);
                        }
                    }
                    if let Some(release) = &relation.release {
                        let mbid = normalize_mb_id(&release.id);
                        if is_valid_mbid(&mbid) {
                            release_ids.insert(mbid);
                        }
                    }
                }
                let mut ambiguous = release_ids.len() > MAX_LINKED_RELEASES;
                let mut group_kind: Option<(String, GroupKind)> = None;
                if !ambiguous {
                    for release_id in &release_ids {
                        let outcome = droppedneedle_providers::musicbrainz::cache::cached_release(
                            &reads.cache,
                            &reads.view,
                            &reads.namespace,
                            release_id,
                        )
                        .await?;
                        let Some(lookup) = outcome.value else {
                            ambiguous = true;
                            break;
                        };
                        let release = lookup.entity;
                        let Some(group) = release.release_group.as_ref() else {
                            ambiguous = true;
                            break;
                        };
                        let mbid = normalize_mb_id(&group.id);
                        if !is_valid_mbid(&mbid) {
                            ambiguous = true;
                            break;
                        }
                        group_ids.insert(mbid.clone());
                        let kind = kind_of(
                            group.primary_type.as_deref(),
                            &group.secondary_types,
                            credited_various_artists(&group.artist_credit)
                                || credited_various_artists(&release.artist_credit),
                        );
                        group_kind = Some((mbid, kind));
                    }
                }
                let accepted = if ambiguous || group_ids.len() != 1 {
                    None
                } else {
                    group_ids.into_iter().next()
                };
                outcomes.push((id.clone(), accepted, group_kind));
            }
            // Store only after the whole chunk resolved, so a transient
            // failure never leaves a partial batch cached.
            for (id, accepted, group_kind) in outcomes {
                let url_key = CacheKey::new(
                    Source::MusicBrainz,
                    &[&reads.namespace, "spotify_album_url", id.as_str()],
                );
                if let Some(group) = accepted {
                    if let Some((kind_group, kind)) = &group_kind
                        && *kind_group == group
                    {
                        cache_group_kind(&reads.cache, &reads.namespace, &group, *kind);
                    }
                    self.cache
                        .keep(&url_key, ISRC_POLICY, &Fetched::Found(group.clone()));
                    let id_key = CacheKey::new(
                        Source::MusicBrainz,
                        &[&reads.namespace, "spotify_album_id", id.as_str()],
                    );
                    if let Ok(bytes) = serde_json::to_vec(&group) {
                        self.cache.set_bytes(&id_key, bytes, RESOLVE_POLICY.fresh);
                    }
                    proven.insert(id, group);
                } else {
                    self.cache
                        .keep(&url_key, ISRC_POLICY, &Fetched::<String>::Missing);
                }
            }
        }
        Ok(Some(proven))
    }
}
