//! Durable data stores must use the owner-only filesystem primitives.
use std::path::Path;

use crate::support::source_scan;

const STORE_FILES: &[&str] = &[
    "crates/cerebellum-core/src/format_floor.rs",
    "crates/cerebellum-core/src/engram_catalog.rs",
    "crates/cerebellum-core/src/journal/storage.rs",
    "crates/cerebellum-permissions/src/computer_grants.rs",
    "crates/cerebellum-permissions/src/browser_standing_grants.rs",
    "crates/cerebellum/src/journal/call_records.rs",
    "crates/cerebellum-browser/src/profile_custody/holder_lock.rs",
    "crates/cerebellum-permissions/src/removal_reports/store.rs",
];

#[test]
fn durable_store_modules_do_not_create_files_directly() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let mut scanned = 0;
    let mut violations = Vec::new();
    for relative in STORE_FILES {
        let path = workspace.join(relative);
        let source = std::fs::read_to_string(&path).expect("read durable store source");
        scanned += 1;
        for (line, violation) in direct_write_violations(&source) {
            violations.push(format!("{relative}:{line}: {violation}"));
        }
    }
    assert_eq!(
        scanned,
        STORE_FILES.len(),
        "scan must cover every named store"
    );
    assert!(
        violations.is_empty(),
        "direct durable writes found:\n{}",
        violations.join("\n")
    );
}

fn direct_write_violations(source: &str) -> Vec<(usize, String)> {
    const FORBIDDEN: &[&str] = &[
        "File::create(",
        "fs::write(",
        "std::fs::write(",
        ".create_new(true)",
    ];
    let code = source_scan::shipped_code(source);
    code.lines()
        .enumerate()
        .filter_map(|(index, line)| {
            FORBIDDEN
                .iter()
                .find(|form| line.contains(**form))
                .map(|form| (index + 1, (*form).to_string()))
        })
        .collect()
}

pub(crate) fn function_body<'a>(code: &'a str, signature: &str) -> &'a str {
    let start = code.find(signature).expect("function signature exists");
    let body_start = start + code[start..].find('{').expect("function body starts") + 1;
    let mut depth = 1usize;
    for (offset, character) in code[body_start..].char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &code[body_start..body_start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("function body is not closed")
}

#[test]
fn source_scan_detects_every_forbidden_write_form() {
    for form in [
        "File::create(",
        "fs::write(",
        "std::fs::write(",
        ".create_new(true)",
    ] {
        let source = format!("fn production() {{ let _ = {form}value); }}");
        assert_eq!(
            direct_write_violations(&source).len(),
            1,
            "scanner missed {form}"
        );
    }
}

#[test]
fn source_scan_ignores_comments_literals_and_test_only_modules() {
    let source = r#"
// File::create( fs::write( std::fs::write( .create_new(true)
const EXAMPLE: &str = "File::create( fs::write( std::fs::write( .create_new(true)";
#[cfg(test)]
mod tests {
    fn fixture() { File::create(x); fs::write(x, y); std::fs::write(x, y); options.create_new(true); }
}
"#;
    assert!(direct_write_violations(source).is_empty());
}

#[test]
fn prepared_test_entry_does_not_tighten_operator_state() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let source = std::fs::read_to_string(workspace.join("crates/cerebellum/src/lib.rs"))
        .expect("read production entry points");
    let code = source_scan::shipped_code(&source);
    let test_only = source_scan::test_source(&source);
    let prepared = function_body(&test_only, "pub async fn run_entry_prepared_for_test");
    assert!(
        !prepared.contains("record_private_state_tightening"),
        "prepared test entry must not tighten the operator's live state"
    );
    let production = function_body(&code, "pub async fn run_entry()");
    assert!(
        production.contains("record_private_state_tightening"),
        "production entry must tighten state before running"
    );
}

/// The backup catalog is written into the data home that `XDG_DATA_HOME` and
/// `HOME` resolve to, which during a test run is the operator's own. So only
/// the production entry point may write it; the entry child-process tests run
/// must not, or every test run would rewrite the operator's live catalog.
#[test]
fn prepared_test_entry_does_not_write_the_engram_catalog() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let source = std::fs::read_to_string(workspace.join("crates/cerebellum/src/lib.rs"))
        .expect("read production entry points");
    let code = source_scan::shipped_code(&source);
    let test_only = source_scan::test_source(&source);
    let prepared = function_body(&test_only, "pub async fn run_entry_prepared_for_test");
    assert!(
        !prepared.contains("record_engram_catalog_write"),
        "prepared test entry must not write the operator's backup catalog"
    );
    let production = function_body(&code, "pub async fn run_entry()");
    assert!(
        production.contains("record_engram_catalog_write"),
        "production entry must write the backup catalog at startup"
    );
    // The catalog writer is reached from the production entry point and
    // nowhere else in shipped code.
    assert_eq!(
        code.matches("record_engram_catalog_write()").count(),
        2,
        "expected exactly the definition and the production call"
    );
}

#[test]
fn live_examples_do_not_open_operator_stores() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut scanned = 0;
    let mut violations = Vec::new();
    for entry in std::fs::read_dir(examples).expect("read examples") {
        let path = entry.expect("example entry").path();
        let name = path.file_name().unwrap().to_string_lossy();
        if path.extension().is_none_or(|extension| extension != "rs")
            || !(name.starts_with("live_") || name == "v13_desk_arms.rs")
        {
            continue;
        }
        scanned += 1;
        // The desk harness already refuses before opening stores unless all
        // three XDG homes are empty scratch directories. Its guard has tests
        // in the example; it needs a disk journal to check its audit records.
        if name == "v13_desk_arms.rs" {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("read live example");
        let code = source_scan::shipped_code(&source);
        if name == "live_launch.rs" {
            let main = function_body(&code, "async fn main()");
            assert!(
                main.trim_start()
                    .starts_with("if let Err(refusal) = require_scratch_data_home("),
                "live_launch must require a scratch data home before opening stores"
            );
            continue;
        }
        let compact: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        for constructor in [
            "Planes::with_browser_config(",
            "Planes::new(",
            "production_audit(",
        ] {
            if compact.contains(constructor) {
                violations.push(format!("{name}: {constructor}"));
            }
        }
    }
    assert!(scanned > 0, "must scan the live probes");
    assert!(
        violations.is_empty(),
        "live examples must use isolated planes and audits, not operator stores:\n{}",
        violations.join("\n")
    );
}

#[test]
fn obsolete_parallel_policy_implementations_are_absent() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut obsolete = Vec::new();
    for file in ["journal/snapshots.rs", "journal/redaction.rs"] {
        if root.join(file).exists() {
            obsolete.push(file.to_owned());
        }
    }
    for (file, definitions) in [
        (
            "../../cerebellum-permissions/src/authorization.rs",
            &[
                "struct DecisionBindings",
                "struct AuthorizationCommitGuard",
                "fn select_deterministic_covering_grant",
                "fn evaluate_origin_scope",
            ][..],
        ),
        (
            "../../cerebellum-desktop/src/computer_capability/operator_apps.rs",
            &["const OPERATOR_WEB_ORIGINS"][..],
        ),
    ] {
        let source = std::fs::read_to_string(root.join(file)).expect("read policy source");
        let code = source_scan::shipped_code(&source);
        for definition in definitions {
            if code.contains(definition) {
                obsolete.push(format!("{file}: {definition}"));
            }
        }
    }
    assert!(
        obsolete.is_empty(),
        "test-only policy implementations must not shadow the production path:\n{}",
        obsolete.join("\n")
    );
}
