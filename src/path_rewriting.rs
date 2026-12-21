use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde_json::Value;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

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
    // Copied from Cargo sources: https://github.com/rust-lang/cargo/blob/911f0b94e5c10f514b13affbeccd5fd2661a32d9/src/cargo/util/paths.rs#L60
    let mut components = path.as_ref().components().peekable();
    let mut ret = if let Some(c @ Component::Prefix(..)) = components.peek().cloned() {
        components.next();
        PathBuf::from(c.as_os_str())
    } else {
        PathBuf::new()
    };

    for component in components {
        match component {
            Component::Prefix(..) => unreachable!(),
            Component::RootDir => {
                ret.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !ret.pop() {
                    if warn_on_failure {
                        eprintln!(
                            "Warning: {:?} cannot be normalized because of \"..\", so skip it.",
                            path.as_ref()
                        );
                    }
                    return None;
                }
            }
            Component::Normal(c) => {
                ret.push(c);
            }
        }
    }
    Some(ret)
}

// Coverage and prefix arguments can come from Windows even on a Unix host.
fn recorded_path(path: &str) -> String {
    let mut path = path.replace('\\', "/");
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
    fn new(source_dir: Option<&Path>, prefix: Option<&Path>, mapping: Option<Value>) -> Self {
        let root = source_dir.map(Path::to_owned).unwrap_or_else(|| {
            std::env::current_dir().expect("Cannot determine the current directory")
        });
        assert!(root.is_absolute());
        let prefix = prefix.map(|path| match path.to_str() {
            Some(path) => PathBuf::from(recorded_path(path)),
            None => path.to_owned(),
        });
        let mut paths = FxHashMap::default();
        if let Some(Value::Object(entries)) = mapping {
            for (from, to) in entries {
                let to = to.as_str().expect("Invalid path mapping");
                paths.insert(recorded_path(&from), PathBuf::from(recorded_path(to)));
            }
        }
        Self {
            root,
            prefix,
            mapping: paths,
        }
    }

    fn report_path(&self, recorded: &str) -> Option<PathBuf> {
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
        let path = normalize_path(path, true)?;
        Some(match path.strip_prefix(&self.root) {
            Ok(relative) => relative.to_owned(),
            Err(_) => path,
        })
    }

    fn filesystem_path(&self, report_path: &Path) -> PathBuf {
        self.root.join(report_path)
    }
}

pub fn rewrite_paths(
    result_map: CovResultMap,
    path_mapping: Option<Value>,
    source_dir: Option<&Path>,
    prefix_dir: Option<&Path>,
    filter: CoverageFilter,
) -> Vec<ResultTuple> {
    let resolver = PathResolver::new(source_dir, prefix_dir, path_mapping);
    let paths = result_map.into_iter().filter_map(|(path, result)| {
        let rel_path = resolver.report_path(&path)?;

        Some((rel_path, result))
    });
    let mut resolved = FxHashMap::default();
    crate::add_results(paths, &mut resolved);

    if let Some(root) = source_dir {
        crate::jvm_paths::resolve_partial_paths(root, &mut resolved, &filter.ignore);
    }

    resolved
        .into_par_iter()
        .filter_map(|(name, mut result)| {
            let file = resolver.filesystem_path(&name);
            filter.apply(&file, &name, &mut result)?;
            let name = PathBuf::from(name.to_str().unwrap().replace('\\', "/"));
            Some((file, name, result))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        mapping: Option<Value>,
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
            let mut filter = CoverageFilter::new(case.ignore, case.keep);
            filter.ignore_not_existing = case.existing;
            let results = rewrite_paths(
                input,
                case.mapping.clone(),
                case.root,
                case.prefix.map(Path::new),
                filter,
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
                mapping: Some(json!({"class/main.cpp":"rewritten/main.cpp"})),
                ..Default::default()
            },
        );
        assert_paths(
            &["rewritten/main.cpp", "tests/class/main.cpp"],
            &["tests/class/main.cpp"],
            Case {
                mapping: Some(
                    json!({"rewritten/main.cpp":"tests/class/main.cpp", "tests/class/main.cpp":"rewritten/main.cpp"}),
                ),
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
                    mapping: Some(json!({(key):"tests/class/main.cpp"})),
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
                    mapping: Some(json!({(key):"class/main.cpp"})),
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
                CoverageFilter {
                    covered: Some(covered),
                    ..Default::default()
                },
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
            CoverageFilter {
                ignore_not_existing: true,
                files: filter,
                ..Default::default()
            },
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
