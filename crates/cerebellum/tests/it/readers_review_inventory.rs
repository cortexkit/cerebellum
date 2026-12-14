//! The macOS readers review key (`CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION`)
//! goes stale when any path on `READERS_REVIEWED_PATHS` in `build.rs` changes.
//! A path missing from that list is neither watched nor compared, and nothing
//! reports the omission. So this test does not trust the list. It derives the
//! files that can change the reader helpers, or who reaches them, from the
//! code itself, and fails unless each one is on the list or exempted below
//! with a reason:
//!
//! - the Cargo closure of the two helper crates: every workspace crate they
//!   depend on (not dev-dependencies), with its manifest, build script, source
//!   and resource files;
//! - every file that a listed Rust file compiles in through `mod`, `#[path]`,
//!   `include_str!` or `include_bytes!`;
//! - every non-test cerebellum source file that names a reader entry point
//!   (`ability_grants`, `ability_helper`, `ability_use`, `ability_access`, the
//!   `ability` module, `AbilityGrants` or `AbilityHelperLauncher`);
//! - every workflow or script that names a reader helper or its crate, and
//!   every script that a listed workflow or script runs.
//!
//! An exemption that no longer matches a derived file, or that the list
//! already covers, fails, and so does a list entry that names nothing. Neither
//! list can drift from the tree without this test going red.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

