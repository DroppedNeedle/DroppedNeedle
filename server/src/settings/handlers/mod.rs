//! Thin settings handlers for the routes the section registry does not
//! build: verify probes, sections with their own wire shapes or checks,
//! indexers, the library policy, Library Management and the section
//! prefs. Each answers one route: decode, call the service, return its
//! typed result. Secret values cross the wire as `Masked`, so a
//! decrypted section cannot be returned by accident.
//!
//! Submodules group handlers by domain while re-exporting every handler
//! and its `utoipa` path descriptor at this module's root:
//! - `library`: library policy, roots, script previews, and Library Management.
//! - `acquire_and_mb`: source priority, search backend, download clients,
//!   policy, indexers, and MusicBrainz / BrainzMash.
//! - `general_and_verify`: schedule, security/service verify probes, and
//!   per-user section prefs.

mod acquire_and_mb;
mod general_and_verify;
mod library;

use axum::Json;
use droppedneedle_kernel::error::ApiError;

type JsonResult<T> = Result<Json<T>, ApiError>;

pub use {acquire_and_mb::*, general_and_verify::*, library::*};
