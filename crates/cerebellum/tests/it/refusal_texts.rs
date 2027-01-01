//! Every reason a browser or desktop call can be refused with tells the agent
//! what happened and what to do.
//!
//! A reply without a `remedy` is worded from one table by its reason or
//! outcome code (`cerebellum-core/src/refusal_text.rs`). A code added without a
//! row there reaches the agent as the bare words of the code, and agents then
//! repeat the refused call. This scan collects the codes from the sources that
//! build such replies, the Chrome extension included, and fails for a code
//! that has neither a row nor a remedy beside it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::support::source_scan;

/// Modules whose replies reach an agent through `browser_use` or
/// `computer_use`: each name is a file and, where it exists, a directory.
const REPLY_MODULES: &[&str] = &[
    "browser",
    "browser_choice",
    "browser_executable_identity",
    "browser_held",
    "browser_launch",
    "browser_launch_readiness",
    "browser_launch_service",
    "browser_queue",
    "browser_session",
    "browser_standing_grants",
    "browser_type",
    "codemode",
    "computer_capability",
    "computer_grants",
    "flat_tools",
    "launch_recovery",
    "login_fill_consent",
    "permission_cards",
    "terminal_arbiter",
    "tool_dispatch",
    "user_browser",
    "user_browser_bridge",
    "windows_launch",
];

/// Codes whose reply gets its words from another place than the table or the
/// same `json!`, with that place.
const WORDED_ELSEWHERE: &[(&str, &str)] = &[
    (
        "refused",
        "the outcome beside every reason code; it says no reason itself",
    ),
    ("cdp_failure", "BrowserError::remedy"),
    ("click_position_unavailable", "BrowserError::remedy"),
    ("command_deadline_expired", "BrowserError::remedy"),
    ("page_changed_since_snapshot", "BrowserError::remedy"),
    ("page_navigated_during_read", "BrowserError::remedy"),
    ("elicitation_invalid_request", "FillRefusal::remedy"),
    ("elicitation_request_conflict", "FillRefusal::remedy"),
    ("elicitation_requester_refused", "FillRefusal::remedy"),
    ("filled_login_expired", "FillRefusal::remedy"),
    ("filled_password_on_page", "FillRefusal::remedy"),
    ("login_approval_not_given", "FillRefusal::remedy"),
    ("login_unavailable", "FillRefusal::remedy"),
    ("secret_use_approval_unsupported", "FillRefusal::remedy"),
    ("vault_unavailable", "FillRefusal::remedy"),
    (
        "unsupported_action",
        "user_browser::serve_inner names the browser that has the action",
    ),
    (
        "takeover_not_for_flows",
        "tool_dispatch::flow_consent_refusal",
    ),
    ("operator_app_blocked", "linux::semantic_read_refusal"),
    (
        "command",
        "the key chord that chord_blocked_refusal was given, not a code",
    ),
    (
        "capture_pending",
        "not a refusal; its message says that the result arrives later",
    ),
    (
        "ability_agent_required",
        "ability_use, which words its own refusals",
    ),
    (
        "fronting_unavailable",
        "plain::image_unavailable_line, beside a read that worked",
    ),
    (
        "capture_failed",
        "plain::image_unavailable_line, beside a read that worked",
    ),
    ("polling_task_unavailable", "plain::wait_reason_words"),
    (
        "scoped_accessibility_read_unsupported",
        "plain::wait_reason_words",
    ),
    (
        "would_revoke",
        "an answer to the person's own settings, not to an agent",
    ),
];

/// Fewer distinct codes than this means the scan stopped reading the sources.
const MINIMUM_CODES: usize = 120;

fn crate_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The sources of the crates that word replies to an agent.
fn source_roots() -> [PathBuf; 6] {
    [
        "src",
        "../cerebellum-permissions/src",
        "../cerebellum-ability-service/src",
        "../cerebellum-desktop/src",
        "../cerebellum-browser/src",
        "../cerebellum-chrome/src",
    ]
    .map(|sources| {
        let root = crate_root().join(sources);
        assert!(root.is_dir(), "{sources} is gone; update source_roots");
        root
    })
}

fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

fn is_code(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
}

/// The string literal that starts `text`, after white space.
fn leading_literal(text: &str) -> Option<&str> {
    let text = text.trim_start().strip_prefix('"')?;
    Some(&text[..text.find('"')?])
}

/// `text` up to the bracket that closes its first one, brackets in string
/// literals left aside.
fn bracketed(text: &str) -> &str {
    let mut depth = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (position, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if in_string => escaped = true,
            '"' => in_string = !in_string,
            '(' | '[' | '{' if !in_string => depth += 1,
            ')' | ']' | '}' if !in_string => {
                depth -= 1;
                if depth == 0 {
                    return &text[..=position];
                }
            }
            _ => {}
        }
    }
    text
}

fn after<'a>(text: &'a str, marker: &'a str) -> impl Iterator<Item = &'a str> {
    text.match_indices(marker)
        .map(move |(at, _)| &text[at + marker.len()..])
}