/// Derived files that do not decide what the readers do or who reaches them,
/// each with the reader decision it leaves to a listed file. A security review
/// re-checks this table together with the list in `build.rs`.
const NOT_READER_SPECIFIC: &[(&str, &str)] = &[
    (
        "crates/cerebellum/src/ability_catalog/reconcile/commit.rs",
        "installed-package catalog; built-in readers skip catalog reconciliation in ability_use",
    ),
    (
        "crates/cerebellum/src/ability_catalog/reconcile/mod.rs",
        "installed-package catalog; built-in readers skip catalog reconciliation in ability_use",
    ),
    (
        "crates/cerebellum/src/ability_catalog/reconcile/records.rs",
        "installed-package catalog; built-in readers skip catalog reconciliation in ability_use",
    ),
    (
        "crates/cerebellum/src/ability_catalog/reconcile/selection.rs",
        "installed-package catalog; built-in readers skip catalog reconciliation in ability_use",
    ),
    (
        "crates/cerebellum/src/ability_catalog/review.rs",
        "install-review cards for packages; it does not grant or serve a reader call",
    ),
    (
        "crates/cerebellum/src/ability_catalog/wording.rs",
        "refusal and review wording only; it does not decide a refusal",
    ),
    (
        "crates/cerebellum/src/ability_runtime/bridge.rs",
        "packaged computer and own-browser actions; reader calls go from ability_use to AbilityPlane::read_guarded",
    ),
    (
        "crates/cerebellum/src/ability_runtime/inner.rs",
        "packaged computer and own-browser actions; reader calls go from ability_use to AbilityPlane::read_guarded",
    ),
    (
        "crates/cerebellum/src/ability_runtime/own_browser.rs",
        "packaged own-browser actions; reader calls go from ability_use to AbilityPlane::read_guarded",
    ),
    (
        "crates/cerebellum/src/ability_runtime/plane.rs",
        "packaged computer and own-browser actions; reader calls go from ability_use to AbilityPlane::read_guarded",
    ),
    (
        "crates/cerebellum/src/ability_runtime/reply.rs",
        "packaged-action replies; reader replies come from the ability module and ability_use",
    ),
    (
        "crates/cerebellum/src/ability_runtime/reply/packaged.rs",
        "packaged-action replies; reader replies come from the ability module and ability_use",
    ),
    (
        "crates/cerebellum/src/ability_runtime/request.rs",
        "packaged-action requests; reader requests are built in ability_use and the ability module",
    ),
    (
        "crates/cerebellum/src/browser/ability_reach.rs",
        "browser actions of packaged abilities; not on the reader path",
    ),
    (
        "crates/cerebellum/src/browser/snapshot_capture.rs",
        "browser snapshot commit checks; not on the reader path",
    ),
    (
        "crates/cerebellum/src/budgets.rs",
        "time budgets per operation; it does not admit, grant or serve",
    ),
    (
        "crates/cerebellum/src/cingulate_client/card.rs",
        "renders the grant card and relays picks; the grant and its checks are in ability_grants and ability_access",
    ),
    (
        "crates/cerebellum/src/cingulate_client/desk.rs",
        "maps a busy ability card to remedy text; it does not grant",
    ),
    (
        "crates/cerebellum/src/computer_capability/ability_reach.rs",
        "computer-use reach of packaged abilities; reader calls do not use computer grants",
    ),
    (
        "crates/cerebellum/src/computer_capability/open_app.rs",
        "computer-use app opening; reader calls do not use computer grants",
    ),
    (
        "crates/cerebellum/src/computer_grants.rs",
        "computer-use grant types; reader calls do not use computer grants",
    ),
    (
        "crates/cerebellum/src/control.rs",
        "control-channel admission calls ability_access::bind_admitted; the reader rule is in ability_access",
    ),
    (
        "crates/cerebellum/src/event_publish.rs",
        "publishes committed grant changes; it does not decide access",
    ),
    (
        "crates/cerebellum/src/journal/call_records.rs",
        "stores the grant stamp with a retained reply; ability_use::check_replay decides whether a replay is served",
    ),
    (
        "crates/cerebellum/src/lib.rs",
        "module wiring and route order; reader admission is ability_access::is_phone, dispatch_before_session and ability_use::agent",
    ),
    (
        "crates/cerebellum/src/management.rs",
        "holds the ability plane and grant store fields; planes.rs attaches the production store",
    ),
    (
        "crates/cerebellum/src/management_dispatch.rs",
        "dispatch table only; reader admission and grants are decided in ability_access",
    ),
    (
        "crates/cerebellum/src/manifest.rs",
        "announces the ability_access operation names; it does not admit, grant or serve",
    ),
    (
        "crates/cerebellum/src/tool_dispatch.rs",
        "routes ability_use calls and replays; ability_use::agent and check_replay decide them",
    ),
    (
        "crates/cerebellum-computer/src/cursor_timeline.rs",
        "compiled into cerebellum-macos only with computer-use, which the helpers turn off",
    ),
    (
        "crates/cerebellum-computer/src/preview_layout.rs",
        "compiled into cerebellum-macos only with computer-use, which the helpers turn off",
    ),
    (
        "scripts/check-placed-hardening.sh",
        "only refuses an unhardened placed binary; it does not choose identifiers, entitlements or assets",
    ),
    (
        "scripts/check-placed-hardening.test.sh",
        "self-test of check-placed-hardening.sh with throwaway binaries; ships nothing",
    ),
    (
        "scripts/check-repo-path-deps.sh",
        "refuses path dependencies outside the repository; it does not build or sign helpers",
    ),
    (
        "scripts/install-extension.sh",
        "installs the browser extension; no reader helper is involved",
    ),
    (
        "scripts/lib/check-staged-native-host.sh",
        "checks the staged browser native host; no reader helper is involved",
    ),
    (
        "scripts/lib/fail-closed-exit.sh",
        "exit-status helper for cleanup traps; it decides nothing about helpers",
    ),
    (
        "scripts/lib/format-floor-gate.sh",
        "compares stored format floors with the build; no reader helper is involved",
    ),
    (
        "scripts/release-ci-gate.sh",
        "requires a green CI run before release; it does not build, sign or choose reader assets",
    ),
    (
        "scripts/release/check-glibc.py",
        "checks Linux images' glibc needs; the reader helpers are macOS only",
    ),
    (
        "scripts/release/check-helper-image.test.sh",
        "self-test of check-helper-image.sh with throwaway images; ships nothing",
    ),
    (
        "scripts/release/linux-zigbuild.sh",
        "Linux cross-build toolchain; the reader helpers are macOS only",
    ),
];

/// Words that name a reader helper or its crate in workflows and scripts.
const HELPER_NAMES: &[&str] = &[
    "ck-cerebellum-fda",
    "ck-cerebellum-pim",
    "cerebellum-ability-fda",
    "cerebellum-ability-pim",
];

