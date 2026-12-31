//! Background browser actions must not raise Chrome over the person's work.
//! Only the explicit present handoff may front its page.

use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use crate::support::source_scan;

const CDP_PRESENT: &str = "browser/navigation/present.rs";
const COMMAND_EFFECTS: &str = "browser/navigation/effect.rs";
const SESSION_HANDOFF: &str = "browser_session/handoff.rs";
const WINDOWS_CAPTURE: &str = "windows_launch/capture.rs";
const WINDOWS_PRESENT: &str = "windows_launch/present.rs";
const WINDOWS_PROCESS: &str = "windows_launch/teardown.rs";

const BRING_TO_FRONT: &str = "\"Page.bringToFront\"";
const ACTIVATE_TARGET: &str = "\"Target.activateTarget\"";
const SET_WINDOW_BOUNDS: &str = "\"Browser.setWindowBounds\"";
const SET_FOREGROUND: &str = "set_foreground_window";
const FRONT_FOR_PERSON: &str = "request_foreground_for_person";
const FLASH_TASKBAR: &str = "flash_taskbar_button";

const FRONTING: &[&str] = &[
    BRING_TO_FRONT,
    ACTIVATE_TARGET,
    SET_WINDOW_BOUNDS,
    SET_FOREGROUND,
    FRONT_FOR_PERSON,
    FLASH_TASKBAR,
    "SetForegroundWindow",
    "FlashWindowEx",
    "activate_page",
    "present_windowed",
    "present_window",
];

// Keep the operations and the calls into their private helpers in the same
// handoff. A helper's name also occurs in its own declaration.
const HANDOFF: &[(&str, &str, &[&str])] = &[
    (CDP_PRESENT, "pub fn present(", &["activate_page"]),
    (
        CDP_PRESENT,
        "pub(crate) fn present_windowed(",
        &["present_windowed", SET_WINDOW_BOUNDS, "activate_page"],
    ),
    (
        CDP_PRESENT,
        "fn activate_page(",
        &["activate_page", BRING_TO_FRONT, ACTIVATE_TARGET],
    ),
    // Its own checks for the present action, then `present` of the process.
    (SESSION_HANDOFF, "fn present_window(", &["present_window"]),
    (
        SESSION_HANDOFF,
        "pub fn present_for_profile_until<C: MonotonicClock>(",
        &["present_window"],
    ),
    (WINDOWS_PROCESS, "fn present(", &["present_window"]),
    (
        WINDOWS_CAPTURE,
        "fn present(&mut self, deadline_ms: u64) -> Result<SignInWindow, CaptureDriveError>",
        &["present_window"],
    ),
    (
        WINDOWS_PRESENT,
        "pub(crate) fn present_window(",
        &[
            "present_window",
            "present_windowed",
            FRONT_FOR_PERSON,
            FLASH_TASKBAR,
        ],
    ),
];

fn production_sources(root: &Path) -> Vec<PathBuf> {
    let mut directories = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).expect("read production source directory") {
            let path = entry.expect("read production source entry").path();
            if path.is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }
    files
}

fn handoff_range(relative: &str, code: &str, signature: &str) -> Range<usize> {
    let mut definitions = code.match_indices(signature);
    let (definition, _) = definitions
        .next()
        .unwrap_or_else(|| panic!("missing present handoff function {signature} in {relative}"));
    assert!(
        definitions.next().is_none(),
        "expected exactly one {signature} in {relative}"
    );
    let start = code[..definition].chars().count();
    let mut depth = 0;
    let end = code[definition..]
        .chars()
        .enumerate()
        .skip_while(|(_, character)| *character != '{')
        .find(|(_, character)| {
            match character {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            depth == 0
        })
        .expect("present handoff function must have a body")
        .0;
    start..start + end + 1
}

fn occurrences<'a>(
    shipped: &'a str,
    code: &'a str,
    marker: &'a str,
) -> impl Iterator<Item = usize> + 'a {
    let literal = marker.starts_with('"');
    let view = if literal { shipped } else { code };
    let identifier = |c: char| c.is_alphanumeric() || c == '_';
    view.match_indices(marker)
        .filter(move |&(byte, _)| {
            // Guard Rust references and renamed imports as well as direct calls.
            literal
                || (!view[..byte].chars().next_back().is_some_and(identifier)
                    && !view[byte + marker.len()..]
                        .chars()
                        .next()
                        .is_some_and(identifier))
        })
        .map(|(byte, _)| view[..byte].chars().count())
}

