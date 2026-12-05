//! Shared layout page keys for `app_page_layouts` and `app_shared_page_layouts`.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// A customizable board page stored in `app_page_layouts` and
/// `app_shared_page_layouts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PageKey {
    /// The Home board.
    Home,
}

crate::spelled!(PageKey {
    Home => "home",
});