const HELPER_CRATES: &[&str] = &[
    "crates/cerebellum-ability-fda",
    "crates/cerebellum-ability-pim",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve the workspace root")
}

/// The entries of `READERS_REVIEWED_PATHS`, read from the build script source.
fn reviewed_paths() -> Vec<String> {
    let build = include_str!("../../build.rs");
    let start = build
        .find("const READERS_REVIEWED_PATHS: &[&str] = &[")
        .expect("build.rs declares READERS_REVIEWED_PATHS");
    let body = &build[start..];
    let body = &body[body.find("= &[").expect("list start") + 4..];
    let body = &body[..body.find("];").expect("list end")];
    body.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

fn covered(path: &str, list: &[String]) -> bool {
    list.iter()
        .any(|entry| path == entry || path.starts_with(&format!("{entry}/")))
}

/// `path` relative to the workspace root with `.` and `..` resolved, using
/// `/` separators.
fn normalize(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            _ => {}
        }
    }
    parts.join("/")
}

fn files_under(root: &Path, relative: &str, found: &mut Vec<String>) {
    let path = root.join(relative);
    if path.is_file() {
        found.push(relative.to_owned());
        return;
    }
    let Ok(entries) = std::fs::read_dir(&path) else {
        return;
    };
    for entry in entries {
        let entry = entry.expect("read a directory entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        if matches!(name.as_str(), "target" | ".git") {
            continue;
        }
        files_under(root, &format!("{relative}/{name}"), found);
    }
}

fn is_test_path(path: &str) -> bool {
    path.split('/').any(|part| part == "tests")
        || path.ends_with("/tests.rs")
        || path.ends_with("_tests.rs")
}

fn read(root: &Path, path: &str) -> String {
    String::from_utf8_lossy(&std::fs::read(root.join(path)).unwrap_or_default()).into_owned()
}

/// The quoted value of `key = "..."` in one manifest line, if any.
fn quoted_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut search = 0;
    while let Some(found) = line[search..].find(key) {
        let start = search + found;
        search = start + key.len();
        let before = line[..start].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-') {
            continue;
        }
        let rest = line[search..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start().strip_prefix('"')?;
        return rest.find('"').map(|end| &rest[..end]);
    }
    None
}

/// Workspace crates the helper crates build with, found from the path
/// dependencies in their manifests (dev-dependencies excluded).
fn helper_crate_closure(root: &Path) -> BTreeSet<String> {
    let mut workspace = BTreeMap::new();
    let mut section = String::new();
    for line in read(root, "Cargo.toml").lines() {
        let line = line.trim();
        if line.starts_with('[') {
            section = line.to_owned();
        } else if section == "[workspace.dependencies]" {
            if let (Some(name), Some(path)) = (line.split('=').next(), quoted_value(line, "path")) {
                workspace.insert(name.trim().to_owned(), normalize(Path::new(path)));
            }
        }
    }
    let mut queue: Vec<String> = HELPER_CRATES.iter().map(|&path| path.to_owned()).collect();
    let mut closure = BTreeSet::new();
    while let Some(krate) = queue.pop() {
        if !closure.insert(krate.clone()) {
            continue;
        }
        let manifest = read(root, &format!("{krate}/Cargo.toml"));
        assert!(!manifest.is_empty(), "{krate}/Cargo.toml is missing");
        let mut section = String::new();
        for line in manifest.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                section = line.to_owned();
                continue;
            }
            if !section.contains("dependencies") || section.contains("dev-dependencies") {
                continue;
            }
            if let Some(path) = quoted_value(line, "path") {
                queue.push(normalize(&Path::new(&krate).join(path)));
            } else if line.contains("workspace = true") {
                let name = line.split(['=', '.', ' ']).next().unwrap_or_default();
                if let Some(path) = workspace.get(name) {
                    queue.push(path.clone());
                }
            }
        }
    }
    closure
}

