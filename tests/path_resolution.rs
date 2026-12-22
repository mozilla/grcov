use std::fs;
use std::path::Path;
use std::process::Command;

fn report(dir: &Path, input: &str, options: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_grcov"))
        .current_dir(dir)
        .arg(input)
        .args(options)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn record(path: &str, hits: u32) -> String {
    format!("SF:{path}\nDA:1,{hits}\nend_of_record\n")
}

#[test]
fn firefox_build_and_local_checkout_use_different_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // Firefox CI strips the build prefix without access to the build tree.
    let prefix = dir.join("build/gecko");
    let source = "js/src/jit/BitSet.cpp";
    let recorded = prefix.join(source);
    fs::write(dir.join("raw.info"), record(recorded.to_str().unwrap(), 42)).unwrap();
    let lcov = report(
        dir,
        "raw.info",
        &["-p", prefix.to_str().unwrap(), "-t", "lcov"],
    );
    assert!(lcov.lines().any(|line| line == format!("SF:{source}")));

    // The bot consumes that LCOV alongside records absent from its checkout.
    let checkout = dir.join("mozilla-central");
    fs::create_dir_all(checkout.join("js/src/jit")).unwrap();
    fs::write(checkout.join(source), "int x;\n").unwrap();
    fs::write(dir.join("ci.info"), lcov + &record("generated.cpp", 1)).unwrap();
    let args = [
        "-s",
        "mozilla-central",
        "--ignore-not-existing",
        "-t",
        "files",
    ];
    assert_eq!(report(dir, "ci.info", &args).trim(), source);
}

#[test]
fn relative_paths_work_from_the_repository_root() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "fn main() {}\n").unwrap();
    fs::write(dir.join("coverage.info"), record("src/lib.rs", 1)).unwrap();
    let args = ["--ignore-not-existing", "-t", "files"];
    assert_eq!(report(dir, "coverage.info", &args).trim(), "src/lib.rs");
}

#[test]
fn parent_components_are_resolved_against_the_source_root() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("bar")).unwrap();
    fs::write(dir.join("x.cpp"), "").unwrap();
    fs::write(dir.join("bar/in.cpp"), "").unwrap();
    let input = record("../x.cpp", 1) + &record("../bar/in.cpp", 2);
    fs::write(dir.join("coverage.info"), input).unwrap();

    let args = ["-s", "bar", "--ignore-not-existing", "-t", "files"];
    let files = report(dir, "coverage.info", &args);
    let external = grcov::canonicalize_path(dir.join("x.cpp")).unwrap();
    let external = external.to_str().unwrap().replace('\\', "/");
    assert_eq!(files.lines().count(), 2);
    assert!(files.lines().any(|name| name == external));
    assert!(files.lines().any(|name| name == "in.cpp"));
}

#[test]
fn merge_aliases_before_filtering_coverage() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let input = record("build/src/lib.rs", 2) + &record("src/./lib.rs", 3);
    fs::write(dir.join("coverage.info"), input).unwrap();
    let lcov = report(dir, "coverage.info", &["-p", "build", "-t", "lcov"]);
    assert_eq!(lcov.matches("SF:").count(), 1);
    assert!(lcov.lines().any(|line| line == "DA:1,5"));
}

#[test]
fn source_lookup_does_not_change_the_report_path() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("coverage.info"), record("src/lib.rs", 1)).unwrap();
    let args = ["-s", "src", "-t", "files"];
    assert_eq!(report(dir, "coverage.info", &args).trim(), "src/lib.rs");
    fs::write(dir.join("src/lib.rs"), "fn main() {}\n").unwrap();
    assert_eq!(report(dir, "coverage.info", &args).trim(), "src/lib.rs");
    let mut args = args.to_vec();
    args.push("--ignore-not-existing");
    assert!(report(dir, "coverage.info", &args).is_empty());
    args.extend(["-p", "src"]);
    assert_eq!(report(dir, "coverage.info", &args).trim(), "lib.rs");
}

#[test]
fn absolute_paths_under_the_current_directory_are_relative_by_default() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let root = grcov::canonicalize_path(dir).unwrap();
    let path = root.join("src/lib.rs");
    fs::write(dir.join("coverage.info"), record(path.to_str().unwrap(), 1)).unwrap();
    assert_eq!(
        report(dir, "coverage.info", &["-t", "files"]).trim(),
        "src/lib.rs"
    );
}

