//! Desktop code can depend on the shared crates, not on the module that serves it.

use std::path::{Path, PathBuf};

use crate::support::source_scan;

const ROOTS: &[&str] = &[
    "computer_capability",
    "open_app_history.rs",
    "runtime/release.rs",
    "runtime/result_schema.rs",
    "runtime/servable.rs",
];

fn rust_files(path: &Path, files: &mut Vec<PathBuf>) {
    if path.is_dir() {
        for entry in path.read_dir().unwrap() {
            rust_files(&entry.unwrap().path(), files);
        }
    } else if path.extension().is_some_and(|ext| ext == "rs") {
        files.push(path.to_owned());
    }
}

/// Walk one `crate::` path, including every arm of a nested use tree.
fn paths<'a>(
    tokens: &[(usize, &'a str)],
    mut prefix: Vec<&'a str>,
    visit: &mut impl FnMut(usize, &[&str]),
) -> usize {
    let Some(&(line, head)) = tokens.first() else {
        return 0;
    };
    if head == "{" {
        let mut next = 1;
        while let Some(&(_, arm)) = tokens.get(next) {
            match arm {
                "}" => return next + 1,
                "," => next += 1,
                "as" => next += 2,
                _ => next += paths(&tokens[next..], prefix.clone(), visit),
            }
        }
        return next;
    }
    prefix.push(head);
    if tokens.get(1).is_some_and(|&(_, sep)| sep == "::") {
        2 + paths(&tokens[2..], prefix, visit)
    } else {
        visit(line, &prefix);
        1
    }
}

fn violations(source: &str) -> Vec<(usize, String)> {
    let code = source_scan::shipped_code(source);
    let lines: Vec<_> = (1..).zip(code.lines()).collect();
    let tokens = source_scan::tokens(&lines);
    let mut violations = Vec::new();
    for (i, pair) in tokens.windows(2).enumerate() {
        if pair[0].1 != "crate" || pair[1].1 != "::" {
            continue;
        }
        paths(&tokens[i + 2..], Vec::new(), &mut |line, path| {
            if !matches!(
                path,
                ["computer_capability" | "open_app_history", ..]
                    | ["runtime", "release" | "result_schema" | "servable", ..]
            ) {
                violations.push((line, format!("crate::{}", path.join("::"))));
            }
        });
    }
    violations
}

#[test]
fn desktop_product_code_does_not_name_the_module() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cerebellum-desktop/src");
    let mut files = Vec::new();
    for relative in ROOTS {
        let path = src.join(relative);
        assert!(path.exists(), "desktop source root missing: {relative}");
        rust_files(&path, &mut files);
    }
    let test_only = source_scan::test_only_module_files(&files);
    let mut scanned = 0;
    let mut found = Vec::new();
    for file in files.iter().filter(|file| !test_only.contains(file)) {
        scanned += 1;
        for (line, name) in violations(&std::fs::read_to_string(file).unwrap()) {
            found.push(format!(
                "{}:{line}: {name}",
                file.strip_prefix(&src).unwrap().display()
            ));
        }
    }
    found.sort_unstable();
    println!(
        "desktop boundary: {scanned} product files, {} module references",
        found.len()
    );
    assert!(
        found.is_empty(),
        "desktop code names the module:\n{}",
        found.join("\n")
    );
    assert!(
        scanned >= 75,
        "desktop source scan checked only {scanned} files"
    );
}

#[test]
fn module_product_code_cannot_name_desktop_fixtures() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let test_only = source_scan::test_only_module_files(&files);
    let mut found = Vec::new();
    for file in files.iter().filter(|file| !test_only.contains(file)) {
        let code = source_scan::shipped_code(&std::fs::read_to_string(file).unwrap());
        let lines: Vec<_> = (1..).zip(code.lines()).collect();
        let mut named = "";
        for (line, word) in source_scan::tokens(&lines) {
            // scripts/lib/call-scope-scan.py knows the two conditions under which the
            // module may name the fixtures of the abilities, and that a release refuses both.
            if word == "for_tests" && named != "cerebellum_ability_service" {
                found.push(format!(
                    "{}:{line}",
                    file.strip_prefix(&src).unwrap().display()
                ));
            }
            if word != "::" {
                named = word;
            }
        }
    }
    assert!(
        found.is_empty(),
        "production code names test fixtures: {found:?}"
    );
}

#[test]
fn desktop_boundary_catches_grouped_and_split_paths_but_not_test_code() {
    let source = r#"
        use crate::{computer_capability::Apps, runtime::{servable, bind_facts as routes}};
        fn shipped() { crate
           ::management::ManagementPlane::new(); }
        #[cfg(all(test, windows))]
        mod tests { use crate::Planes; }
        // crate::TerminalArbiter
        const TEXT: &str = "crate::Planes";
    "#;
    assert_eq!(
        violations(source),
        [
            (2, "crate::runtime::bind_facts".into()),
            (4, "crate::management::ManagementPlane::new".into()),
        ]
    );
}
