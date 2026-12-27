//! Sandbox roots and symlink-free path handling.
//!
//! Every publisher write lands under a configured library root or, for a
//! file leaving the library, under a recycle bin. Library paths arrive as
//! `(root id, relative path)` pairs and are resolved here: absolute
//! inputs, `..` escapes, NUL bytes, and symlink components all fail closed
//! before any mutation. A library folder is used as the admin set it, and
//! that path may go through a link; below the folder, media symlinks are
//! never followed. That is a security boundary, not a profile toggle. A
//! bin entry is an absolute path that must sit under one of the session's
//! bins with no symlink below the bin's own folder, and library audio
//! never resolves into a bin.
//!
//! Folder casing: imports and management canonicalize destination ancestors via
//! `canonicalize_existing_ancestors` (`AncestorDirCache` shared across a
//! preview or import batch, calling `begin_album()` per album). Existing
//! on-disk folders win, brand-new folders settle to the first decided spelling
//! across the batch at any depth, and single-album case-only renames stay
//! scoped to that album. Fails closed on symlinks, non-dirs,
//! `.recycle`/`.droppedneedle-*`, and twin folders; publish-time races refuse
//! with `PublishError::Collision` (`Detail::folder_case` ->
//! `FOLDER_CASE_COLLISION`), serialized via
//! `InFlightRegistry::try_claim_with_ancestors`.

mod backup;
mod io;
mod sandbox;

#[cfg(test)]
mod tests;

pub use backup::{
    AncestorDirCache, CollisionKey, canonicalize_existing_ancestors, collision_key, create_hidden,
    fold_component, permission_bits, recycle_backup, worst_case_hidden_leaf_len,
};
pub(crate) use backup::{dir_emptied_by_freed, incoming_temp};
pub use io::{
    FileStat, Hashed, Known, TAG_EDIT_BUFFER_CAP, backup_home, case_alias, copy_hashed,
    copy_hashed_for_tag_edit, hash_regular_file, holds, read_regular_capped, same_file,
    stat_regular_file,
};
pub(crate) use io::{lend_mode, open_regular};
pub use sandbox::{ResolvedRoot, Root, RootKind, Sandbox, ensure_no_symlink_below, left_out};
pub(crate) use sandbox::{
    below_root, ensure_library_dir, no_symlink_below, resolve_library_roots, resolve_roots,
    resolve_roots_skipping,
};