/// The codes of one Rust source that no remedy accompanies.
fn unworded_codes(source: &str) -> BTreeSet<String> {
    let mut codes = BTreeSet::new();
    let mut add = |code: Option<&str>| {
        if let Some(code) = code.filter(|code| is_code(code)) {
            codes.insert(code.to_owned());
        }
    };
    for call in after(source, "refusal(") {
        add(leading_literal(call));
    }
    // `invalid(field, "code")`, with any expression for the field.
    for call in after(source, "invalid(") {
        let arguments = bracketed(&source[source.len() - call.len() - 1..]);
        add(arguments
            .rsplit_once(',')
            .and_then(|(_, reason)| leading_literal(reason)));
    }
    for call in after(source, "json!") {
        let body = bracketed(call);
        if body.contains("\"remedy\"") {
            continue;
        }
        for key in ["\"outcome\"", "\"reason\"", "\"reason_code\""] {
            for value in after(body, key) {
                add(value
                    .trim_start()
                    .strip_prefix(':')
                    .and_then(leading_literal));
            }
        }
    }
    codes
}

/// The variants of the bridge's `Reason`, as serde spells them.
fn bridge_reasons(source: &str) -> BTreeSet<String> {
    let body = after(source, "pub enum Reason ").next().map(bracketed);
    body.expect("the bridge declares its reasons")
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|name| !name.is_empty())
        .map(|name| {
            let mut code = String::new();
            for c in name.chars() {
                if c.is_ascii_uppercase() && !code.is_empty() {
                    code.push('_');
                }
                code.push(c.to_ascii_lowercase());
            }
            code
        })
        .collect()
}

/// The reasons one extension source refuses with, unless it words them itself.
/// Two are built from a word: the state of a frame, and the phase of a limit.
fn extension_codes(source: &str, phases: &[&str]) -> BTreeSet<String> {
    let mut codes = BTreeSet::new();
    for marker in ["new Refusal(", "super("] {
        for call in after(source, marker) {
            let arguments = bracketed(&source[source.len() - call.len() - 1..]);
            let arguments = &arguments[1..arguments.len() - 1];
            let (reason, rest) = arguments.split_once(',').unwrap_or((arguments, ""));
            let own = !rest.trim().is_empty() && !rest.trim_start().starts_with("undefined");
            if own {
                continue;
            }
            if reason.contains("frame_${") {
                codes.extend(["frame_stale".to_owned(), "frame_ambiguous".to_owned()]);
            } else if reason.contains("${phase}_deadline") {
                codes.extend(phases.iter().map(|phase| format!("{phase}_deadline")));
            } else {
                assert!(!reason.contains("${"), "teach this scan to read {reason}");
                // A conditional picks one of several literals.
                codes.extend(
                    reason
                        .split('"')
                        .skip(1)
                        .step_by(2)
                        .filter(|code| is_code(code))
                        .map(str::to_owned),
                );
            }
        }
    }
    codes
}

/// The codes the table has a text for, read from its source.
fn worded_codes() -> BTreeSet<String> {
    let table =
        std::fs::read_to_string(crate_root().join("../cerebellum-core/src/refusal_text.rs"))
            .expect("read the refusal texts");
    let rows = after(&table, "const TEXTS").next().expect("the table");
    let rows = &rows[..rows.find("\n];").expect("the table ends")];
    let codes: Vec<_> = rows
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix('('))
        .filter_map(leading_literal)
        .map(str::to_owned)
        .collect();
    let unique: BTreeSet<_> = codes.iter().cloned().collect();
    assert_eq!(unique.len(), codes.len(), "the table has a code twice");
    unique
}

