//! No test may send Apple Mail an event.
//!
//! Mail events are closed in every process until its program opens them, and a
//! build that contains tests can't open them for the module. These scans keep
//! it that way: one place sends events, it checks first, and only the module's
//! production entry and the two attended desk programs open them. Every other known way
//! to script an application is refused by name, outside an exact list. They read
//! source, so they run on every host.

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
const INBOX_PROBE: &str = "crates/cerebellum/examples/mail_inbox_probe/run.rs";

/// These tests call the module's opener to show that it does nothing.
const OPENER_TESTS: &[&str] = &[
    "crates/cerebellum-macos/src/apple_mail/tests.rs",
    "crates/cerebellum/src/ability_use/host_command/mail/native.rs",
    "crates/cerebellum/src/mail_address/apple/native.rs",
];

/// Names that every other way to reach Mail has to use: the script runner, the
/// Foundation classes, Scripting Bridge and the Carbon calls.
const OTHER_ROUTES: &[&str] = &[
    "osascript",
    "NSAppleScript",
    "NSAppleEventDescriptor",
    "ScriptingBridge",
    "SBApplication",
    "AESend",
];

/// Everything the repository ships or runs. The extension's files and the
/// scripts could start a script runner as well as the Rust code could.
const SCANNED: &[&str] = &["crates", "scripts", "extension", "abilities"];

/// The exact uses of those names, with how often each file has one. None but
/// the first reaches Mail. The others are examples that a person starts by hand
/// and that no build ships.
const ALLOWED_ROUTES: &[(&str, &str, usize, &str)] = &[
    (
        SENDER,
        "AESend",
        2,
        "the declaration and the one checked call of AESendMessage",
    ),
    (
        "crates/cerebellum-macos/examples/observed_stage_cost.rs",
        "osascript",
        1,
        "asks System Events which app is in front",
    ),
    (
        "crates/cerebellum-macos/examples/showmenu_focus.rs",
        "osascript",
        3,
        "asks System Events which app is in front and quits its own TextEdit",
    ),
    (
        "crates/cerebellum-macos/examples/unfocused_keystroke.rs",
        "osascript",
        4,
        "asks System Events which app is in front, and types into, reads and quits its own TextEdit",
    ),
    (
        "crates/cerebellum-macos/examples/unfocused_pointer.rs",
        "osascript",
        3,
        "asks System Events which app is in front, and reads and quits its own TextEdit",
    ),
    (
        "crates/cerebellum/examples/live_native_click.rs",
        "osascript",
        1,
        "quits the Calculator it launched",
    ),
    (
        "crates/cerebellum/examples/live_native_menu.rs",
        "osascript",
        1,
        "quits the TextEdit it launched",
    ),
    (
        "crates/cerebellum/examples/live_synthetic_input.rs",
        "osascript",
        1,
        "asks System Events which app is in front",
    ),
    (
        "crates/cerebellum/examples/v13_desk_arms.rs",
        "osascript",
        1,
        "sets up and reads its own TextEdit and Finder windows, partly through System Events",
    ),
    (
        "crates/cerebellum/examples/verification_tab_probe.rs",
        "osascript",
        1,
        "asks System Events to bring the browser it launched to the front",
    ),
    (
        "crates/cerebellum-permissions/src/computer_grants/shared_runtimes.rs",
        "osascript",
        1,
        "names it as a program that no lasting permission may cover, and never starts it",
    ),
    (
        "crates/cerebellum-permissions/src/computer_grants/tests/terminal_apps.rs",
        "osascript",
        1,
        "the test of that rule",
    ),
];

fn workspace() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
}

fn files(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("list sources") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            // Build output and installed packages are not in the repository.
            if !path.ends_with("target") && !path.ends_with("node_modules") {
                files(&path, found);
            }
        } else if !path.ends_with("tests/it/mail_events.rs") {
            // This file names the symbols in order to look for them.
            found.push(path);
        }
    }
}

fn is_rust(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "rs")
}

fn relative(file: &Path) -> String {
    let path = file.strip_prefix(workspace()).expect("workspace file");
    path.to_string_lossy().replace('\\', "/")
}

/// Every file that names `symbol`, tests and examples included, with how
/// often. Comment lines don't count.
fn uses(symbol: &str) -> Vec<(String, usize)> {
    let mut sources = Vec::new();
    files(&workspace().join("crates"), &mut sources);
    sources.retain(|file| is_rust(file));
    assert!(sources.len() > 500, "the scan missed most of the workspace");
    let mut found: Vec<_> = sources
        .iter()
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
            (count > 0).then(|| (relative(file), count))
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
    let code = code(SENDER);
    let send = function_body(&code, "pub(super) fn send<T>");
    let checked = send.find("if !events_open()").expect("the closed check");
    let issued = send.find("on_issue()").expect("the issue callback");
    let sent = send.find("AESendMessage(").expect("the event");
    assert!(checked < issued && issued < sent);
    assert!(code.contains("static EVENTS_OPEN: AtomicBool = AtomicBool::new(false);"));
}

