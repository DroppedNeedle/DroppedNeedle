//! Appearance: each person's theme, desktop sidebar state and custom CSS, kept
//! on the account so they follow the person to every device, and the site's
//! own CSS.
//!
//! - A person's row is in `app_user_appearances`; no row means the
//!   defaults (no theme chosen, sidebar collapsed, no CSS, CSS switched on,
//!   every flame on album pages).
//!   Each save that changes the CSS to something not empty is kept in
//!   `app_custom_css_saves`, the newest ten per person.
//!   Each person's named CSS snapshots (up to 50) live in `app_css_themes`.
//! - The site CSS and the switch that lets people add their own are the
//!   `appearance` settings section. It controls none of the work a section
//!   that cannot be read holds back, so such a section reads as no site CSS
//!   with people's CSS allowed.
//! - Every person's view also carries the advanced section's direct remote
//!   images switch, the one part of that admin-only section a browser
//!   needs; an unreadable section reads as off.
//! - Every sheet passes [`check`] before it is stored. The browser applies
//!   the stored sheets, running its copy of the check again first.
//! - An admin can switch a person's CSS off and see a summary of it, never
//!   its text (`crate::admin`).
//! - A theme is private until its owner shares it. Other signed-in people
//!   can then browse, apply and fork it under the owner's chosen display name
//!   (or "No display name"); an admin can review, disable, re-enable and
//!   delete shared themes, never private ones, without changing anyone's
//!   current CSS.

pub mod check;
pub mod handlers;
pub mod models;
pub mod service;
pub(crate) mod sql;
pub mod store;
pub mod wiring;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The theme a person chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    /// Follow the device's light or dark setting.
    System,
    /// The light theme.
    Light,
    /// The dark theme.
    Dark,
    /// The Midnight theme.
    Midnight,
}

droppedneedle_kernel::spelled!(ThemeChoice {
    System => "system",
    Light => "light",
    Dark => "dark",
    Midnight => "midnight",
});

/// Which flames a person's album pages show on popular tracks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TrackPopularityFlames {
    /// No flames, and no popularity read.
    Off,
    /// Only the album's own standouts.
    Standouts,
    /// Standouts and tracks played far more widely than the rest of
    /// their album.
    #[default]
    All,
}

droppedneedle_kernel::spelled!(TrackPopularityFlames {
    Off => "off",
    Standouts => "standouts",
    All => "all",
});

/// Who may read a CSS theme besides its owner. Private until shared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum CssThemeVisibility {
    /// Only the owner reads, applies and forks it.
    #[default]
    Private,
    /// Every other signed-in person may browse, apply and fork it.
    Shared,
}

droppedneedle_kernel::spelled!(CssThemeVisibility {
    Private => "private",
    Shared => "shared",
});