fn outside_present(relative: &str, source: &str) -> (usize, Vec<(usize, &'static str)>) {
    // Retain literals for the command scan, but exclude test-only code. The
    // code-only view locates braces without counting JavaScript or comments.
    let mut lines = vec![String::new(); source.lines().count() + 1];
    for (number, line) in source_scan::shipped_lines(source) {
        lines[number - 1] = line;
    }
    let shipped = lines.join("\n");
    let code = source_scan::shipped_code(&shipped);
    let allowed: Vec<_> = HANDOFF
        .iter()
        .filter(|(file, _, _)| *file == relative)
        .map(|(_, signature, markers)| (handoff_range(relative, &code, signature), *markers))
        .collect();
    let characters: Vec<char> = shipped.chars().collect();
    let mut violations = Vec::new();
    for &marker in FRONTING {
        let positions: Vec<_> = occurrences(&shipped, &code, marker).collect();
        for (area, markers) in &allowed {
            if markers.contains(&marker) {
                assert_eq!(
                    positions
                        .iter()
                        .filter(|index| area.contains(index))
                        .count(),
                    1,
                    "expected exactly one {marker} in the designated handoff body in {relative}"
                );
            }
        }
        for index in positions {
            if allowed
                .iter()
                .any(|(area, markers)| area.contains(&index) && markers.contains(&marker))
            {
                continue;
            }
            let line = characters[..index]
                .iter()
                .filter(|character| **character == '\n')
                .count()
                + 1;
            let written = lines[line - 1].trim();
            if matches!(relative, "budgets.rs" | "browser/budgets.rs")
                && marker == ACTIVATE_TARGET
                && written == "(\"Target.activateTarget\", CDP_STEP_MS, 1),"
            {
                continue; // Budget metadata names the step but doesn't dispatch it.
            }
            if relative == COMMAND_EFFECTS && written.strip_prefix("| ") == Some(marker) {
                continue; // The pattern that says that this command changes something.
            }
            violations.push((line, marker));
        }
    }
    violations.sort_unstable();
    (allowed.len(), violations)
}

#[test]
fn browser_only_present_fronts() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let browser = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cerebellum-browser/src");
    let rules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cerebellum-permissions/src");
    let mut files = Vec::new();
    for root in [&root, &browser, &rules] {
        let found = production_sources(root);
        assert!(
            found.len() > 50,
            "the scan must cover all production sources, including browser code outside its module directory"
        );
        files.extend(found);
    }
    let test_files = source_scan::test_only_module_files(&files);
    let mut violations = Vec::new();
    let mut handoffs = 0;
    let mut scanned = 0;
    for file in files.iter().filter(|file| !test_files.contains(file)) {
        scanned += 1;
        let relative = file
            .strip_prefix(&browser)
            .or_else(|_| file.strip_prefix(&root))
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");
        let source = std::fs::read_to_string(file).expect("read browser production source");
        let (functions, found) = outside_present(&relative, &source);
        handoffs += functions;
        violations.extend(
            found
                .into_iter()
                .map(|(line, marker)| format!("{relative}:{line}: {marker}")),
        );
    }
    println!("scanned {scanned} production source files for unauthorized browser fronting");
    assert_eq!(
        handoffs,
        HANDOFF.len(),
        "every part of the production present handoff must be scanned"
    );
    assert!(
        violations.is_empty(),
        "only the present handoff may front Chrome; unexpected fronting at {violations:?}"
    );
}

#[test]
fn browser_focus_scanner_sees_planted_fronting() {
    let source = r#"pub fn present() { activate_page(); }
pub(crate) fn present_windowed() { command("Browser.setWindowBounds"); activate_page(); }
fn activate_page() { command("Page.bringToFront"); command("Target.activateTarget"); }
fn type_field() { command("Page.bringToFront"); }
#[cfg(test)] mod tests { fn fixture() { command("Page.bringToFront"); } }"#;
    assert_eq!(
        outside_present(CDP_PRESENT, source),
        (3, vec![(4, BRING_TO_FRONT)])
    );
    assert_eq!(
        outside_present(
            "browser/navigation/typing.rs",
            "fn type_field() { command(\"Page.bringToFront\"); }"
        ),
        (0, vec![(1, BRING_TO_FRONT)])
    );
}

#[test]
fn browser_focus_scanner_sees_windows_fronting_outside_the_handoff() {
    let source = r#"pub(crate) fn present_window() {
    driver.present_windowed();
    fronting::request_foreground_for_person(1);
    cerebellum_windows::flash_taskbar_button(1);
}
fn observe_window() { cerebellum_windows::set_foreground_window (1); }
use cerebellum_windows::flash_taskbar_button as renamed_flash;
fn native() { FlashWindowEx(info); }
fn navigate() { fronting::request_foreground_for_person(1); }
// set_foreground_window is a foreground request.
#[cfg(test)] fn fixture() { cerebellum_windows::set_foreground_window(1); }"#;
    assert_eq!(
        outside_present(WINDOWS_PRESENT, source),
        (
            1,
            vec![
                (6, SET_FOREGROUND),
                (7, FLASH_TASKBAR),
                (8, "FlashWindowEx"),
                (9, FRONT_FOR_PERSON)
            ]
        )
    );
}
