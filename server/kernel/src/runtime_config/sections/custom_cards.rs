//! Instance-wide custom card policy (`custom_cards` section).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::Section;
use crate::runtime_config::effects::Effect;
use crate::runtime_config::error::ConfigError;

/// Maximum plugin route keys an admin may allowlist for custom Code Cards.
pub const MAX_ALLOWED_PLUGIN_CARD_ROUTES: usize = 64;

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

/// Whether `key` matches `<valid_plugin_name>:<GET|POST|DELETE>:<valid_route_path>`
/// with no trailing slash, empty segment, `.` or `..`.
#[must_use]
pub fn is_valid_plugin_card_route_key(key: &str) -> bool {
    let mut parts = key.splitn(3, ':');
    let (Some(plugin), Some(method), Some(path)) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let valid_plugin = (1..=32).contains(&plugin.len())
        && plugin
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && plugin
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let valid_method = matches!(method, "GET" | "POST" | "DELETE");
    let valid_path = (1..=64).contains(&path.len())
        && path
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !path.ends_with('/')
        && !path.contains("//")
        && path
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
        && path.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'/' | b'_' | b'-')
        });
    valid_plugin && valid_method && valid_path
}

/// Admin custom-card settings (`custom_cards` section).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomCards {
    /// Who may author and run sandboxed Code Cards.
    #[serde(default)]
    pub code_cards_policy: CodeCardsPolicy,
    /// Admin-approved plugin route keys (`<plugin>:<GET|POST|DELETE>:<path>`)
    /// that Code Cards may call when the plugin also declares `cards = true`.
    #[serde(default)]
    pub allowed_plugin_card_routes: Vec<String>,
}

impl Section for CustomCards {
    const KEY: &'static str = "custom_cards";
    const EFFECTS: &'static [Effect] = &[Effect::LayoutPolicyChanged];

    fn validate(&self) -> Result<(), ConfigError> {
        if self.allowed_plugin_card_routes.len() > MAX_ALLOWED_PLUGIN_CARD_ROUTES {
            return Err(ConfigError::Validation {
                section: Self::KEY,
                field: "allowed_plugin_card_routes",
                reason: format!("must contain at most {MAX_ALLOWED_PLUGIN_CARD_ROUTES} entries"),
            });
        }
        for key in &self.allowed_plugin_card_routes {
            if !is_valid_plugin_card_route_key(key) {
                return Err(ConfigError::Validation {
                    section: Self::KEY,
                    field: "allowed_plugin_card_routes",
                    reason: format!(
                        "invalid plugin route key '{key}'; expected <plugin>:<GET|POST|DELETE>:<path>"
                    ),
                });
            }
        }
        Ok(())
    }

    fn normalize(&mut self) {
        self.allowed_plugin_card_routes
            .retain(|key| is_valid_plugin_card_route_key(key));
        self.allowed_plugin_card_routes.sort();
        self.allowed_plugin_card_routes.dedup();
        self.allowed_plugin_card_routes
            .truncate(MAX_ALLOWED_PLUGIN_CARD_ROUTES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_card_route_key_validation_and_normalization() {
        assert!(is_valid_plugin_card_route_key("acme-music:GET:stats/daily"));
        assert!(is_valid_plugin_card_route_key("p1:POST:run_job"));
        assert!(is_valid_plugin_card_route_key("p1:DELETE:cache/entry-1"));

        for bad in [
            "",
            "acme:PUT:stats",
            "acme:get:stats",
            "Acme:GET:stats",
            "acme:GET:/stats",
            "acme:GET:stats/",
            "acme:GET:stats//daily",
            "acme:GET:../secret",
            "acme:GET:a/./b",
            "acme:GET:stats:extra",
        ] {
            assert!(!is_valid_plugin_card_route_key(bad), "should reject {bad}");
        }

        let mut cfg = CustomCards {
            code_cards_policy: CodeCardsPolicy::AdminsOnly,
            allowed_plugin_card_routes: vec![
                "z-plug:GET:b".to_owned(),
                "bad:PUT:x".to_owned(),
                "a-plug:POST:go".to_owned(),
                "z-plug:GET:b".to_owned(),
            ],
        };
        assert!(cfg.validate().is_err());
        cfg.normalize();
        assert_eq!(
            cfg.allowed_plugin_card_routes,
            vec!["a-plug:POST:go", "z-plug:GET:b"]
        );
        assert!(cfg.validate().is_ok());

        let too_many = CustomCards {
            code_cards_policy: CodeCardsPolicy::AdminsOnly,
            allowed_plugin_card_routes: (0..=MAX_ALLOWED_PLUGIN_CARD_ROUTES)
                .map(|i| format!("plug:GET:r{i}"))
                .collect(),
        };
        assert!(too_many.validate().is_err());
    }
}
