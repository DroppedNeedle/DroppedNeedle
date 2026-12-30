//! SQL bind builders, toolbar filter bitsets, and statement dispatch helpers
//! shared across smart track, album, artist, and summary rule evaluation.

use std::marker::PhantomData;

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::types::Value;

use super::plan::{SeedBinds, SmartPlan};
use super::sql::{self, SmartSort, SmartTrackShape, TrackMatch};
use crate::local::sql as base_sql;
use crate::local::store::{text, unsigned};
use crate::local::stores::{LETTERS, TrackFilter, TrackSort};
use crate::local::view::sql::ViewLead;

pub(crate) fn seeded_cte_binds(user_id: &str, seed: &SeedBinds, residual_json: &str) -> Vec<Value> {
    let seed_user = |used: bool| {
        if used {
            Value::Text(user_id.to_owned())
        } else {
            Value::Null
        }
    };
    let plays_json = serde_json::to_string(&seed.plays).unwrap_or_else(|_| "[]".to_owned());
    let album_artists =
        serde_json::to_string(&seed.album_artists).unwrap_or_else(|_| "[]".to_owned());
    vec![
        Value::Integer(i64::from(seed.fav)),
        seed_user(seed.fav),
        Value::Text(serde_json::to_string(&seed.ratings).unwrap_or_else(|_| "[]".to_owned())),
        seed_user(!seed.ratings.is_empty()),
        Value::Text(serde_json::to_string(&seed.artists).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(serde_json::to_string(&seed.genres).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(serde_json::to_string(&seed.years).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(plays_json.clone()),
        seed_user(!seed.plays.is_empty()),
        Value::Text(plays_json),
        Value::Text(serde_json::to_string(&seed.recent).unwrap_or_else(|_| "[]".to_owned())),
        seed_user(!seed.recent.is_empty()),
        Value::Text(serde_json::to_string(&seed.added).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(album_artists.clone()),
        Value::Text(album_artists),
        Value::Text(serde_json::to_string(&seed.sound_tags).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(serde_json::to_string(&seed.dr).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(serde_json::to_string(&seed.lra).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(serde_json::to_string(&seed.true_peak).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(serde_json::to_string(&seed.plr).unwrap_or_else(|_| "[]".to_owned())),
        Value::Integer(i64::from(seed.corrupt_md5)),
        Value::Integer(i64::from(seed.suspect_transcode)),
        Value::Integer(i64::from(seed.padded_bit_depth)),
        Value::Text(residual_json.to_owned()),
    ]
}

/// Residual `user_id` binds for album and artist rule predicates (rating
/// unrated, rating range, favorite).
pub(crate) fn residual_pred_binds(user_id: &str) -> [Value; 3] {
    std::array::from_fn(|_| Value::Text(user_id.to_owned()))
}

/// Residual `user_id` binds for the residual track predicate (rating unrated,
/// rating range, favorite, play_count zero, play_count range, last_played
/// never, last_played in_last, last_played not_in_last).
pub(crate) fn track_residual_pred_binds(user_id: &str) -> [Value; 8] {
    std::array::from_fn(|_| Value::Text(user_id.to_owned()))
}

pub(crate) fn effective_fav_binds(user_id: &str, effective_favorites: bool) -> [Value; 2] {
    let v = text(effective_favorites.then_some(user_id));
    [v.clone(), v]
}

/// Which toolbar filters of a list are set, one bit per field `F`. Each
/// list builds it from its whole filter, so the fast paths that need some
/// filters unset read one list, and a new filter field fails to compile
/// until it is placed in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Toolbar<F>(u32, PhantomData<F>);

impl<F: Copy + Into<u32>> Toolbar<F> {
    pub(crate) fn of(fields: impl IntoIterator<Item = (F, bool)>) -> Self {
        let bits = fields
            .into_iter()
            .filter(|(_, set)| *set)
            .fold(0, |bits, (field, _)| bits | field.into());
        Self(bits, PhantomData)
    }

    /// Whether no filter is set.
    pub(crate) fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether `field` is the one filter set.
    pub(crate) fn only(self, field: F) -> bool {
        self.0 == field.into()
    }

    /// Whether any of `fields` is set.
    pub(crate) fn any(self, fields: &[F]) -> bool {
        fields.iter().any(|field| self.0 & (*field).into() != 0)
    }
}

/// A track list's toolbar filters.
#[derive(Debug, Clone, Copy)]
pub(super) enum TrackField {
    Q,
    Album,
    Artist,
    Genre,
    Formats,
    Lossless,
    Rating,
    Favorites,
}

impl From<TrackField> for u32 {
    fn from(field: TrackField) -> Self {
        1 << field as u32
    }
}

/// The toolbar filters `filter` sets, `favorites` standing for its hearts.
pub(super) fn track_toolbar(filter: &TrackFilter, favorites: bool) -> Toolbar<TrackField> {
    // `without_formats` only reads `formats`, `favorites_of` is in
    // `favorites`, and the rules are their own plan.
    let TrackFilter {
        q,
        album_id,
        artist_id,
        genre,
        formats,
        without_formats: _,
        lossless,
        rating,
        favorites_of: _,
        rules: _,
    } = filter;
    Toolbar::of([
        (TrackField::Q, q.is_some()),
        (TrackField::Album, album_id.is_some()),
        (TrackField::Artist, artist_id.is_some()),
        (TrackField::Genre, genre.is_some()),
        (TrackField::Formats, !formats.is_empty()),
        (TrackField::Lossless, lossless.is_some()),
        (TrackField::Rating, rating.is_some()),
        (TrackField::Favorites, favorites),
    ])
}

/// The binds of a track walk over `plan`, in its statement's order, before
/// its page.
pub(crate) fn build_walk_binds(
    plan: &SmartPlan,
    user_id: &str,
    sort: SmartSort,
    seed_u32: u32,
    at_ms: i64,
    effective_favorites: bool,
    filter_values: &[Value],
) -> Vec<Value> {
    let mut values = Vec::new();
    match plan {
        SmartPlan::Empty => {}
        SmartPlan::Seeded {
            seed,
            residual_json,
            ..
        } => {
            values.extend(seeded_cte_binds(user_id, seed, residual_json));
            if sort == SmartSort::Favorited {
                values.push(Value::Text(user_id.to_owned()));
            }
            if sort == SmartSort::Random {
                values.extend(base_sql::shuffle_values(seed_u32));
            }
            values.extend(sql::smart_sort_binds(sort, user_id, at_ms, true));
            values.extend(filter_values.iter().cloned());
            values.extend(track_residual_pred_binds(user_id));
        }
        SmartPlan::Catalog { residual_json, .. } => {
            values.push(Value::Text(residual_json.clone()));
            if sort == SmartSort::Favorited {
                values.push(Value::Text(user_id.to_owned()));
            }
            if sort == SmartSort::Random {
                values.extend(base_sql::shuffle_values(seed_u32));
            }
            values.extend(sql::smart_sort_binds(sort, user_id, at_ms, false));
            values.extend(filter_values.iter().cloned());
            if sort != SmartSort::Favorited {
                values.extend(effective_fav_binds(user_id, effective_favorites));
            }
            values.extend(track_residual_pred_binds(user_id));
        }
    }
    values
}

pub(super) fn smart_key_at_sql(
    seeded: bool,
    mode: TrackMatch,
    short: Option<ListLen>,
    sort: SmartSort,
    descending: bool,
    lead: ViewLead,
) -> String {
    let rule = lead.rule();
    match (seeded, short) {
        (true, Some(s)) => sql::smart_track_seeded_key_at_words(s, mode, sort, descending, rule),
        (true, None) => sql::smart_track_seeded_key_at_like(mode, sort, descending, rule),
        (false, Some(s)) => sql::smart_track_catalog_key_at_words(s, mode, sort, descending, lead),
        (false, None) => sql::smart_track_catalog_key_at_like(mode, sort, descending, lead),
    }
}

pub(super) fn smart_page_sql(
    seeded: bool,
    short: Option<ListLen>,
    sort: SmartSort,
    shape: SmartTrackShape,
    lead: ViewLead,
) -> String {
    let rule = lead.rule();
    match (seeded, short) {
        (true, Some(s)) => sql::smart_track_seeded_page_words(
            s,
            sort.base().unwrap_or(TrackSort::Title),
            shape,
            rule,
        ),
        (true, None) => sql::smart_track_seeded_page_like(sort, shape, rule),
        (false, Some(s)) => sql::smart_track_catalog_page_words(
            s,
            sort.base().unwrap_or(TrackSort::Title),
            shape,
            lead,
        ),
        (false, None) => sql::smart_track_catalog_page_like(sort, shape, lead),
    }
}

pub(super) fn smart_letters_sql(
    seeded: bool,
    mode: TrackMatch,
    short: Option<ListLen>,
    sort: TrackSort,
    lead: ViewLead,
) -> String {
    let rule = lead.rule();
    match (seeded, short) {
        (true, Some(s)) => sql::smart_track_seeded_letters_words(s, mode, sort, rule),
        (true, None) => sql::smart_track_seeded_letters_like(mode, sort, rule),
        (false, Some(s)) => sql::smart_track_catalog_letters_words(s, mode, sort, lead),
        (false, None) => sql::smart_track_catalog_letters_like(mode, sort, lead),
    }
}

pub(crate) fn fold_letter_counts(rows: impl IntoIterator<Item = (i64, i64)>) -> Vec<u64> {
    let mut counts = vec![0; LETTERS];
    for (letter, counted) in rows {
        if let Some(slot) = usize::try_from(letter)
            .ok()
            .and_then(|index| counts.get_mut(index))
        {
            *slot += unsigned(counted);
        }
    }
    counts
}
