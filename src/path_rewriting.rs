use globset::{Glob, GlobSet, GlobSetBuilder};
use log::error;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use walkdir::{DirEntry, WalkDir};

use crate::defs::*;
use crate::filter::*;

pub fn canonicalize_path<P: AsRef<Path>>(path: P) -> io::Result<PathBuf> {
    let path = fs::canonicalize(path)?;

    #[cfg(windows)]
    let path = path
        .to_str()
        .unwrap()
        .strip_prefix(r"\\?\")
        .map(PathBuf::from)
        .unwrap_or(path);

    Ok(path)
}

pub fn has_no_parent(path: &str) -> bool {
    PathBuf::from(path).parent() == Some(&PathBuf::from(""))
}

pub fn normalize_path<P: AsRef<Path>>(path: P, warn_on_failure: bool) -> Option<PathBuf> {
    let path = path.as_ref();
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    if warn_on_failure {
                        eprintln!(
                            "Warning: {path:?} cannot be normalized because of \"..\", so skip it."
                        );
                    }
                    return None;
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Some(normalized)
}

/// Recorded names and their replacements from a JSON path mapping.
pub type PathMapping = BTreeMap<String, String>;

// Coverage and prefix arguments can come from Windows even on a Unix host.
fn recorded_path(path: impl Into<String>) -> String {
    let mut path = path.into();
    if path.contains('\\') {
        path = path.replace('\\', "/");
    }
    if path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic() {
        path[..1].make_ascii_uppercase();
    }
    path
}

// A report name depends only on the recorded path and the configured roots.
// Never use the existence or the target of a symlink to choose a name.
struct PathResolver {
    root: PathBuf,
    prefix: Option<PathBuf>,
    mapping: FxHashMap<String, PathBuf>,
}

impl PathResolver {
    fn new(source_dir: Option<&Path>, prefix: Option<&Path>, mapping: Option<PathMapping>) -> Self {
        let root = source_dir.map(Path::to_owned).unwrap_or_else(|| {
            std::env::current_dir().expect("Cannot determine the current directory")
        });
        assert!(root.is_absolute());
        let prefix = prefix.map(|path| match path.to_str() {
            Some(path) => PathBuf::from(recorded_path(path)),
            None => path.to_owned(),
        });
        let mapping = mapping
            .unwrap_or_default()
            .into_iter()
            .map(|(from, to)| (recorded_path(from), PathBuf::from(recorded_path(to))))
            .collect();
        Self {
            root,
            prefix,
            mapping,
        }
    }

    fn report_path(&self, recorded: String) -> Option<PathBuf> {
        let recorded = recorded_path(recorded);
        let path = self
            .mapping
            .get(&recorded)
            .map(PathBuf::as_path)
            .unwrap_or_else(|| Path::new(&recorded));
        let path = self
            .prefix
            .as_deref()
            .and_then(|prefix| path.strip_prefix(prefix).ok())
            .unwrap_or(path);
        let path = normalize_path(self.root.join(path), true)?;
        Some(match path.strip_prefix(&self.root) {
            Ok(relative) => relative.to_owned(),
            Err(_) => path,
        })
    }

    fn filesystem_path(&self, report_path: &Path) -> PathBuf {
        self.root.join(report_path)
    }
}

fn check_extension(path: &Path, e: &str) -> bool {
    if let Some(ext) = &path.extension() {
        if let Some(ext) = ext.to_str() {
            ext == e
        } else {
            false
        }
    } else {
        false
    }
}

fn map_partial_path(file_to_paths: &FxHashMap<String, Vec<PathBuf>>, path: PathBuf) -> PathBuf {
    let options = file_to_paths.get(path.file_name().unwrap().to_str().unwrap());

    if options.is_none() {
        return path;
    }

    let options = options.unwrap();

    if options.len() == 1 {
        return options[0].clone();
    }

    let mut result: Option<&PathBuf> = None;
    for option in options {
        if option.ends_with(&path) {
            if let Some(value) = result {
                error!("Only one file in the repository should end with {} ({} and {} both end with that).",
                path.display(),
                value.display(),
                option.display());
            } else {
                result = Some(option)
            }
        }
    }

    if let Some(result) = result {
        result.clone()
    } else {
        path
    }
}

fn is_hidden(entry: &DirEntry) -> bool {
    entry
        .file_name()
        .to_str()
        .map(|s| s.starts_with('.'))
        .unwrap_or(false)
}

fn is_symbolic_link(entry: &DirEntry) -> bool {
    entry.path_is_symlink()
}

fn to_globset(dirs: &[impl AsRef<str>]) -> GlobSet {
    let mut glob_builder = GlobSetBuilder::new();

    for dir in dirs {
        glob_builder.add(Glob::new(dir.as_ref()).unwrap());
    }

    glob_builder.build().unwrap()
}

const PARTIAL_PATH_EXTENSION: &[&str] = &["java", "kt"];

pub fn rewrite_paths(
    result_map: CovResultMap,
    path_mapping: Option<PathMapping>,
    source_dir: Option<&Path>,
    prefix_dir: Option<&Path>,
    ignore_not_existing: bool,
    to_ignore_dirs: &[impl AsRef<str>],
    to_keep_dirs: &[impl AsRef<str>],
    filter_option: Option<bool>,
    file_filter: crate::FileFilter,
) -> Vec<ResultTuple> {
    let to_ignore_globset = to_globset(to_ignore_dirs);
    let to_keep_globset = to_globset(to_keep_dirs);

    let resolver = PathResolver::new(source_dir, prefix_dir, path_mapping);

    // Traverse source dir and store covered paths, reversed.
    //
    // This is a pre-requisite of the `map_partial_path` function, which is needed for Java.
    let mut file_to_paths: FxHashMap<String, Vec<PathBuf>> = FxHashMap::default();
    let mut map_partial_path_needed = false;
    if let Some(ref source_dir) = source_dir {
        // Calling walkdir over a large directory tree can take a significant time, so we want to
        // execute this only when `map_partial_path` is actually needed.
        //
        // The function's purpose is to figure out whether a covered path is inside a subdirectory.

        // This only happens for Java, so if there are no Java files, we don't need to do it.
        let has_java = result_map.keys().any(|path| {
            PARTIAL_PATH_EXTENSION
                .iter()
                .any(|&ext| check_extension(Path::new(&path), ext))
        });

        // If all covered paths are direct childs of the source directory, then that function will
        // do nothing, and we don't have to do its pre-requisite data gathering.
        if has_java {
            map_partial_path_needed = result_map.par_iter().any(|(path, _result)| {
                let mut path = Path::new(path);
                if let Some(prefix) = &prefix_dir {
                    path = path.strip_prefix(prefix).unwrap_or(path);
                }
                !source_dir.join(path).exists()
            })
        }

        if map_partial_path_needed {
            // `map_partial_path` looks up paths based on the file name, so we only need to process
            // files whose name is in the coverage map. This filtering provides significant speed
            // increases when most files in the source directory are not in the coverage map.
            let covered_names = result_map
                .keys()
                .map(|path| {
                    path.rsplit_once(['\\', '/'])
                        .map(|(_dir, file)| file)
                        .unwrap_or(path.as_str())
                })
                .map(OsStr::new)
                .collect::<HashSet<_>>();

            for entry in WalkDir::new(source_dir)
                .into_iter()
                .filter_entry(|e| !is_hidden(e) && !is_symbolic_link(e))
            {
                let entry = entry.unwrap_or_else(|_| {
                    panic!("Failed to open directory '{}'.", source_dir.display())
                });

                if !PARTIAL_PATH_EXTENSION
                    .iter()
                    .any(|&ext| check_extension(entry.path(), ext))
                {
                    continue;
                }

                if !entry.file_type().is_file() {
                    continue;
                }

                if !covered_names.contains(entry.file_name()) {
                    continue;
                }

                let path = entry.path().strip_prefix(source_dir).unwrap();
                if to_ignore_globset.is_match(path) {
                    continue;
                }
                let path = path.to_path_buf();

                let name = entry.file_name().to_str().unwrap();
                if let Some(paths) = file_to_paths.get_mut(name) {
                    paths.push(path);
                } else {
                    file_to_paths.insert(name.to_string(), vec![path]);
                }
            }
        }
    }

    let incl_explicit = file_filter.incl_explicit.as_ref().map(|incl_explicit| {
        let json_str = fs::read_to_string(incl_explicit).unwrap();
        let entries: FxHashMap<PathBuf, Vec<(u32, u32)>> = serde_json::from_str(&json_str).unwrap();
        entries
            .into_iter()
            .filter_map(|(path, ranges)| {
                let path = normalize_path(path, true)?;
                Some((resolver.filesystem_path(&path), ranges))
            })
            .collect::<FxHashMap<_, _>>()
    });

    let paths = result_map.into_iter().filter_map(|(path, result)| {
        let rel_path = resolver.report_path(path)?;

        // Try mapping a partial path to a full path.
        let rel_path = if map_partial_path_needed
            && PARTIAL_PATH_EXTENSION
                .iter()
                .any(|&ext| check_extension(&rel_path, ext))
        {
            map_partial_path(&file_to_paths, rel_path)
        } else {
            rel_path
        };

        Some((rel_path, result))
    });
    let mut resolved = FxHashMap::default();
    crate::add_results(paths, &mut resolved);

    let results = resolved
        .into_par_iter()
        .filter_map(move |(rel_path, mut result)| {
            if to_ignore_globset.is_match(&rel_path) {
                return None;
            }

            if !to_keep_globset.is_empty() && !to_keep_globset.is_match(&rel_path) {
                return None;
            }

            let abs_path = resolver.filesystem_path(&rel_path);
            if ignore_not_existing && !abs_path.is_file() {
                return None;
            }

            if let Some(incl_explicit) = &incl_explicit {
                match incl_explicit.get(&abs_path) {
                    Some(ranges) => {
                        let included = |line| {
                            ranges
                                .iter()
                                .any(|&(start, end)| line >= start && line <= end)
                        };
                        result.lines.retain(|&line, _| included(line));
                        result.branches.retain(|&line, _| included(line));
                    }
                    None => return None,
                }
            }

            // PathBuf::push uses native separators on Windows.
            #[cfg(windows)]
            let rel_path = PathBuf::from(rel_path.to_str().unwrap().replace('\\', "/"));

            for filter in file_filter.create(&abs_path) {
                match filter {
                    crate::FilterType::Both(number) => {
                        result.branches.remove(&number);
                        result.lines.remove(&number);
                    }
                    crate::FilterType::Line(number) => {
                        result.lines.remove(&number);
                    }
                    crate::FilterType::Branch(number) => {
                        result.branches.remove(&number);
                    }
                }
            }

            match filter_option {
                Some(true) if !is_covered(&result) => return None,
                Some(false) if is_covered(&result) => return None,
                _ => (),
            }

            Some((abs_path, rel_path, result))
        });

    results.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_only_drive_letter_case() {
        assert_eq!(recorded_path(r"c:\Users\Me"), "C:/Users/Me");
        assert_eq!(recorded_path("Src/main.rs"), "Src/main.rs");
        assert_eq!(recorded_path(""), "");
    }

    fn inputs(paths: &[&str]) -> CovResultMap {
        paths
            .iter()
            .map(|p| (p.to_string(), CovResult::default()))
            .collect()
    }

    #[derive(Default)]
    struct Case<'a> {
        root: Option<&'a Path>,
        prefix: Option<&'a str>,
        mapping: Option<PathMapping>,
        existing: bool,
        ignore: &'a [&'a str],
        keep: &'a [&'a str],
    }

    // Path equality on Windows alone would overlook backslashes in report names.
    fn assert_paths(paths: &[&str], expected: &[&str], case: Case<'_>) {
        let cwd = std::env::current_dir().unwrap();
        for separator in ["/", "\\"] {
            let input = paths
                .iter()
                .map(|p| (p.replace('/', separator), CovResult::default()))
                .collect();
            let results = rewrite_paths(
                input,
                case.mapping.clone(),
                case.root,
                case.prefix.map(Path::new),
                case.existing,
                case.ignore,
                case.keep,
                None,
                Default::default(),
            );
            let mut names = Vec::new();
            for (file, name, result) in results {
                assert_eq!(file, case.root.unwrap_or(&cwd).join(&name));
                assert_eq!(result, CovResult::default());
                names.push(name.into_os_string().into_string().unwrap());
            }
            names.sort();
            assert_eq!(names, expected, "input: {paths:?}, separator: {separator}");
        }
    }

    #[test]
    fn source_root_and_prefix() {
        assert_paths(&["main.cpp"], &["main.cpp"], Case::default());
        let root = canonicalize_path("tests").unwrap();
        for prefix in [
            "/home/worker/workspace",
            "C:/Users/worker/workspace",
            r"C:\Users\worker\workspace",
        ] {
            let path = format!("{prefix}/class/main.cpp");
            assert_paths(
                &[&path],
                &["class/main.cpp"],
                Case {
                    root: Some(&root),
                    prefix: Some(prefix),
                    existing: true,
                    ..Default::default()
                },
            );
            assert_paths(
                &[&path],
                &["class/main.cpp"],
                Case {
                    prefix: Some(&format!("{prefix}/")),
                    ..Default::default()
                },
            );
        }
        assert_paths(
            &["C:/src/workspace/main.cpp"],
            &["workspace/main.cpp"],
            Case {
                prefix: Some("C:/src/"),
                ..Default::default()
            },
        );
    }

    #[test]
    #[should_panic]
    fn reject_relative_source_root() {
        assert_paths(
            &[],
            &[],
            Case {
                root: Some(Path::new("tests")),
                existing: true,
                ..Default::default()
            },
        );
    }

    #[test]
    fn keep_subfolder_named_like_the_source_root() {
        let root = canonicalize_path("test").unwrap();
        assert_paths(
            &["test/main.rs"],
            &["test/main.rs"],
            Case {
                root: Some(&root),
                ..Default::default()
            },
        );
    }

    #[test]
    fn ignore_missing_files() {
        assert_paths(
            &["tests/class/main.cpp", "tests/class/doesntexist.cpp"],
            &["tests/class/main.cpp"],
            Case {
                existing: true,
                ..Default::default()
            },
        );
    }

    #[test]
    fn include_and_exclude_globs() {
        let paths = ["main.cpp", "mydir/prova.h", "mydir2/prova.h"];
        assert_paths(
            &paths[..2],
            &paths[..1],
            Case {
                ignore: &["mydir/*"],
                ..Default::default()
            },
        );
        assert_paths(
            &paths[..2],
            &paths[1..2],
            Case {
                keep: &["mydir/*"],
                ..Default::default()
            },
        );
        for globs in [["mydir/*", "mydir2/*"], ["mydir2/*", "mydir/*"]] {
            assert_paths(
                &paths,
                &paths[..1],
                Case {
                    ignore: &globs,
                    ..Default::default()
                },
            );
            assert_paths(
                &paths,
                &paths[1..],
                Case {
                    keep: &globs,
                    ..Default::default()
                },
            );
        }
        assert_paths(
            &[
                "main.rs",
                "foo/keep.rs",
                "foo/not_keep.cpp",
                "foo/bar_ignore.rs",
            ],
            &["foo/keep.rs"],
            Case {
                ignore: &["foo/bar_*.rs"],
                keep: &["foo/*.rs"],
                ..Default::default()
            },
        );
    }

    #[test]
    fn resolve_only_java_and_kotlin_partial_paths() {
        let root = canonicalize_path("test").unwrap();
        assert_paths(
            &["java/main.java", "test/java/main.java"],
            &["java/main.java"],
            Case {
                root: Some(&root),
                existing: true,
                ..Default::default()
            },
        );
        assert_paths(
            &["java/main.java", "kt/main.kt", "main.rs"],
            &["java/main.java", "kotlin/main.kt"],
            Case {
                root: Some(&root),
                existing: true,
                ..Default::default()
            },
        );
    }

    #[test]
    fn resolve_package_relative_to_checkout() {
        let root = canonicalize_path(".").unwrap();
        assert_paths(
            &["java/main.java", "kt/main.kt", "main.rs"],
            &["test/java/main.java", "test/kotlin/main.kt"],
            Case {
                root: Some(&root),
                existing: true,
                ..Default::default()
            },
        );
    }

    #[test]
    fn apply_mapping_before_existence_check() {
        assert_paths(
            &["class/main.cpp"],
            &["rewritten/main.cpp"],
            Case {
                mapping: Some(PathMapping::from([(
                    "class/main.cpp".into(),
                    "rewritten/main.cpp".into(),
                )])),
                ..Default::default()
            },
        );
        assert_paths(
            &["rewritten/main.cpp", "tests/class/main.cpp"],
            &["tests/class/main.cpp"],
            Case {
                mapping: Some(PathMapping::from([
                    ("rewritten/main.cpp".into(), "tests/class/main.cpp".into()),
                    ("tests/class/main.cpp".into(), "rewritten/main.cpp".into()),
                ])),
                existing: true,
                ..Default::default()
            },
        );
    }

    #[test]
    fn apply_mapping_before_prefix_and_source_root() {
        let root = canonicalize_path("tests").unwrap();
        for (recorded, key, prefix) in [
            ("/build/file", "/build/file", "/build"),
            ("C:/build/file", "C:/build/file", "C:/build"),
            ("C:/build/file", "c:/build/file", "C:/build"),
            ("C:/build/file", "C:/build/file", "c:/build"),
            ("C:/build/file", "c:/build/file", "c:/build"),
        ] {
            assert_paths(
                &[recorded],
                &["tests/class/main.cpp"],
                Case {
                    prefix: Some(prefix),
                    mapping: Some(PathMapping::from([(
                        key.into(),
                        "tests/class/main.cpp".into(),
                    )])),
                    existing: true,
                    ..Default::default()
                },
            );
            assert_paths(
                &[recorded],
                &["class/main.cpp"],
                Case {
                    root: Some(&root),
                    prefix: Some(prefix),
                    mapping: Some(PathMapping::from([(key.into(), "class/main.cpp".into())])),
                    existing: true,
                    ..Default::default()
                },
            );
        }
    }

    #[test]
    fn filter_by_coverage() {
        let mut files = inputs(&["covered.cpp", "uncovered.cpp"]);
        files.get_mut("covered.cpp").unwrap().lines.insert(42, 1);
        files.get_mut("uncovered.cpp").unwrap().lines.insert(42, 0);
        for (covered, name) in [(true, "covered.cpp"), (false, "uncovered.cpp")] {
            let results = rewrite_paths(
                files.clone(),
                None,
                None,
                None,
                false,
                &[""; 0],
                &[""; 0],
                Some(covered),
                Default::default(),
            );
            assert_eq!(
                results,
                vec![(
                    std::env::current_dir().unwrap().join(name),
                    PathBuf::from(name),
                    files[name].clone()
                )]
            );
        }
    }

    #[test]
    fn filter_lines_and_branches() {
        let mut coverage = CovResult::default();
        for line in 1..=26 {
            coverage.lines.insert(line, 1);
            coverage.branches.insert(line, vec![true]);
        }
        let filter = crate::FileFilter::new(
            Some(regex::Regex::new("excluded line").unwrap()),
            Some(regex::Regex::new("skip line start").unwrap()),
            Some(regex::Regex::new("skip line end").unwrap()),
            Some(regex::Regex::new("excluded branch").unwrap()),
            Some(regex::Regex::new("skip branch start").unwrap()),
            Some(regex::Regex::new("skip branch end").unwrap()),
            Some(PathBuf::from("test/java/skip.json")),
        );
        let mut files = CovResultMap::default();
        files.insert(r"test\java\skip.java".into(), coverage);
        let results = rewrite_paths(
            files,
            None,
            Some(&canonicalize_path("test").unwrap()),
            None,
            true,
            &[""; 0],
            &[""; 0],
            None,
            filter,
        );
        assert_eq!(results.len(), 1);
        let result = &results[0].2;
        assert_eq!(
            result.lines.keys().copied().collect::<Vec<_>>(),
            [1, 2, 3, 5, 8, 9, 10, 11, 12, 13, 14, 15, 16, 26]
        );
        assert_eq!(
            result.branches.keys().copied().collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 15, 16, 17, 26]
        );
    }

    #[test]
    fn test_normalize_path() {
        assert_eq!(
            normalize_path("./foo/bar", true).unwrap(),
            PathBuf::from("foo/bar")
        );
        assert_eq!(
            normalize_path("./foo//bar", true).unwrap(),
            PathBuf::from("foo/bar")
        );
        assert_eq!(
            normalize_path("./foo/./bar/./oof/", true).unwrap(),
            PathBuf::from("foo/bar/oof")
        );
        assert_eq!(
            normalize_path("./foo/../bar/./oof/", true).unwrap(),
            PathBuf::from("bar/oof")
        );
        assert!(normalize_path("../bar/oof/", true).is_none());
        assert!(normalize_path("bar/foo/../../../oof/", true).is_none());
    }

    #[test]
    fn normalize_absolute_paths_without_crossing_the_root() {
        let root = std::env::current_dir()
            .unwrap()
            .ancestors()
            .last()
            .unwrap()
            .to_owned();
        assert_eq!(
            normalize_path(root.join("a/../b"), false),
            Some(root.join("b"))
        );
        assert!(normalize_path(root.join("../b"), false).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn preserve_windows_prefixes() {
        for root in [r"C:\", r"\\server\share\"] {
            let path = Path::new(root);
            assert_eq!(
                normalize_path(path.join(r"a\..\b"), false),
                Some(path.join("b"))
            );
        }
    }

    #[test]
    fn test_has_no_parent() {
        assert!(has_no_parent("foo.bar"));
        assert!(has_no_parent("foo"));
        assert!(!has_no_parent("/foo.bar"));
        assert!(!has_no_parent("./foo.bar"));
        assert!(!has_no_parent("../foo.bar"));
        assert!(!has_no_parent("foo/foo.bar"));
        assert!(!has_no_parent("bar/foo/foo.bar"));
        assert!(!has_no_parent("/"));
        assert!(!has_no_parent("/foo/bar.oof"));
    }
}
