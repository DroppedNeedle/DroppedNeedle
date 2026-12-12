//! The flat track rule group shared by library filters and playlist clients.

use droppedneedle_kernel::db::fold_text;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

const MAX_RULES: usize = 8;
const MAX_RULE_BYTES: usize = 4096;

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackRuleGroup {
    #[serde(rename = "match")]
    pub mode: TrackRuleMode,
    #[schema(max_items = 8)]
    pub rules: Vec<TrackRule>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TrackRuleMode {
    All,
    Any,
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(tag = "field", rename_all = "camelCase", deny_unknown_fields)]
pub enum TrackRule {
    Rating {
        op: TrackNumberOperator,
        #[schema(minimum = 1, maximum = 5)]
        value: u8,
    },
    Plays {
        op: TrackNumberOperator,
        #[schema(maximum = 1000000)]
        value: u32,
    },
    LastPlayed {
        op: TrackLastPlayedOperator,
        /// How many days to look back from the time of the query.
        #[schema(minimum = 1, maximum = 36500)]
        value: u16,
    },
    Year {
        op: TrackNumberOperator,
        /// Release year of the local edition.
        #[schema(minimum = 1, maximum = 9999)]
        value: u16,
    },
    Favorite {
        op: TrackEqualityOperator,
        value: bool,
    },
    Artist {
        op: TrackEqualityOperator,
        /// A local library artist ID.
        value: String,
    },
    Genre {
        op: TrackGenreOperator,
        value: String,
    },
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum TrackNumberOperator {
    Is,
    AtLeast,
    AtMost,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum TrackEqualityOperator {
    Is,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum TrackGenreOperator {
    Is,
    IsNot,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum TrackLastPlayedOperator {
    Within,
    OlderThan,
}

/// Checked predicates ready for the catalog's parameterized SQL.
#[derive(Debug, Clone)]
pub struct SmartTrackFilter {
    pub(super) user_id: String,
    pub(super) rules_json: String,
    pub(super) minimum_matches: u8,
}

impl SmartTrackFilter {
    pub(crate) fn parse(raw: &str, user_id: &str) -> Result<Option<Self>, &'static str> {
        Self::read_group(raw)?.checked(user_id)
    }

    pub(super) fn parse_for_artists(
        raw: &str,
        user_id: &str,
    ) -> Result<Option<Self>, &'static str> {
        let group = Self::read_group(raw)?;
        if group
            .rules
            .iter()
            .any(|rule| !matches!(rule, TrackRule::Rating { .. } | TrackRule::Favorite { .. }))
        {
            return Err("Artist rules support ratings and favourites.");
        }
        group.checked(user_id)
    }

    pub(super) fn parse_for_albums(raw: &str, user_id: &str) -> Result<Option<Self>, &'static str> {
        let group = Self::read_group(raw)?;
        if group
            .rules
            .iter()
            .any(|rule| matches!(rule, TrackRule::Plays { .. } | TrackRule::LastPlayed { .. }))
        {
            return Err("Listening history rules are available for tracks.");
        }
        group.checked(user_id)
    }

    fn read_group(raw: &str) -> Result<TrackRuleGroup, &'static str> {
        if raw.len() > MAX_RULE_BYTES {
            return Err("Track rules must fit in 4096 bytes.");
        }
        serde_json::from_str(raw)
            .map_err(|_| "Expected a flat track rule group with supported fields and operators.")
    }
}

impl TrackRuleGroup {
    /// Validate the group and build the catalog filter for this account.
    pub fn checked(mut self, user_id: &str) -> Result<Option<SmartTrackFilter>, &'static str> {
        if self.rules.len() > MAX_RULES {
            return Err("Use at most eight track rules.");
        }
        for rule in &mut self.rules {
            match rule {
                TrackRule::Rating { value, .. } if !(1..=5).contains(value) => {
                    return Err("Track ratings must be between one and five.");
                }
                TrackRule::Plays { value, .. } if *value > 1_000_000 => {
                    return Err("Play count must be between 0 and 1000000.");
                }
                TrackRule::LastPlayed { value, .. } if !(1..=36500).contains(value) => {
                    return Err("Last played must look back between 1 and 36500 days.");
                }
                TrackRule::Year { value, .. } if !(1..=9999).contains(value) => {
                    return Err("Release year must be between 1 and 9999.");
                }
                TrackRule::Genre { value, .. } => {
                    let genre = checked_text(value, 160)
                        .ok_or("Enter a valid genre name of at most 160 characters.")?;
                    *value = fold_text(genre);
                    if value.is_empty() {
                        return Err("Enter a valid genre name.");
                    }
                }
                TrackRule::Artist { value, .. } => {
                    *value = checked_text(value, 128)
                        .ok_or("Select a valid library artist.")?
                        .to_owned();
                }
                _ => {}
            }
        }
        if self.rules.is_empty() {
            return Ok(None);
        }
        let minimum_matches = match self.mode {
            TrackRuleMode::Any => 1,
            TrackRuleMode::All => self.rules.len() as u8,
        };
        Ok(Some(SmartTrackFilter {
            user_id: user_id.to_owned(),
            rules_json: serde_json::to_string(&self.rules)
                .map_err(|_| "Could not encode track rules.")?,
            minimum_matches,
        }))
    }
}

fn checked_text(value: &str, max_len: usize) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()
        && value.encode_utf16().count() <= max_len
        && !value.chars().any(char::is_control))
    .then_some(value)
}
