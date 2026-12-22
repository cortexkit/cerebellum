//! No test may send Apple Mail an event.
//!
//! Mail events are closed in every process until its program opens them, and a
//! build that contains tests can't open them for the module. These scans keep
//! it that way: one place sends events, it checks first, and only the module's
//! production entry and the attended desk check open them. They read source, so
//! they run on every host.

use std::path::{Path, PathBuf};

use super::private_data_write_scan::function_body;
use crate::support::source_scan;

/// This file links the same `cerebellum-macos` build as the module binary the
/// other integration tests start, so this covers those child processes too.
#[cfg(target_os = "macos")]
const _: () = assert!(
    !cerebellum_macos::apple_mail::MODULE_CAN_SEND,
    "a test build must not be able to send Apple Mail an event"
);

const SENDER: &str = "crates/cerebellum-macos/src/apple_mail/native.rs";
const SEAM: &str = "crates/cerebellum-macos/src/apple_mail/mod.rs";
const ENTRY: &str = "crates/cerebellum/src/lib.rs";
const BINARY: &str = "crates/cerebellum/src/main.rs";
const DESK_CHECK: &str = "crates/cerebellum/src/ability_use/host_command/mail/desk.rs";

/// These tests call the module's opener to show that it does nothing.
const OPENER_TESTS: &[&str] = &[
    "crates/cerebellum-macos/src/apple_mail/tests.rs",
    "crates/cerebellum/src/ability_use/host_command/mail/native.rs",
];

fn workspace() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
}

fn rust_files(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("list sources") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// Every file that names `symbol`, tests and examples included, with how
/// often. Comment lines don't count.
fn uses(symbol: &str) -> Vec<(String, usize)> {
    let mut files = Vec::new();
    rust_files(&workspace().join("crates"), &mut files);
    assert!(files.len() > 500, "the scan missed most of the workspace");
    let mut found: Vec<_> = files
        .iter()
        // This file names the symbols in order to look for them.
        .filter(|file| !file.ends_with("tests/it/mail_events.rs"))
        .filter_map(|file| {
            let source = std::fs::read_to_string(file).expect("read source");
            let lines: Vec<_> = source
                .lines()
                .enumerate()
                .filter(|(_, line)| !line.trim_start().starts_with("//"))
                .collect();
            let count = source_scan::tokens(&lines)
                .iter()
                .filter(|(_, token)| *token == symbol)
                .count();
            (count > 0).then(|| {
                let path = file.strip_prefix(workspace()).expect("workspace file");
                (path.to_string_lossy().replace('\\', "/"), count)
            })
        })
        .collect();
    found.sort();
    found
}

fn users(symbol: &str) -> Vec<String> {
    uses(symbol).into_iter().map(|(path, _)| path).collect()
}

fn code(path: &str) -> String {
    let source = std::fs::read_to_string(workspace().join(path)).expect("read source");
    source_scan::shipped_code(&source)
}

#[test]
fn one_call_sends_mail_events_and_it_refuses_while_they_are_closed() {
    // The declaration and one call.
    assert_eq!(uses("AESendMessage"), [(SENDER.to_owned(), 2)]);
    assert!(uses("AESend").is_empty());
    let code = code(SENDER);
    let send = function_body(&code, "pub(super) fn send<T>");
    let checked = send.find("if !events_open()").expect("the closed check");
    let issued = send.find("on_issue()").expect("the issue callback");
    let sent = send.find("AESendMessage(").expect("the event");
    assert!(checked < issued && issued < sent);
    assert!(code.contains("static EVENTS_OPEN: AtomicBool = AtomicBool::new(false);"));
}

#[test]
fn only_the_production_entry_and_the_attended_check_open_mail_events() {
    assert_eq!(users("open_events"), [SEAM, SENDER]);

    let mut module = users("open_events_for_module");
    module.retain(|path| !OPENER_TESTS.contains(&path.as_str()));
    assert_eq!(module, [SEAM, ENTRY]);
    let entry = code(ENTRY);
    // Without this call Mail would not work in a release.
    let production = function_body(&entry, "pub async fn run_entry()");
    assert!(production.contains("open_events_for_module();"));
    assert_eq!(
        entry.matches("open_events_for_module").count(),
        1,
        "the entry tests use must leave Mail events closed"
    );

    assert_eq!(users("open_events_for_attended_check"), [SEAM, DESK_CHECK]);
}

/// The compiler does the check. Linux never compiles it, so this only makes
/// sure that it stays.
#[test]
fn an_optimised_macos_build_that_cannot_open_mail_events_does_not_compile() {
    let check = "#[cfg(all(target_os = \"macos\", not(debug_assertions)))]\n\
                 const _: () = assert!(\n    cerebellum_macos::apple_mail::MODULE_CAN_SEND,";
    let source = std::fs::read_to_string(workspace().join(BINARY)).expect("read source");
    assert!(source.contains(check));
}
