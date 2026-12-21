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
fn merge_aliases_before_filtering_coverage() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let input = record("build/src/lib.rs", 2) + &record("src/./lib.rs", 3);
    fs::write(dir.join("coverage.info"), input).unwrap();
    let lcov = report(dir, "coverage.info", &["-p", "build", "-t", "lcov"]);
    assert_eq!(lcov.matches("SF:").count(), 1);
    assert!(lcov.lines().any(|line| line == "DA:1,5"));
}