/// macOS asks the person about Mail only where the program lets it: in the
/// question itself, and for the Mail commands, which the person approves one by
/// one. A process handle says whether it may, and `never_asking` takes that away.
#[test]
fn reading_mail_never_makes_macos_ask_and_no_test_reaches_the_question() {
    // The declaration and one call.
    let asks = "AEDeterminePermissionToAutomateTarget";
    assert_eq!(uses(asks), [(SENDER.to_owned(), 2)]);
    let sender = code(SENDER);
    let permission = function_body(&sender, "pub(super) fn permission(");
    let checked = permission.find("if !events_open()").expect("the check");
    assert!(checked < permission.find(asks).expect("the call"));

    let seam = code(SEAM);
    let quiet = function_body(&seam, "pub fn never_asking(");
    assert!(quiet.contains("may_ask: false"));
    let exchange = function_body(&seam, "fn exchange<");
    assert!(exchange.contains("event.send(ticks, self.may_ask,"));

    let inbox = code("crates/cerebellum-macos/src/apple_mail/inbox.rs");
    let status = function_body(&inbox, "pub fn permission(");
    assert!(status.contains("native::permission(self.pid, false)"));
    let ask = function_body(&inbox, "pub fn ask_permission(");
    assert!(ask.contains("native::permission(self.pid, true)"));
    assert_eq!(inbox.matches("native::permission(").count(), 2);
    let read = function_body(&inbox, "fn read_received(");
    assert!(read.contains("let quiet = self.never_asking();"));
    assert!(read.contains("quiet.exchange("));
    assert_eq!(inbox.matches("exchange(").count(), 1);
    assert_eq!(inbox.matches(".send(").count(), 0);
    // The question itself, the worker's way to it, and the save in settings.
    assert_eq!(
        users("ask_permission"),
        [
            "crates/cerebellum-macos/src/apple_mail/inbox.rs",
            "crates/cerebellum-macos/src/apple_mail/tests.rs",
            "crates/cerebellum/src/mail_address/apple/native.rs",
            "crates/cerebellum/src/mail_address/reads_tests.rs",
            "crates/cerebellum/src/mail_address/worker.rs",
            "crates/cerebellum/src/management_dispatch/ability_access/grant.rs",
        ]
    );
}

/// How often each file has one of [`OTHER_ROUTES`], inside longer names, macros
/// and text too. Only whole-line Rust comments don't count.
fn other_routes(file: &Path) -> Vec<(&'static str, usize)> {
    let bytes = std::fs::read(file).expect("read source");
    let mut source = String::from_utf8_lossy(&bytes).into_owned();
    if is_rust(file) {
        let code = |line: &&str| !line.trim_start().starts_with("//");
        source = source.lines().filter(code).collect::<Vec<_>>().join("\n");
    }
    OTHER_ROUTES
        .iter()
        .map(|name| (*name, source.matches(name).count()))
        .filter(|(_, count)| *count > 0)
        .collect()
}

#[test]
fn nothing_else_uses_another_way_to_script_an_application() {
    let mut scanned = Vec::new();
    for directory in SCANNED {
        let before = scanned.len();
        files(&workspace().join(directory), &mut scanned);
        assert!(scanned.len() > before, "{directory} has no files");
    }
    let mut found: Vec<_> = scanned
        .iter()
        .flat_map(|file| {
            let path = relative(file);
            other_routes(file)
                .into_iter()
                .map(move |(name, count)| (path.clone(), name, count))
        })
        .collect();
    found.sort();
    let mut allowed: Vec<_> = ALLOWED_ROUTES
        .iter()
        .map(|(path, name, count, reason)| {
            assert!(!reason.is_empty(), "{path}");
            ((*path).to_owned(), *name, *count)
        })
        .collect();
    allowed.sort();
    assert_eq!(found, allowed);
}

#[test]
fn only_the_production_entry_and_the_attended_programs_open_mail_events() {
    assert_eq!(users("open_events"), [SEAM, SENDER]);

    let mut module = users("open_events_for_module");
    module.retain(|path| !OPENER_TESTS.contains(&path.as_str()));
    assert_eq!(module, [SEAM, ENTRY]);
    let entry = code(ENTRY);
    // Without this call Mail would not work in a release.
    let production = function_body(&entry, "pub async fn run_entry()");
    assert!(production.contains("open_events_for_module();"));
    // A build without a review key of either Mail ability must not even compile
    // the call.
    let source = std::fs::read_to_string(workspace().join(ENTRY)).expect("read source");
    assert!(source.contains(
        "#[cfg(all(target_os = \"macos\", any(app_commands_reviewed, mail_address_reviewed)))]\n    \
         cerebellum_macos::apple_mail::open_events_for_module();"
    ));
    assert_eq!(
        entry.matches("open_events_for_module").count(),
        1,
        "the entry tests use must leave Mail events closed"
    );

    assert_eq!(
        users("open_events_for_attended_check"),
        [SEAM, INBOX_PROBE, DESK_CHECK]
    );
    // The speed probe reads whatever account Mail has, so it must refuse the
    // operator's own computer before it can send anything.
    let probe = code(INBOX_PROBE);
    let machine = probe.find("if !virtual_machine()").expect("the VM check");
    let approved = probe
        .find("if !mail_desk::attended_run_ready()")
        .expect("the approval check");
    let opened = probe
        .find("open_events_for_attended_check()")
        .expect("the opener");
    assert!(machine < opened && approved < opened);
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
