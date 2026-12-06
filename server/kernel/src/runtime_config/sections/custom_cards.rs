//! Instance-wide custom card policy (`custom_cards` section).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::Section;
use crate::runtime_config::effects::Effect;

/// Who may author and run sandboxed Code Cards on Home boards.
///
/// Visual Studio cards run no user script and stay available for everyone
/// regardless of this policy. Under [`CodeCardsPolicy::AdminsOnly`], admins
/// author personal and house Code Cards while every signed-in viewer sees and
/// runs `scope = 'house'` Code Cards placed by an admin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodeCardsPolicy {
    /// Code Cards are turned off for everyone, including house cards.
    Off,
    /// Admins author personal and house Code Cards; everyone sees house Code Cards.
    #[default]
    AdminsOnly,
    /// Any signed-in user who may arrange Home can author and place Code Cards.
    AllUsers,
}

crate::spelled!(CodeCardsPolicy {
    Off => "off",
    AdminsOnly => "admins_only",
    AllUsers => "all_users",
});

impl CodeCardsPolicy {
    /// Whether a viewer with `is_admin` may author, import, duplicate, edit, or
    /// place personal Code Cards.
    #[must_use]
    pub const fn allows_author(self, is_admin: bool) -> bool {
        match self {
            Self::Off => false,
            Self::AdminsOnly => is_admin,
            Self::AllUsers => true,
        }
    }
}

/// Admin custom-card settings (`custom_cards` section).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomCards {
    /// Who may author and run sandboxed Code Cards.
    #[serde(default)]
    pub code_cards_policy: CodeCardsPolicy,
}

impl Section for CustomCards {
    const KEY: &'static str = "custom_cards";
    const EFFECTS: &'static [Effect] = &[Effect::LayoutPolicyChanged];
}
