//! Typed library settings: roots, path policies, staging, the import
//! naming script, and the AcoustID key.

use super::*;

/// The import naming script a new library starts with: v2's default
/// layout, `Artist/Album (Year)/0103 Title.ext`, as a naming script.
pub const DEFAULT_NAMING_SCRIPT: &str = "{albumartist}/{album}{conditional(is_empty(slice(default(original_date, date), 0, 4)), \"\", concat(\" (\", slice(default(original_date, date), 0, 4), \")\"))}/{disc:02d}{track:02d} {title}.{ext}";

// --- library_settings (typed roots + policies) ------------------------------

/// Per-path identification policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IdentificationPolicy {
    /// Trust local metadata only.
    LocalMetadata,
    /// Automatic identification.
    #[default]
    Automatic,
    /// Excluded from the library.
    Excluded,
}

/// One path-policy rule inside a root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, ToSchema)]
#[serde(default)]
pub struct LibraryPathRule {
    /// Rule id.
    pub id: String,
    /// Path relative to the root.
    pub relative_path: String,
    /// Policy for this path.
    pub policy: IdentificationPolicy,
}

/// One library root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct LibraryRoot {
    /// Stable root id.
    pub id: String,
    /// Absolute path.
    pub path: String,
    /// Display label.
    pub label: String,
    /// Default policy.
    pub policy: IdentificationPolicy,
    /// Path rules.
    pub rules: Vec<LibraryPathRule>,
}

impl Default for LibraryRoot {
    fn default() -> Self {
        Self {
            id: String::new(),
            path: String::new(),
            label: String::new(),
            policy: IdentificationPolicy::Automatic,
            rules: Vec::new(),
        }
    }
}

/// Typed library settings: roots, policies, staging, naming, AcoustID.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = LibrarySettings)]
#[serde(default)]
pub struct TypedLibrary {
    /// Library roots.
    pub library_roots: Vec<LibraryRoot>,
    /// Staging path.
    pub staging_path: String,
    /// The naming script that places downloaded and dropped files.
    pub naming_script: String,
    /// AcoustID application key, sent as `client` (encrypted at rest).
    #[schema(value_type = String)]
    pub acoustid_api_key: Secret,
    /// The admin's own AcoustID user key, sent as `user` beside the
    /// application key: AcoustID needs both for lookups from 2027-01-01
    /// (encrypted at rest).
    #[schema(value_type = String)]
    pub acoustid_user_key: Secret,
    /// Master switch: when false the app claims no new library work.
    pub enabled: bool,
    /// Whether imports write release tags to audio files when automatic
    /// management is off for the destination folder.
    pub import_write_tags: bool,
    /// Whether imports embed album cover art into audio files when automatic
    /// management is off for the destination folder.
    pub import_embed_artwork: bool,
    /// Whether imports write an external `cover.*` file beside imported tracks
    /// when automatic management is off for the destination folder.
    pub import_external_cover: bool,
    /// Whether imports move recognized sidecar files alongside imported tracks
    /// when automatic management is off for the destination folder.
    pub import_move_sidecars: bool,
}

impl Default for TypedLibrary {
    fn default() -> Self {
        Self {
            library_roots: Vec::new(),
            staging_path: String::new(),
            naming_script: DEFAULT_NAMING_SCRIPT.to_owned(),
            acoustid_api_key: Secret::default(),
            acoustid_user_key: Secret::default(),
            enabled: true,
            import_write_tags: true,
            import_embed_artwork: false,
            import_external_cover: false,
            import_move_sidecars: true,
        }
    }
}

impl Section for TypedLibrary {
    const KEY: &'static str = "library_settings";
    const EFFECTS: &'static [Effect] = &[Effect::RefreshLibraryRoots];

    fn normalize(&mut self) {
        if self.naming_script.trim().is_empty() {
            DEFAULT_NAMING_SCRIPT.clone_into(&mut self.naming_script);
        }
    }
}

impl SecretSection for TypedLibrary {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![
            SecretField {
                field: "acoustid_api_key",
                value: &mut self.acoustid_api_key,
                strip: false,
                binding: SecretBinding::FixedHost,
            },
            SecretField {
                field: "acoustid_user_key",
                value: &mut self.acoustid_user_key,
                strip: false,
                binding: SecretBinding::FixedHost,
            },
        ]
    }
}
