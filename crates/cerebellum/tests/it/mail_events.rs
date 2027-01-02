//! No automated test may send a native Apple Event.
//!
//! Apple Events are closed in every process until its program opens them, and
//! a build that contains tests can't open them for the module. These scans keep
//! it that way: one place sends events and one reads Automation permission, both
//! check first, and only the module's production entry and the three attended desk
//! programs open them. Every other known way to script an application is refused
//! by name, outside an exact list. They read source, so they run on every host.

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

const NATIVE: &str = "crates/cerebellum-macos/src/apple_events/native.rs";
const SWITCH: &str = "crates/cerebellum-macos/src/apple_events/mod.rs";
const SEAM: &str = "crates/cerebellum-macos/src/apple_mail/mod.rs";
const PHOTOSHOP: &str = "crates/cerebellum-macos/src/photoshop";
/// What only a build with the feature `desk-probe` has: the scripts and Actions
/// that the attended check runs.
const PHOTOSHOP_DESK: &str = "crates/cerebellum-macos/src/photoshop/desk.rs";
const PHOTOSHOP_TESTS: &str = "crates/cerebellum-macos/src/photoshop/tests.rs";
const DICTIONARY: &str = "crates/cerebellum-macos/src/photoshop/dictionary.md";
const ENTRY: &str = "crates/cerebellum/src/lib.rs";
const BINARY: &str = "crates/cerebellum/src/main.rs";
const DESK_CHECK: &str =
    "crates/cerebellum-ability-service/src/ability_use/host_command/mail/desk.rs";
const INBOX_PROBE: &str = "crates/cerebellum/examples/mail_inbox_probe/run.rs";
const NOTES_SEAM: &str = "crates/cerebellum-macos/src/apple_notes/mod.rs";
const NOTES_CHECK: &str = "crates/cerebellum/examples/notes_desk_check/run.rs";
const PHOTOSHOP_CHECK: &str = "crates/cerebellum/examples/photoshop_desk_check/run.rs";

/// These tests call the module's opener to show that it does nothing.
const OPENER_TESTS: &[&str] = &[
    "crates/cerebellum-macos/src/apple_mail/tests.rs",
    "crates/cerebellum-macos/src/photoshop/tests.rs",
    "crates/cerebellum-ability-service/src/ability_use/host_command/mail/native.rs",
    "crates/cerebellum-ability-service/src/mail_address/apple/native.rs",
];

/// Known ways to script apps or check Automation permission: the script runner,
/// the Foundation classes, Scripting Bridge, the Carbon calls, and Photoshop's
/// own commands that run a script or an action, by name and by code.
const OTHER_ROUTES: &[&str] = &[
    "osascript",
    "NSAppleScript",
    "NSAppleEventDescriptor",
    "ScriptingBridge",
    "SBApplication",
    "AESend",
    "AEDeterminePermissionToAutomateTarget",
    "do javascript",
    "DjxM",
    "do action",
    // With the closing quote, because accessibility code has a `DoAction`.
    "DoAc\"",
];

/// Everything the repository ships or runs. The extension's files and the
/// scripts could start a script runner as well as the Rust code could.
const SCANNED: &[&str] = &["crates", "scripts", "extension", "abilities"];

