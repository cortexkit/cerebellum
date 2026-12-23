use std::path::Path;
use std::process::Command;

/// The helper finds the classes of EventKit and Foundation by name while it
/// runs, so a linker that drops both frameworks makes a program that starts and
/// then finds no calendar. Which linker does that depends on the version of
/// Xcode, so the release's own check runs on each one that builds the tests.
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "the release's check reads the built file with otool and doesn't start it"
)]
fn the_helper_is_linked_to_every_framework_it_looks_classes_up_in() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let checked = Command::new("bash")
        .current_dir(root)
        .args(["scripts/release/check-helper-image.sh", "--unsigned"])
        .args([env!("CARGO_BIN_EXE_ck-cerebellum-pim"), "pim"])
        .output()
        .unwrap();
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
}
