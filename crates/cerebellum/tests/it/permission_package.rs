//! `cerebellum-permissions` is built as one with this package.

use std::path::{Path, PathBuf};

fn rules() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../cerebellum-permissions")
}

fn read(path: PathBuf) -> String {
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The rules keep a removal that a build couldn't read, and a newer version tries
/// it again. They compare their own package's version, so it has to be this one's.
#[test]
fn the_permission_rules_have_the_modules_version() {
    let manifest = read(rules().join("Cargo.toml"));
    let versions: Vec<_> = manifest
        .lines()
        .take_while(|line| *line != "[features]")
        .filter_map(|line| line.strip_prefix("version = "))
        .collect();
    assert_eq!(versions, [format!("\"{}\"", env!("CARGO_PKG_VERSION"))]);
}

/// A release is refused when the program holds the marker of a library's fixtures
/// for tests. The program of a test build does hold them all, so the search looks
/// for the right bytes in the right place. Fixtures need an unoptimized build.
#[cfg(debug_assertions)]
#[test]
fn a_test_build_of_the_program_holds_the_markers_that_a_release_is_searched_for() {
    let markers: Vec<_> = include_str!("../../../../scripts/release-build.sh")
        .lines()
        .skip_while(|line| *line != "readonly TEST_SUPPORT_MARKERS=(")
        .skip(1)
        .take_while(|line| *line != ")")
        .map(str::trim)
        .collect();
    assert_eq!(markers.len(), 6, "one for each library with fixtures");
    let program = std::fs::read(env!("CARGO_BIN_EXE_ck-cerebellum")).unwrap();
    for marker in markers {
        assert!(marker.len() > 30);
        assert!(
            program
                .windows(marker.len())
                .any(|bytes| bytes == marker.as_bytes()),
            "a program with the fixtures doesn't contain {marker}"
        );
    }
}

/// Both build scripts have to compile the same validators and provenance. A
/// second copy of one could answer differently for the same key.
#[test]
fn both_build_scripts_compile_the_same_checks() {
    let script = read(rules().join("build.rs"));
    for (module, path) in [
        (
            "app_commands_review",
            "../cerebellum/app_commands_review.rs",
        ),
        ("build_provenance", "../build-provenance.rs"),
        (
            "host_builtins",
            "../cerebellum-ability/src/package/builtin/host.rs",
        ),
        (
            "picture_text_review",
            "../cerebellum/picture_text_review.rs",
        ),
        (
            "readers_review_binding",
            "../cerebellum/readers_review_binding.rs",
        ),
        (
            "readers_review_paths",
            "../cerebellum/readers_review_paths.rs",
        ),
        ("release_cargo_config", "../release-cargo-config.rs"),
        ("review_keys", "../cerebellum/review_keys.rs"),
    ] {
        let declared = format!("#[path = \"{path}\"]\nmod {module};\n");
        assert!(script.contains(&declared), "{module}");
        assert!(rules().join(path).is_file(), "{path}");
    }
    let own = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs"));
    for script in [own, script] {
        assert!(script.contains("    build_provenance::bind();\n"));
    }
}