/// Outcomes of calls that worked, which need no text.
fn successes() -> BTreeSet<String> {
    let source = std::fs::read_to_string(crate_root().join("src/tool_result.rs"))
        .expect("read the result projection");
    let body = after(&source, "fn is_success(").next().expect("is_success");
    let body = &body[..body.find("\n}").expect("is_success ends")];
    body.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_refusal_reason_has_its_own_remedy_or_a_text() {
    let mut files = Vec::new();
    for module in REPLY_MODULES {
        let before = files.len();
        for source_root in source_roots() {
            let file = source_root.join(format!("{module}.rs"));
            files.extend(Some(file).filter(|file| file.is_file()));
            rust_files(&source_root.join(module), &mut files);
        }
        assert!(
            files.len() > before,
            "{module} is gone; update REPLY_MODULES"
        );
    }
    let test_files = source_scan::test_only_module_files(&files);
    let mut found = BTreeMap::<String, BTreeSet<String>>::new();
    let mut note = |codes: BTreeSet<String>, path: &Path| {
        let name = path.file_name().expect("a file name").to_string_lossy();
        for code in codes {
            found.entry(code).or_default().insert(name.to_string());
        }
    };
    for file in files.iter().filter(|file| !test_files.contains(file)) {
        let source = std::fs::read_to_string(file).expect("read a source file");
        let shipped = source_scan::shipped_lines(&source)
            .into_iter()
            .map(|(_, line)| line)
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        note(unworded_codes(&shipped), file);
        if file.ends_with("flat_tools.rs") {
            // A request struct instead of a `json!`, its remedy optional.
            let reasons = after(&shipped, "reason: ").filter_map(leading_literal);
            note(reasons.map(str::to_owned).collect(), file);
        }
        if file.ends_with("user_browser_bridge.rs") {
            note(bridge_reasons(&shipped), file);
        }
    }

    let extension = crate_root().join("../../extension");
    let limits = std::fs::read_to_string(extension.join("errors.mjs")).expect("read errors.mjs");
    let limits = after(&limits, "DEADLINES = Object.freeze(")
        .next()
        .map(bracketed)
        .expect("the extension's time limits");
    let phases: Vec<&str> = limits
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|phase| !phase.is_empty())
        .collect();
    for entry in std::fs::read_dir(&extension)
        .expect("list the extension")
        .flatten()
    {
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "mjs") {
            let source = std::fs::read_to_string(&path).expect("read an extension source");
            note(extension_codes(&source, &phases), &path);
        }
    }

    let worded = worded_codes();
    let successes = successes();
    let missing: Vec<_> = found
        .iter()
        .filter(|(code, _)| {
            !worded.contains(*code)
                && !successes.contains(*code)
                && !WORDED_ELSEWHERE.iter().any(|(known, _)| known == code)
        })
        .collect();
    assert!(
        missing.is_empty(),
        "these reason codes reach an agent with neither a remedy nor a text; add a row to \
         TEXTS in cerebellum-core/src/refusal_text.rs that says what happened and what to do: \
         {missing:#?}"
    );
    assert!(
        found.len() >= MINIMUM_CODES,
        "only {} codes were found, so the scan reads too little",
        found.len()
    );
    let gone: Vec<_> = WORDED_ELSEWHERE
        .iter()
        .filter(|(code, _)| !found.contains_key(*code))
        .collect();
    assert!(
        gone.is_empty(),
        "these codes aren't sent any more; remove them from WORDED_ELSEWHERE: {gone:?}"
    );
}

/// Nobody can follow "restart Browser and Computer Use" without knowing how,
/// so every sentence that asks for it names the command.
#[test]
fn every_sentence_that_asks_for_a_restart_names_the_command() {
    const ASKS: &str = "estart Browser and Computer Use";
    // In a sentence, and after a colon, as health writes it.
    const COMMAND: [&str; 2] = [
        " with `ck module restart cerebellum`",
        ": `ck module restart cerebellum`",
    ];
    let mut files = Vec::new();
    for source_root in source_roots() {
        let before = files.len();
        rust_files(&source_root, &mut files);
        let minimum = if source_root.ends_with("cerebellum-chrome/src") {
            50
        } else {
            100
        };
        assert!(
            files.len() > before + minimum,
            "{} yielded only {} Rust files",
            source_root.display(),
            files.len() - before,
        );
    }
    let test_files = source_scan::test_only_module_files(&files);
    let mut sentences = 0;
    let mut without = Vec::new();
    for file in files.iter().filter(|file| !test_files.contains(file)) {
        let source = std::fs::read_to_string(file).expect("read a source file");
        for (number, line) in source_scan::shipped_lines(&source) {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for rest in after(&line, ASKS) {
                sentences += 1;
                if !COMMAND.iter().any(|command| rest.starts_with(command)) {
                    without.push(format!("{}:{number}", file.display()));
                }
            }
        }
    }
    assert!(
        without.is_empty(),
        "add{} to the sentences at {without:#?}",
        COMMAND[0]
    );
    assert!(sentences >= 8, "only {sentences} sentences were found");
}

/// A new code is seen in every form the sources write one in, and one that
/// has its remedy beside it isn't reported.
#[test]
fn the_scan_reads_every_way_a_reason_is_written() {
    let rust = r#"
        Err(refusal("bare_call"));
        Err(invalid(&format!("a.{b}"), "bad_argument"));
        json!({"outcome":"refused", "reason": "in_json"});
        json!({"outcome":"stopped_here", "detail":{"reason_code":"nested"}});
        json!({"outcome":"worded", "reason":"also_worded", "remedy":"Do this ) next."});
    "#;
    assert_eq!(
        unworded_codes(rust).into_iter().collect::<Vec<_>>(),
        [
            "bad_argument",
            "bare_call",
            "in_json",
            "nested",
            "refused",
            "stopped_here"
        ]
    );
    let extension = r#"
        throw new Refusal("plain");
        throw new Refusal("with_detail", undefined, { a: 1 });
        throw new Refusal("worded", "Do this.");
        throw new Refusal(hit ? "first" : "second");
        throw new Refusal(`frame_${frame.unreadable_reason}`);
        reject(new Refusal(`${phase}_deadline`));
        constructor() { super("inherited"); }
    "#;
    assert_eq!(
        extension_codes(extension, &["attach", "reply"])
            .into_iter()
            .collect::<Vec<_>>(),
        [
            "attach_deadline",
            "first",
            "frame_ambiguous",
            "frame_stale",
            "inherited",
            "plain",
            "reply_deadline",
            "second",
            "with_detail"
        ]
    );
}