/// Files of a crate that go into its build: everything except tests,
/// examples, benches and Markdown.
fn crate_build_files(root: &Path, krate: &str) -> Vec<String> {
    let mut files = Vec::new();
    files_under(root, krate, &mut files);
    files.retain(|file| {
        let inner = &file[krate.len() + 1..];
        !inner.starts_with("tests/")
            && !inner.starts_with("examples/")
            && !inner.starts_with("benches/")
            && !inner.ends_with(".md")
    });
    files
}

/// Files a Rust source file compiles in: `mod name;` children, `#[path]`
/// modules and `include_str!`/`include_bytes!` literals. Test-only modules
/// are left out.
fn compiled_in(root: &Path, file: &str) -> Vec<String> {
    let source = read(root, file);
    let directory = Path::new(file).parent().unwrap_or(Path::new(""));
    let module_directory = match Path::new(file).file_name().and_then(|name| name.to_str()) {
        Some("mod.rs" | "lib.rs" | "main.rs") => directory.to_owned(),
        _ => PathBuf::from(file.trim_end_matches(".rs")),
    };
    let mut found = Vec::new();
    for macro_name in ["include_str!(\"", "include_bytes!(\""] {
        for (start, _) in source.match_indices(macro_name) {
            let rest = &source[start + macro_name.len()..];
            if let Some(end) = rest.find('"') {
                found.push(normalize(&directory.join(&rest[..end])));
            }
        }
    }
    let mut pending_path = None;
    let mut pending_test = false;
    for line in source.lines() {
        let mut line = line.trim();
        while line.starts_with("#[") {
            let Some(end) = line.find(']') else { break };
            let attribute = &line[..=end];
            if let Some(path) = quoted_value(attribute, "path") {
                pending_path = Some(path.to_owned());
            }
            pending_test |= cfg_requires_test(attribute);
            line = line[end + 1..].trim_start();
        }
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let declaration = line
            .strip_prefix("pub(crate) ")
            .or_else(|| line.strip_prefix("pub(super) "))
            .or_else(|| line.strip_prefix("pub "))
            .unwrap_or(line);
        if let Some(name) = declaration
            .strip_prefix("mod ")
            .and_then(|rest| rest.strip_suffix(';'))
        {
            let name = name.trim();
            if !pending_test {
                if let Some(path) = &pending_path {
                    found.push(normalize(&directory.join(path)));
                } else {
                    let flat = module_directory.join(format!("{name}.rs"));
                    let nested = module_directory.join(name).join("mod.rs");
                    if root.join(&nested).is_file() && !root.join(&flat).is_file() {
                        found.push(normalize(&nested));
                    } else {
                        found.push(normalize(&flat));
                    }
                }
            }
        }
        pending_path = None;
        pending_test = false;
    }
    found.retain(|path| !is_test_path(path));
    found
}

