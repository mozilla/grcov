//! JaCoCo can record package-relative names without the source-set directory.
use crate::{add_results, CovResult};
use globset::GlobSet;
use rustc_hash::FxHashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub(crate) fn resolve_partial_paths(
    root: &Path,
    results: &mut FxHashMap<PathBuf, CovResult>,
    ignore: &GlobSet,
) {
    // Defer walking the checkout until a package-relative path needs it.
    let missing: Vec<_> = results
        .keys()
        .filter(|path| {
            path.is_relative()
                && matches!(
                    path.extension().and_then(OsStr::to_str),
                    Some("java" | "kt")
                )
                && !root.join(path).is_file()
        })
        .cloned()
        .collect();
    if missing.is_empty() {
        return;
    }

    let mut candidates: FxHashMap<&OsStr, Vec<PathBuf>> = missing
        .iter()
        .map(|path| (path.file_name().unwrap(), Vec::new()))
        .collect();
    for entry in WalkDir::new(root).into_iter().filter_entry(|entry| {
        entry.depth() == 0
            || (!entry.path_is_symlink() && !entry.file_name().to_string_lossy().starts_with('.'))
    }) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                log::warn!("Failed to inspect source path: {error}");
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        if let Some(paths) = candidates.get_mut(entry.file_name()) {
            let path = entry.path().strip_prefix(root).unwrap();
            if !ignore.is_match(path) {
                paths.push(path.to_owned());
            }
        }
    }

    let mut aliases = Vec::new();
    for path in &missing {
        let options = &candidates[path.file_name().unwrap()];
        // A unique filename also supports source layouts that differ from
        // the package name. Otherwise require an unambiguous suffix.
        let mut matches = options
            .iter()
            .filter(|p| options.len() == 1 || p.ends_with(path));
        if let Some(found) = matches.next() {
            if matches.next().is_some() {
                log::warn!("Ambiguous source path: {}", path.display());
                continue;
            }
            let result = results.remove(path).unwrap();
            aliases.push((found.clone(), result));
        }
    }
    add_results(aliases, results);
}
