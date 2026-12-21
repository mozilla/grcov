use std::fs;
use std::process::Command;

fn reported_path(recorded: &str, files: &[&str], options: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    fs::create_dir(&root).unwrap();
    for file in files {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "fn main() {}\n").unwrap();
    }
    fs::write(
        dir.path().join("coverage.info"),
        format!("SF:{recorded}\nDA:1,1\nend_of_record\n"),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_grcov"))
        .current_dir(dir.path())
        .args(["coverage.info", "-s", "src", "-t", "files"])
        .args(options)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn accepts_paths_that_include_the_source_directory() {
    assert_eq!(
        reported_path("src/lib.rs", &["lib.rs"], &["--ignore-not-existing"]),
        "lib.rs"
    );
}

#[test]
fn prefers_an_existing_nested_file() {
    assert_eq!(
        reported_path(
            "src/lib.rs",
            &["lib.rs", "src/lib.rs"],
            &["--ignore-not-existing"]
        ),
        "src/lib.rs"
    );
}

#[test]
fn preserves_the_recorded_path_when_neither_file_exists() {
    assert_eq!(reported_path("src/missing.rs", &[], &[]), "src/missing.rs");
}

#[test]
fn rejects_a_directory_as_a_guessed_file() {
    assert_eq!(
        reported_path("src/lib.rs", &["lib.rs/child"], &["--ignore-not-existing"]),
        ""
    );
}

#[test]
fn explicit_prefix_prevents_additional_stripping() {
    for path in ["build/src/lib.rs", "src/lib.rs"] {
        assert_eq!(
            reported_path(path, &["lib.rs"], &["-p", "build"]),
            "src/lib.rs"
        );
    }
}

#[test]
fn explicit_prefix_can_remove_the_overlap() {
    assert_eq!(
        reported_path(
            "build/src/lib.rs",
            &["lib.rs"],
            &["-p", "build/src", "--ignore-not-existing"]
        ),
        "lib.rs"
    );
}
