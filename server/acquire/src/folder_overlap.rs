//! Whether a folder is clear of other folders: not the same as, inside or
//! holding any of them. The import folder uses it to stay clear of the
//! library, the recycle bin, the download folders and the app's folders.

use std::path::{Path, PathBuf};

use crate::landing::canonical_dirs;
use droppedneedle_kernel::config::AppConfig;
use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
use droppedneedle_kernel::runtime_config::sections::DeemixConnection;

/// The download folders no recycle bin may overlap: the staging folder,
/// slskd's downloads and incomplete folders while slskd is set up,
/// each Usenet client's completed-downloads folder, each enabled download
/// plugin's folders, and Deemix's downloads folder while Deemix is set up.
/// An empty folder setting names no folder, so it guards nothing.
pub(crate) fn download_trees(
    staging_root: &Path,
    slskd: Option<(PathBuf, PathBuf)>,
    usenet_mounts: Vec<PathBuf>,
    plugins: Vec<PathBuf>,
    deemix: Option<PathBuf>,
) -> Vec<PathBuf> {
    std::iter::once(staging_root.to_owned())
        .chain(
            slskd
                .into_iter()
                .flat_map(|(downloads, incomplete)| [downloads, incomplete]),
        )
        .chain(usenet_mounts)
        .chain(plugins)
        .chain(deemix)
        .filter(|tree| !tree.as_os_str().is_empty())
        .collect()
}

/// slskd's downloads mount (`slskd_downloads`, the whole of it, whatever
/// subfolder slskd saves to) and incomplete folder, while slskd is set up.
pub(crate) fn slskd_trees(
    section: &SlskdConnection,
    slskd_downloads: &Path,
) -> Option<(PathBuf, PathBuf)> {
    (!section.url.is_empty()).then(|| {
        (
            slskd_downloads.to_owned(),
            PathBuf::from(section.slskd_incomplete_mount.trim()),
        )
    })
}

/// Deemix's downloads folder, while Deemix is set up.
pub(crate) fn deemix_tree(section: &DeemixConnection) -> Option<PathBuf> {
    (!section.url.is_empty()).then(|| PathBuf::from(section.downloads_mount.trim()))
}

/// The cache, config and database folders.
pub fn app_dirs(config: &AppConfig) -> Vec<PathBuf> {
    [
        Some(config.cache_dir.clone()),
        Some(config.config_dir.clone()),
        config.library_db_path.parent().map(Path::to_path_buf),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Checks `real`, a folder's real path, against each set in order. Returns
/// the kind of the first set holding a folder that `real` is, holds or sits
/// inside, with that folder's path. A caller that must skip one folder, such
/// as a download client's own, leaves that entry out of its set. An entry
/// with the same path that it keeps is still checked.
pub fn folder_clear<K>(
    real: &Path,
    sets: impl IntoIterator<Item = (K, Vec<PathBuf>)>,
) -> Result<(), (K, PathBuf)> {
    for (kind, dirs) in sets {
        if let Some(other) = canonical_dirs(&dirs)
            .into_iter()
            .find(|other| overlaps(real, other))
        {
            return Err((kind, other));
        }
    }
    Ok(())
}

/// Whether one folder is, holds or sits inside the other, by whole path
/// components.
pub(crate) fn overlaps(left: &Path, right: &Path) -> bool {
    !left.as_os_str().is_empty()
        && !right.as_os_str().is_empty()
        && (left.starts_with(right) || right.starts_with(left))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::folder_clear;
    use Kind::{Downloads, Library};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Kind {
        Library,
        Downloads,
    }

    /// Case, kind, checked folder, the set's folders, expected overlap (Ok
    /// when clear).
    type Row<'a> = (&'a str, Kind, &'a str, Vec<&'a str>, Result<(), &'a str>);

    #[test]
    fn folder_clear_compares_whole_paths() {
        let rows: Vec<Row<'_>> = vec![
            (
                "equal",
                Library,
                "/clear-test/library",
                vec!["/clear-test/library"],
                Err("/clear-test/library"),
            ),
            (
                "inside",
                Library,
                "/clear-test/library/artist",
                vec!["/clear-test/library"],
                Err("/clear-test/library"),
            ),
            (
                "holds",
                Library,
                "/clear-test/library",
                vec!["/clear-test/library/artist"],
                Err("/clear-test/library/artist"),
            ),
            (
                "clear",
                Library,
                "/clear-test/library2",
                vec!["/clear-test/library"],
                Ok(()),
            ),
            // The caller left its own download folder out of the list.
            (
                "excluded entry",
                Downloads,
                "/clear-test/deemix",
                vec!["/clear-test/slskd"],
                Ok(()),
            ),
            // Another client's folder at the same path is still in the list.
            (
                "kept entry at the excluded path",
                Downloads,
                "/clear-test/deemix",
                vec!["/clear-test/deemix"],
                Err("/clear-test/deemix"),
            ),
        ];
        for (case, kind, checked, dirs, expected) in rows {
            let sets = [(
                kind,
                dirs.into_iter().map(PathBuf::from).collect::<Vec<_>>(),
            )];
            let got = folder_clear(Path::new(checked), sets);
            let expected = expected.map_err(|path| (kind, PathBuf::from(path)));
            assert_eq!(got, expected, "{case}");
        }
    }
}
