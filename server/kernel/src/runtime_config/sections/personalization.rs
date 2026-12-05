//! Instance-wide page personalization policy.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::Section;
use crate::runtime_config::effects::Effect;

/// How personal page layouts and the admin shared house layout interact across
/// the instance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PersonalizationMode {
    /// Everyone arranges their own page starting from the built-in default.
    #[default]
    Allow,
    /// People who have not saved their own layout start from the house layout
    /// and can still customize theirs.
    HouseDefault,
    /// Everyone sees the house layout read-only while their own saved layouts
    /// stay untouched for later.
    Force,
}

crate::spelled!(PersonalizationMode {
    Allow => "allow",
    HouseDefault => "house_default",
    Force => "force",
});

/// Admin personalization settings (`personalization` section).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Personalization {
    /// How personal layouts and the shared house layout apply.
    #[serde(default)]
    pub mode: PersonalizationMode,
}

impl Section for Personalization {
    const KEY: &'static str = "personalization";
    const EFFECTS: &'static [Effect] = &[Effect::LayoutPolicyChanged];
}
