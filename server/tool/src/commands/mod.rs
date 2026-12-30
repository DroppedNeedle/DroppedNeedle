//! CLI subcommand implementations for `droppedneedle-tool`: in-place v2
//! upgrades (`upgrade`), sealed export/validate/import (`transfer`), and
//! backup restore, recovery, key reset, and host settings (`ops`).

pub(crate) mod ops;
pub(crate) mod transfer;
pub(crate) mod upgrade;