/// The exact uses of those names, with how often each file has one. Apart from
/// the shared adapter code and the notes on Photoshop's dictionary, these are
/// desk programs a person starts by hand and code that only they are built with.
const ALLOWED_ROUTES: &[(&str, &str, usize, &str)] = &[
    (
        NATIVE,
        "AESend",
        2,
        "the declaration and the one checked call of AESendMessage",
    ),
    (
        NATIVE,
        "AEDeterminePermissionToAutomateTarget",
        2,
        "the declaration and the one checked read with prompting disabled",
    ),
    (
        DICTIONARY,
        "do javascript",
        1,
        "the list of commands that are never sent",
    ),
    (
        DICTIONARY,
        "DjxM",
        1,
        "the list of commands that are never sent",
    ),
    (
        DICTIONARY,
        "do action",
        1,
        "the list of commands that are never sent",
    ),
    (
        PHOTOSHOP_DESK,
        "DjxM",
        1,
        "runs one of the fixed scripts of the attended check, only with the feature `desk-probe`",
    ),
    (
        PHOTOSHOP_DESK,
        "DoAc\"",
        1,
        "runs an Action that the attended check has loaded itself, only with the feature `desk-probe`",
    ),
    (
        PHOTOSHOP_TESTS,
        "DjxM",
        1,
        "reads that event without sending it",
    ),
    (
        PHOTOSHOP_TESTS,
        "DoAc\"",
        1,
        "reads that event without sending it",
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
fn one_call_sends_apple_events_and_it_refuses_while_they_are_closed() {
    // The declaration and one call.
    assert_eq!(uses("AESendMessage"), [(NATIVE.to_owned(), 2)]);
    let native = code(NATIVE);
    let send = function_body(&native, "pub(crate) fn send<T,");
    let checked = send.find("if !events_open()").expect("the closed check");
    let issued = send.find("on_issue()").expect("the issue callback");
    let sent = send.find("AESendMessage(").expect("the event");
    assert!(checked < issued && issued < sent);
    assert!(code(SWITCH).contains("static EVENTS_OPEN: AtomicBool = AtomicBool::new(false);"));
}

#[test]
fn automation_is_read_only_while_open_and_never_prompts() {
    assert_eq!(
        uses("AEDeterminePermissionToAutomateTarget"),
        [(NATIVE.to_owned(), 2)]
    );
    let native = code(NATIVE);
    let read = function_body(&native, "pub(super) fn automation_status");
    let checked = read.find("if !events_open()").expect("the closed check");
    let called = read
        .find("permission_for(&target, false)")
        .expect("the check with prompting disabled");
    assert!(checked < called);
    let shared = function_body(&native, "fn permission_for(");
    assert!(shared.contains(
        "AEDeterminePermissionToAutomateTarget(&target.0, WILDCARD, WILDCARD, u8::from(may_ask))"
    ));
}

/// Every code that the Photoshop module can put into a request, in the order of
/// its source: what a request can name, the reading, the setting and the exporting
/// event, the export's options, the three values of `display dialogs`, and "every
/// document". A request that activates Photoshop, changes a document or another
/// setting, or runs a script needs a code that isn't here.
const PHOTOSHOP_CODES: &[&str] = &[
    "docu", "pADc", "ID  ", "pnam", "OMde", "DBch", "prop", "AUiL", "core", "getd", "core", "setd",
    "data", "8BIM", "Expr", "kfil", "furl", "fltp", "e643", "FmOp", "S4WC", "S4WB", "e006", "e013",
    "S4W2", "Qlty", "Trpc", "S4W9", "e051", "e052", "Nevr", "abso", "all ", "indx",
];

#[test]
fn photoshop_requests_use_a_fixed_set_of_codes_and_one_checked_send() {
    let mut sources = Vec::new();
    files(&workspace().join(PHOTOSHOP), &mut sources);
    sources.retain(|file| is_rust(file) && !file.ends_with("tests.rs"));
    sources.sort();
    let names: Vec<_> = sources.iter().map(|file| relative(file)).collect();
    let [desk, adapter, replies, requests] = &names[..] else {
        panic!("a new Photoshop source file needs the checks below: {names:?}");
    };
    // The next test is about that file.
    assert_eq!(desk, PHOTOSHOP_DESK);

    // `code` blanks text, so the codes come from the source as written.
    let source = std::fs::read_to_string(workspace().join(requests)).expect("read source");
    assert_eq!(event_codes(&source), PHOTOSHOP_CODES);
    let built = code(requests);
    assert_eq!(built.matches("Desc::event(").count(), 1);
    // Only these two are ever set. An export needs both, and puts both back.
    let sets: Vec<_> = built
        .lines()
        .filter(|line| line.contains("set(pid,"))
        .collect();
    assert_eq!(sets.len(), 2, "{sets:?}");
    assert!(sets[0].contains("set(pid, DISPLAY_DIALOGS, "));
    assert!(sets[1].contains("set(pid, CURRENT_DOCUMENT, "));
    assert_eq!(built.matches(", SET, ").count(), 1);
    // The only outside value is the private folder's path. No request has text.
    assert!(!built.contains("Desc::text("));
    assert!(!built.contains(".send("));
    // Only the file checked above builds descriptors.
    for other in [adapter, replies] {
        let other = code(other);
        assert!(!other.contains("Desc::"));
        let lines: Vec<_> = other.lines().enumerate().collect();
        assert!(!source_scan::tokens(&lines)
            .iter()
            .any(|(_, token)| *token == "code"));
    }

    let adapter = code(adapter);
    assert_eq!(adapter.matches("send(pid,").count(), 1);
    assert_eq!(adapter.matches(".send(ticks,").count(), 1);
    let exchange = function_body(&adapter, "fn checked_exchange<");
    let order = [
        "if !same_process()",
        "if !before()",
        "limit(Instant::now())",
        "send(limit)",
    ]
    .map(|step| exchange.find(step).expect(step));
    assert!(order.is_sorted(), "{order:?}");
}

/// Every four-letter code in a source file, in its order.
fn event_codes(source: &str) -> Vec<&str> {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .flat_map(|line| line.split("b\"").skip(1))
        .map(|rest| &rest[..4])
        .collect()
}

/// The scripts of the attended check, each with what no other script may have.
const DESK_SCRIPTS: &[(&str, &[&str])] = &[
    // It deletes the check's own set of Actions.
    ("actions.js", &["executeAction", "executeActionGet"]),
    ("busy.js", &[]),
    ("cleanup-status.js", &["executeActionGet"]),
    ("close.js", &["close"]),
    ("common.js", &[]),
    ("count-actions.js", &[]),
    ("front.js", &[]),
    ("load-actions.js", &["File", "load"]),
    (
        "make.js",
        &["close", "add", "executeAction", "executeActionGet"],
    ),
    ("open.js", &["open", "File"]),
    ("own-actions.js", &[]),
    ("state.js", &[]),
];

/// Words that do something, or show something, in Photoshop's scripting. A
/// script may have one only if [`DESK_SCRIPTS`] says so.
const DOING: &[&str] = &[
    "add",
    "alert",
    "beep",
    "bringToFront",
    "BridgeTalk",
    "close",
    "confirm",
    "createFolder",
    "doAction",
    "doJavaScript",
    "duplicate",
    "eval",
    "evalFile",
    "executeAction",
    "executeActionGet",
    "exportDocument",
    "File",
    "flatten",
    "Folder",
    "Function",
    "load",
    "makeFrontmost",
    "open",
    "openDialog",
    "preferences",
    "print",
    "prompt",
    "purge",
    "quit",
    "refresh",
    "remove",
    "runMenuItem",
    "save",
    "saveAs",
    "saveDialog",
    "selectDialog",
    "Socket",
    "system",
    "toolSupportsBrushes",
    "Window",
    "write",
];

/// Words that Photoshop's old scripting language doesn't have.
const TOO_NEW: &[&str] = &[
    "=>",
    "`",
    "...",
    "?.",
    "??",
    "let ",
    "const ",
    "class ",
    "JSON",
    ".map(",
    ".forEach(",
    ".filter(",
    ".includes(",
    ".trim(",
    ".keys(",
    ".startsWith(",
];

/// A normal build neither has the scripts nor can run one: the file with their
/// events is there only with the feature `desk-probe`, and so are its names.
#[test]
fn photoshop_runs_a_script_or_an_action_only_in_a_desk_build() {
    let read = |path: &str| std::fs::read_to_string(workspace().join(path)).expect("read source");
    let adapter = read("crates/cerebellum-macos/src/photoshop/mod.rs");
    let gate = "#[cfg(feature = \"desk-probe\")]";
    let named: Vec<_> = adapter
        .lines()
        .zip(adapter.lines().skip(1))
        .filter(|(_, line)| line.trim() != gate)
        .filter(|(_, line)| {
            let code = line.split("//").next().unwrap_or_default();
            code.split(|letter: char| !letter.is_alphanumeric())
                .any(|word| word == "desk")
        })
        .collect();
    assert_eq!(
        named,
        [
            (gate, "mod desk;"),
            (
                gate,
                "pub use desk::{bundle_identifier, DeskAction, DeskAnswer, DeskInput, DeskScript};"
            ),
        ]
    );
    for other in ["replies.rs", "requests.rs"] {
        assert!(!read(&format!("{PHOTOSHOP}/{other}")).contains("desk::"));
    }
    // The example is built only with the feature too.
    let manifest = read("crates/cerebellum/Cargo.toml");
    assert!(manifest.contains(
        "path = \"examples/photoshop_desk_check.rs\"\nrequired-features = [\"desk-probe\"]"
    ));

    // Two kinds of event, one place that builds and one that sends them.
    let desk = read(PHOTOSHOP_DESK);
    assert_eq!(
        event_codes(&desk),
        ["misc", "DjxM", "JArg", "misc", "DoAc", "from", "utxt"]
    );
    let built = code(PHOTOSHOP_DESK);
    assert_eq!(built.matches("Desc::event(").count(), 1);
    assert_eq!(built.matches(".send(ticks,").count(), 1);
    assert_eq!(built.matches("checked_exchange(").count(), 1);

    // The texts are files of the source tree, chosen by the program. None comes
    // from an argument, a file or the environment while it runs.
    let mut scripts: Vec<_> = std::fs::read_dir(workspace().join(PHOTOSHOP).join("desk"))
        .expect("list scripts")
        .map(|entry| entry.expect("a script").file_name().into_string().unwrap())
        .collect();
    scripts.sort();
    let known: Vec<_> = DESK_SCRIPTS.iter().map(|(name, _)| *name).collect();
    assert_eq!(scripts, known);
    for name in &known {
        assert!(desk.contains(&format!("\"desk/{name}\"")), "{name}");
    }
    assert_eq!(
        built
            .matches("text_event(pid, RUN_SCRIPT, script.text())")
            .count(),
        1
    );
    assert_eq!(built.matches("RUN_SCRIPT").count(), 2);
    for reads in ["std::env", "std::fs", "read_to_string", "format!"] {
        assert!(!built.contains(reads), "{reads}");
    }
}

#[test]
fn the_scripts_of_the_attended_check_do_only_what_each_is_for() {
    for (name, allowed) in DESK_SCRIPTS {
        let path = workspace().join(PHOTOSHOP).join("desk").join(name);
        let script = std::fs::read_to_string(path).expect("read script");
        let lines: Vec<_> = script
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        let script = lines.join("\n");
        let words: Vec<_> = script
            .split(|letter: char| !letter.is_ascii_alphanumeric() && letter != '_')
            .collect();
        for word in DOING {
            let used = words.iter().filter(|found| *found == word).count();
            assert_eq!(used > 0, allowed.contains(word), "{name}: {word}");
        }
        for new in TOO_NEW {
            assert!(!script.contains(new), "{name}: {new}");
        }
        // Never keep a change, and never show a dialog.
        assert_eq!(
            words.iter().filter(|word| **word == "close").count(),
            script
                .matches(".close(SaveOptions.DONOTSAVECHANGES)")
                .count(),
            "{name}"
        );
        assert_eq!(
            words.iter().filter(|word| **word == "DialogModes").count(),
            script.matches("DialogModes.NO").count(),
            "{name}"
        );
        let sets_dialogs = script.matches("app.displayDialogs = ").count();
        if *name == "common.js" {
            assert_eq!(sets_dialogs, 2);
            let tried = script.find("try {\n        if (!/^").unwrap();
            let off = script.find("app.displayDialogs = DialogModes.NO;").unwrap();
            let back = script
                .find("finally {\n        app.displayDialogs = dialogs;")
                .unwrap();
            assert!(off < tried && tried < back);
        } else {
            assert_eq!(sets_dialogs, 0, "{name}");
            // The helper has no answer of its own. The cleanup query returns
            // its counts without the wrapper that temporarily changes dialogs.
            let answers = usize::from(!matches!(*name, "actions.js" | "cleanup-status.js"));
            assert_eq!(
                script.matches("return answer(function () {").count(),
                answers,
                "{name}"
            );
            if *name == "cleanup-status.js" {
                assert!(script
                    .contains(r#"return [app.documents.length, count, actions, own].join(" ");"#));
                assert!(script.contains(r#"return "incomplete";"#));
            }
        }
    }
}

/// Mail events are always quiet. Only the separate question can ask the person.
#[test]
fn mail_events_never_make_macos_ask_and_no_test_reaches_the_question() {
    // The declaration and one call.
    let asks = "AEDeterminePermissionToAutomateTarget";
    assert_eq!(uses(asks), [(NATIVE.to_owned(), 2)]);
    let sender = code(NATIVE);
    let permission = function_body(&sender, "pub(crate) fn permission(");
    let checked = permission.find("if !events_open()").expect("the check");
    assert!(
        checked
            < permission
                .find("permission_for(&target, may_ask)")
                .expect("the call")
    );

    let apple_mail = workspace().join(Path::new(SEAM).parent().unwrap());
    let mut sources = Vec::new();
    files(&apple_mail, &mut sources);
    for path in sources.iter().filter(|path| is_rust(path)) {
        let source = code(&relative(path));
        let plain = source.matches("event.send(ticks, false,").count();
        let quit = source.matches("event.send(ticks, SendMode::QUIT,").count();
        let typed_send = source.matches("mail.send(").count();
        let expected = match path.strip_prefix(&apple_mail).unwrap().to_str().unwrap() {
            "mod.rs" | "reply_probe.rs" => (1, 0, 0),
            "restart.rs" => (0, 1, 0),
            "tests.rs" => (1, 0, 2),
            _ => (0, 0, 0),
        };
        assert_eq!((plain, quit, typed_send), expected, "{}", path.display());
        assert_eq!(
            source.matches(".send(").count(),
            plain + quit + typed_send,
            "{}",
            path.display()
        );
    }

    let inbox = code("crates/cerebellum-macos/src/apple_mail/inbox.rs");
    let status = function_body(&inbox, "pub fn permission(");
    assert!(status.contains("self.permission_with(false)"));
    let ask = function_body(&inbox, "pub fn ask_permission(");
    assert!(ask.contains("self.permission_with(true)"));
    let permission = function_body(&inbox, "fn permission_with(");
    assert!(permission.contains("native::permission(&self.process, may_ask)"));
    assert_eq!(inbox.matches("native::permission(").count(), 1);
    let read = function_body(&inbox, "fn read_received(");
    assert!(read.contains("self.exchange("));
    assert_eq!(inbox.matches("exchange(").count(), 1);
    assert_eq!(inbox.matches(".send(").count(), 0);
    // Reading incoming mail for an assigned address and background cleanup
    // must not show a permission question.
    assert_eq!(
        users("ask_permission"),
        [
            "crates/cerebellum-ability-service/src/ability_use/host_command/mail/native.rs",
            "crates/cerebellum-macos/src/apple_mail/inbox.rs",
            "crates/cerebellum-macos/src/apple_mail/tests.rs",
            "crates/cerebellum/src/management_dispatch/permission_request/mail.rs",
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
fn only_the_production_entry_and_the_attended_programs_open_apple_events() {
    assert_eq!(users("open_events"), [SWITCH]);
    assert_eq!(users("EVENTS_OPEN"), [SWITCH]);

    let mut module = users("open_events_for_module");
    module.retain(|path| !OPENER_TESTS.contains(&path.as_str()));
    assert_eq!(module, [SWITCH, SEAM, NOTES_SEAM, ENTRY]);
    let entry = code(ENTRY);
    // Without this call neither Mail nor Photoshop would work in a release.
    let production = function_body(&entry, "pub async fn run_entry()");
    assert!(production.contains("open_events_for_module();"));
    // A build without a review key for Mail, Photoshop or Notes must not even compile
    // the call, and every build with one of those keys needs it.
    let source = std::fs::read_to_string(workspace().join(ENTRY)).expect("read source");
    assert!(source.contains(concat!(
        "#[cfg(all(\n",
        "        target_os = \"macos\",\n",
        "        any(any_app_commands_reviewed, mail_source_reviewed)\n",
        "    ))]\n",
        "    cerebellum_macos::apple_mail::open_events_for_module();",
    )));
    // Notes has a key of its own, which only its own call may stand behind.
    assert!(source.contains(
        "#[cfg(notes_reviewed)]\n    cerebellum_macos::apple_notes::open_events_for_module();"
    ));
    assert_eq!(
        entry.matches("open_events_for_module").count(),
        2,
        "the entry tests use must leave Apple Events closed"
    );

    assert_eq!(
        users("open_events_for_attended_check"),
        [
            DESK_CHECK,
            SWITCH,
            SEAM,
            NOTES_SEAM,
            INBOX_PROBE,
            NOTES_CHECK,
            PHOTOSHOP_CHECK,
        ]
    );
    // The Photoshop check looks for the approval before it does anything else.
    let check = code(PHOTOSHOP_CHECK);
    let entry = function_body(&check, "pub fn run()");
    let approved = entry
        .find("if !mail_desk::attended_run_ready()")
        .expect("the approval check");
    let performed = entry.find("perform(").expect("the step");
    assert!(approved < performed);
    assert_eq!(check.matches("perform(").count(), 2);
    let start = function_body(&check, "fn start(scratch: PathBuf,");
    assert!(start.contains("open_events_for_attended_check();"));
    // The speed probe reads whatever account Mail has, so it must refuse the
    // operator's own computer, and a run nobody approved, before it can send
    // anything.
    let probe = code(INBOX_PROBE);
    let machine = probe.find("if !virtual_machine()").expect("the VM check");
    let approved = probe
        .find("if !mail_desk::attended_run_ready()")
        .expect("the approval check");
    let opened = probe
        .find("open_events_for_attended_check()")
        .expect("the opener");
    assert!(machine < approved && approved < opened);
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