/// Whether a `#[cfg(...)]` attribute holds only in test builds: `cfg(test)`,
/// or `cfg(all(...))` with `test` as one of its own arguments. A `test`
/// nested in `any(...)` or `not(...)` does not make the item test-only.
fn cfg_requires_test(attribute: &str) -> bool {
    let compact: String = attribute.chars().filter(|c| !c.is_whitespace()).collect();
    if compact == "#[cfg(test)]" {
        return true;
    }
    let Some(arguments) = compact
        .strip_prefix("#[cfg(all(")
        .and_then(|rest| rest.strip_suffix("))]"))
    else {
        return false;
    };
    let mut depth = 0;
    let mut start = 0;
    let mut top_level = Vec::new();
    for (index, character) in arguments.char_indices() {
        match character {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                top_level.push(&arguments[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    top_level.push(&arguments[start..]);
    top_level.contains(&"test")
}

/// Whether Rust source names a reader entry point by module path or type.
fn names_reader_entry(source: &str) -> bool {
    if source.contains("AbilityGrants") || source.contains("AbilityHelperLauncher") {
        return true;
    }
    [
        "ability_grants",
        "ability_helper",
        "ability_use",
        "ability_access",
        "ability",
    ]
    .iter()
    .any(|module| {
        let pattern = format!("{module}::");
        source.match_indices(&pattern).any(|(start, _)| {
            !source[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
    })
}

/// Existing `scripts/...` files that a workflow or script names.
fn scripts_named(root: &Path, source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (start, _) in source.match_indices("scripts/") {
        let tail: String = source[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-'))
            .collect();
        let tail = tail.trim_end_matches(['.', '/']);
        if root.join(tail).is_file() {
            found.push(tail.to_owned());
        }
    }
    found
}

/// Every file that can change the reader helpers or who reaches them, with
/// the reason it was derived.
fn derived_reader_inputs(root: &Path, list: &[String]) -> BTreeMap<String, &'static str> {
    let mut derived = BTreeMap::new();
    derived.insert("Cargo.toml".to_owned(), "workspace manifest");
    derived.insert("Cargo.lock".to_owned(), "workspace lock file");
    let mut rust_sources = Vec::new();
    for krate in helper_crate_closure(root) {
        for file in crate_build_files(root, &krate) {
            if file.ends_with(".rs") {
                rust_sources.push(file.clone());
            }
            derived.insert(file, "built into a reader helper");
        }
    }
    let mut listed_files = Vec::new();
    for entry in list {
        files_under(root, entry, &mut listed_files);
    }
    rust_sources.extend(
        listed_files
            .iter()
            .filter(|file| file.ends_with(".rs"))
            .cloned(),
    );
    rust_sources.retain(|file| !is_test_path(file));
    let mut scanned = BTreeSet::new();
    while let Some(file) = rust_sources.pop() {
        if !scanned.insert(file.clone()) {
            continue;
        }
        for child in compiled_in(root, &file) {
            if covered(&child, list) || derived.contains_key(&child) {
                rust_sources.push(child.clone());
            }
            derived
                .entry(child)
                .or_insert("compiled in by a listed file");
        }
    }
    let mut cerebellum = Vec::new();
    files_under(root, "crates/cerebellum/src", &mut cerebellum);
    for file in cerebellum {
        if file.ends_with(".rs") && !is_test_path(&file) && names_reader_entry(&read(root, &file)) {
            derived.entry(file).or_insert("names a reader entry point");
        }
    }
    let mut release = Vec::new();
    files_under(root, ".github/workflows", &mut release);
    files_under(root, "scripts", &mut release);
    let mut follow: Vec<String> = listed_files
        .iter()
        .filter(|file| file.starts_with(".github/") || file.starts_with("scripts/"))
        .cloned()
        .collect();
    for file in release {
        let source = read(root, &file);
        if HELPER_NAMES.iter().any(|name| source.contains(name)) {
            derived.entry(file).or_insert("names a reader helper");
        }
    }
    let mut followed = BTreeSet::new();
    while let Some(file) = follow.pop() {
        if !followed.insert(file.clone()) {
            continue;
        }
        for script in scripts_named(root, &read(root, &file)) {
            if covered(&script, list) {
                follow.push(script.clone());
            }
            derived
                .entry(script)
                .or_insert("run by a listed workflow or script");
        }
    }
    derived
}

/// Everything wrong with `list` and `exemptions` against the derived inputs.
fn inventory_problems(root: &Path, list: &[String], exemptions: &[(&str, &str)]) -> Vec<String> {
    let derived = derived_reader_inputs(root, list);
    let exempt: BTreeMap<&str, &str> = exemptions.iter().copied().collect();
    let mut problems = Vec::new();
    if exempt.len() != exemptions.len() {
        problems.push("an exemption is listed twice".to_owned());
    }
    for entry in list {
        if !root.join(entry).exists() {
            problems.push(format!("listed path names nothing: {entry}"));
        }
    }
    for (path, why) in &derived {
        if !covered(path, list) && !exempt.contains_key(path.as_str()) {
            problems.push(format!("not reviewed or exempted ({why}): {path}"));
        }
    }
    for (path, reason) in &exempt {
        if reason.trim().is_empty() {
            problems.push(format!("exemption without a reason: {path}"));
        }
        if covered(path, list) {
            problems.push(format!("exempted but also listed: {path}"));
        } else if !derived.contains_key(*path) {
            problems.push(format!("exemption matches no derived input: {path}"));
        }
    }
    problems
}

#[test]
fn every_derived_reader_input_is_reviewed_or_exempted_with_a_reason() {
    let problems = inventory_problems(&workspace_root(), &reviewed_paths(), NOT_READER_SPECIFIC);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Dropping a reviewed path, listing a missing one, or keeping an exemption
/// that no longer applies is each reported.
#[test]
fn inventory_drift_is_reported() {
    let root = workspace_root();
    let list = reviewed_paths();
    let without_planes: Vec<String> = list
        .iter()
        .filter(|entry| *entry != "crates/cerebellum/src/planes.rs")
        .cloned()
        .collect();
    let problems = inventory_problems(&root, &without_planes, NOT_READER_SPECIFIC);
    assert!(
        problems
            .iter()
            .any(|problem| problem.ends_with(": crates/cerebellum/src/planes.rs")),
        "{problems:?}"
    );

    let mut with_missing = list.clone();
    with_missing.push("scripts/no-such-reader-script.sh".to_owned());
    let problems = inventory_problems(&root, &with_missing, NOT_READER_SPECIFIC);
    assert_eq!(
        problems,
        ["listed path names nothing: scripts/no-such-reader-script.sh"]
    );

    let mut stale = NOT_READER_SPECIFIC.to_vec();
    stale.push(("docs/hardened-runtime.md", "never derived"));
    stale.push(("crates/cerebellum/src/planes.rs", "also listed"));
    let problems = inventory_problems(&root, &list, &stale);
    assert_eq!(
        problems,
        [
            "exempted but also listed: crates/cerebellum/src/planes.rs",
            "exemption matches no derived input: docs/hardened-runtime.md",
        ]
    );
}

/// The derivation must find the inputs it exists to find, or the main test
/// could pass by deriving nothing.
#[test]
fn the_derivation_finds_known_reader_inputs() {
    let root = workspace_root();
    let closure = helper_crate_closure(&root);
    for krate in [
        "crates/cerebellum-ability",
        "crates/cerebellum-ability-fda",
        "crates/cerebellum-ability-pim",
        "crates/cerebellum-macos",
    ] {
        assert!(closure.contains(krate), "{krate} missing from {closure:?}");
    }
    let derived = derived_reader_inputs(&root, &reviewed_paths());
    for input in [
        "crates/build-provenance.rs",
        "crates/cerebellum-ability-pim/entitlements.plist",
        "crates/cerebellum-macos/src/peer_attestation.rs",
        "crates/cerebellum/src/ability_helper.rs",
        "crates/cerebellum/src/planes.rs",
        "crates/cerebellum/src/management_dispatch/ability_access.rs",
        "crates/cerebellum/src/tool_dispatch.rs",
        ".github/workflows/release.yml",
        "scripts/release/macos-sign-notarize.sh",
    ] {
        assert!(derived.contains_key(input), "{input} was not derived");
    }
}

#[test]
fn only_test_only_cfgs_drop_a_module() {
    assert!(cfg_requires_test("#[cfg(test)]"));
    assert!(cfg_requires_test(
        "#[cfg(all(target_os = \"macos\", test))]"
    ));
    assert!(!cfg_requires_test(
        "#[cfg(all(feature = \"computer-use\", any(target_os = \"macos\", test)))]"
    ));
    assert!(!cfg_requires_test("#[cfg(not(test))]"));
    assert!(!cfg_requires_test("#[cfg(target_os = \"macos\")]"));
}

#[test]
fn reader_entry_points_are_matched_only_as_whole_module_names() {
    assert!(names_reader_entry("use crate::ability_grants::Stamp;"));
    assert!(names_reader_entry(
        "crate::ability::AbilityPlane::default()"
    ));
    assert!(names_reader_entry(
        "let launcher = AbilityHelperLauncher::default();"
    ));
    assert!(!names_reader_entry("use crate::computer_ability::Thing;"));
    assert!(!names_reader_entry("let ability = 1;"));
}