#[cfg(unix)]
#[test]
fn preserve_symlink_names() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("target.rs"), "").unwrap();
    std::os::unix::fs::symlink("target.rs", dir.join("link.rs")).unwrap();
    fs::write(dir.join("coverage.info"), record("link.rs", 1)).unwrap();
    assert_eq!(
        report(
            dir,
            "coverage.info",
            &["-s", ".", "--ignore-not-existing", "-t", "files"]
        )
        .trim(),
        "link.rs"
    );
}

#[test]
fn only_unresolved_jvm_paths_need_a_source_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for folder in ["one/pkg", "two/pkg"] {
        fs::create_dir_all(dir.join(folder)).unwrap();
        fs::write(dir.join(folder).join("A.java"), "").unwrap();
    }
    fs::write(dir.join("one/pkg/B.kt"), "").unwrap();
    let input = record("one/pkg/A.java", 1)
        + &record("pkg/A.java", 2)
        + &record("pkg/B.kt", 3)
        + &record("one/pkg/B.kt", 4)
        + &record("missing.cpp", 1);
    fs::write(dir.join("coverage.info"), input).unwrap();
    let lcov = report(
        dir,
        "coverage.info",
        &["-s", ".", "--ignore-not-existing", "-t", "lcov"],
    );
    assert_eq!(lcov.matches("SF:").count(), 2);
    assert!(lcov.contains("SF:one/pkg/A.java"));
    assert!(lcov.contains("SF:one/pkg/B.kt"));
    assert!(lcov.lines().any(|line| line == "DA:1,7"));
    assert!(lcov.lines().any(|line| line == "DA:1,1"));
}

#[test]
fn windows_mapping_and_prefix_work_on_any_host() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("coverage.info"), record(r"c:\obj\foo.h", 3)).unwrap();
    fs::write(
        dir.join("map.json"),
        r#"{"C:/obj/foo.h":"D:\\build\\src\\foo.h"}"#,
    )
    .unwrap();
    let files = report(
        dir,
        "coverage.info",
        &[
            "--path-mapping",
            "map.json",
            "-p",
            r"d:\build",
            "-t",
            "files",
        ],
    );
    assert_eq!(files.trim(), "src/foo.h");
}

#[test]
fn filter_by_coverage_after_including_ranges_and_excluding_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let root = grcov::canonicalize_path(dir).unwrap().join("checkout");
    fs::create_dir(&root).unwrap();
    let mut input = String::new();
    for file in ["excluded.rs", "included.rs", "unlisted.rs"] {
        fs::write(root.join(file), "first\nsecond // skip\nthird\n").unwrap();
        input.push_str(&format!(
            "SF:build/{file}\nDA:1,0\nDA:2,1\nDA:3,2\nend_of_record\n"
        ));
    }
    fs::write(dir.join("coverage.info"), input).unwrap();
    let ranges = serde_json::json!({
        "./excluded.rs": [[1, 2]],
        (root.join("included.rs").to_str().unwrap()): [[2, 3]]
    });
    fs::write(dir.join("ranges.json"), ranges.to_string()).unwrap();
    let mut args = [
        "-s",
        "checkout",
        "-p",
        "build",
        "--incl-explicit",
        "ranges.json",
        "--excl-line",
        "skip",
        "-t",
        "files",
        "--filter",
        "covered",
    ];
    assert_eq!(report(dir, "coverage.info", &args).trim(), "included.rs");
    *args.last_mut().unwrap() = "uncovered";
    assert_eq!(report(dir, "coverage.info", &args).trim(), "excluded.rs");
}

#[test]
fn explicit_mapping_overrides_discovered_mapping() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("coverage.info"), record("alias.h", 1)).unwrap();
    fs::write(dir.join("linked-files-map.json"), r#"{"alias.h":"auto.h"}"#).unwrap();
    fs::write(dir.join("custom.json"), r#"{"alias.h":"explicit.h"}"#).unwrap();
    let args = ["linked-files-map.json", "-t", "files"];
    assert_eq!(report(dir, "coverage.info", &args).trim(), "auto.h");
    let mut args = args.to_vec();
    args.extend(["--path-mapping", "custom.json"]);
    assert_eq!(report(dir, "coverage.info", &args).trim(), "explicit.h");
}
