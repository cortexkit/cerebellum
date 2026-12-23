use std::process::Command;

/// Every library that the shipped helper is linked to.
const LINKED: &str = include_str!("../../../../scripts/release/helper-otool-pim.txt");

/// The helper finds the classes of EventKit and Foundation by name while it
/// runs, so a linker that drops both frameworks makes a program that starts and
/// then finds no calendar. Which linker does that depends on the version of
/// Xcode, so this runs on each one that builds the tests.
///
/// Only a missing library counts here. A test of the whole workspace builds
/// this helper with the features that its neighbours want, and then it is
/// linked to more. The release checks the exact list on the program it ships.
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "otool reads the built file and doesn't start it"
)]
fn the_helper_is_linked_to_every_framework_it_looks_classes_up_in() {
    let output = Command::new("otool")
        .args(["-L", env!("CARGO_BIN_EXE_ck-cerebellum-pim")])
        .output()
        .unwrap();
    assert!(output.status.success());
    let linked = String::from_utf8(output.stdout).unwrap();
    let missing: Vec<&str> = LINKED
        .lines()
        .filter(|library| !linked.contains(&format!("\t{library} (")))
        .collect();
    assert!(missing.is_empty(), "missing: {missing:?}\n{linked}");
}
