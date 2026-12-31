use super::disclaimed_binary_paths::{tokens, Token, TokenKind};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const X11_RUNNER: &str = "scripts/lib/run-x11-ignored.py";
const WINDOWS_BROWSER: &str = ".github/workflows/windows.yml";
const HOST_LINUX: &str = "crates/cerebellum-native-host/tests/real_browser_ci/linux.sh";
const HOST_WINDOWS: &str = "crates/cerebellum-native-host/tests/real_browser_ci/windows.ps1";
const HOST_RELEASE_LINUX: &str =
    "crates/cerebellum-native-host/tests/real_browser_ci/release-linux.sh";
const RUNNERS: &[&str] = &[
    X11_RUNNER,
    "scripts/lib/ability-host-crossing.sh",
    HOST_LINUX,
    HOST_WINDOWS,
    HOST_RELEASE_LINUX,
    "crates/cerebellum-native-host/tests/real_browser_ci/debian-automatic.sh",
    "crates/cerebellum-native-host/tests/real_browser_ci/extension-session.py",
    "crates/cerebellum-computer/src/platform/linux/fixtures/run-keyboard.sh",
    "crates/cerebellum-computer/src/platform/linux/fixtures/run-picture.sh",
    "crates/cerebellum-computer/src/platform/linux/fixtures/run-semantic.sh",
    "crates/cerebellum-windows/tests/windows-image-predicates.ps1",
];

fn punctuation(word: &Token, value: &str) -> bool {
    word.kind == TokenKind::Punctuation && word.text == value
}

fn attribute_end(words: &[Token], after_open: usize) -> Option<usize> {
    let mut depth = 1;
    for (index, word) in words.iter().enumerate().skip(after_open) {
        if punctuation(word, "[") {
            depth += 1;
        } else if punctuation(word, "]") {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

fn ignore_reasons<'a>(attribute: &'a [Token], found: &mut Vec<(usize, &'a str)>) {
    if attribute
        .first()
        .is_some_and(|word| word.kind == TokenKind::Identifier && word.text == "ignore")
    {
        let reason = match &attribute[1..] {
            [equals, literal] if punctuation(equals, "=") && literal.kind == TokenKind::Literal => {
                literal.text.as_str()
            }
            _ => "",
        };
        found.push((attribute[0].line, reason));
    } else if let [head, open, arguments @ .., close] = attribute {
        if head.text != "cfg_attr" || !punctuation(open, "(") || !punctuation(close, ")") {
            return;
        }
        // The first argument is a cfg expression, not an attribute.
        let mut depth = 0;
        let mut start = None;
        for (index, word) in arguments.iter().enumerate() {
            if punctuation(word, "(") {
                depth += 1;
            } else if punctuation(word, ")") {
                depth -= 1;
            } else if depth == 0 && punctuation(word, ",") {
                if let Some(start) = start {
                    ignore_reasons(&arguments[start..index], found);
                }
                start = Some(index + 1);
            }
        }
        if let Some(start) = start {
            ignore_reasons(&arguments[start..], found);
        }
    }
}

fn is_attribute(words: &[Token]) -> bool {
    matches!(words, [hash, bracket, ..] if punctuation(hash, "#") && punctuation(bracket, "["))
}

fn following_function(mut words: &[Token]) -> Option<&str> {
    while is_attribute(words) {
        words = &words[attribute_end(words, 2)? + 1..];
    }
    while let Some((word, rest)) = words.split_first() {
        match word.text.as_str() {
            "fn" => {
                let name = rest.first()?;
                return (name.kind == TokenKind::Identifier).then_some(name.text.as_str());
            }
            "pub" if rest.first().is_some_and(|word| punctuation(word, "(")) => {
                let close = rest.iter().position(|word| punctuation(word, ")"))?;
                words = &rest[close + 1..];
                continue;
            }
            "async" | "unsafe" | "pub" => words = rest,
            _ => break,
        }
    }
    None
}

fn commands(text: &str) -> String {
    text.lines()
        .map(str::trim_start)
        .filter(|line| !line.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
}

fn names_case(text: &str, name: &str) -> bool {
    text.lines().any(|line| {
        !line.contains("--skip")
            && line
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|word| word == name)
    })
}

#[derive(Default)]
struct Coverage {
    workflows: BTreeMap<String, String>,
    runners: BTreeMap<&'static str, String>,
}

impl Coverage {
    fn read(root: &Path) -> Self {
        let workflows: BTreeMap<_, _> = fs::read_dir(root.join(".github/workflows"))
            .expect("read workflows")
            .map(|entry| entry.expect("workflow entry").path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|ext| ext == "yml" || ext == "yaml")
            })
            .map(|path| {
                let key = repo_path(root, &path);
                (
                    key,
                    commands(&fs::read_to_string(path).expect("read workflow")),
                )
            })
            .collect();
        let runners = RUNNERS
            .iter()
            .copied()
            .filter(|runner| {
                workflows
                    .values()
                    .any(|workflow| workflow.contains(*runner))
            })
            .map(|runner| {
                let source = fs::read_to_string(root.join(runner))
                    .unwrap_or_else(|error| panic!("read runner {runner}: {error}"));
                (runner, commands(&source))
            })
            .collect();
        Self { workflows, runners }
    }

    fn covers(&self, path: &str, name: &str, requirement: &str) -> bool {
        if requirement == "x11" || requirement.starts_with("x11 ") {
            return matches!(
                requirement,
                "x11"
                    | "x11 noreset"
                    | "x11 no-record"
                    | "x11 two-screens"
                    | "x11 two-displays"
                    | "x11 window-manager"
            ) && self.runners.get(X11_RUNNER).is_some_and(|runner| {
                runner.contains("\"--ignored\", \"--list\"")
                    && (path.starts_with("crates/cerebellum-computer/src/")
                        || path.starts_with("crates/cerebellum-linux/src/")
                        || path == "crates/cerebellum/examples/linux_desk_check.rs"
                        || (path.starts_with("crates/cerebellum/tests/desktop/")
                            && runner.contains(r#"DESKTOP = "desktop""#)
                            && runner.contains(r#"["-p", "cerebellum", "--test", DESKTOP,"#)))
            });
        }

        let windows_lib = path
            .strip_prefix("crates/")
            .and_then(|path| path.split_once("/src/"))
            .map(|(package, _)| package)
            .filter(|package| {
                matches!(
                    *package,
                    "cerebellum" | "cerebellum-browser" | "cerebellum-windows"
                )
            });
        let windows_browsers = path.starts_with("crates/cerebellum/tests/browsers/");
        if (windows_browsers || windows_lib.is_some())
            && self.workflows.get(WINDOWS_BROWSER).is_some_and(|workflow| {
                workflow.lines().any(|line| {
                    line.contains("windows-cargo-test.ps1 -Ignored")
                        && line.contains("$prefixes[$phase]")
                        && if windows_browsers {
                            line.contains("'-p', 'cerebellum', '--test', 'browsers'")
                        } else {
                            line.contains("'--lib'")
                                && windows_lib.is_some_and(|package| {
                                    line.contains(&format!("'-p', '{package}'"))
                                })
                        }
                }) && ((name.starts_with("windows_browser_real_")
                    && workflow.contains("real = 'windows_browser_real_'"))
                    || (name.starts_with("windows_browser_headful_")
                        && workflow.contains("headful = 'windows_browser_headful_'")))
            })
        {
            return true;
        }

        // These runners select whole modules (or a prefix within one), not
        // individual names. Keep the claim tied to the selected test binary.
        if let Some(source) =
            path.strip_prefix("crates/cerebellum-native-host/tests/real_browser_ci/")
        {
            let selects = |runner: &str, selector: &str| {
                self.runners
                    .get(runner)
                    .is_some_and(|text| text.contains(selector) && text.contains("--ignored"))
            };
            let grouped = match source {
                "linux.rs" | "linux_refusals.rs" | "linux_diagnostics.rs" => {
                    name != "fixture_entry"
                        && selects(HOST_LINUX, "run_tests=(\"${test_command[@]}\" linux:: --)")
                }
                "windows.rs" => {
                    !matches!(name, "fixture_entry" | "chrome_startup_diagnostics")
                        && selects(
                            HOST_WINDOWS,
                            "--test real_browser_ci windows:: -- --ignored",
                        )
                }
                "release_sessions.rs" => {
                    name.starts_with("signed_release")
                        && (selects(
                            HOST_RELEASE_LINUX,
                            "release_sessions::signed_release -- --ignored",
                        ) || selects(
                            HOST_WINDOWS,
                            "release_sessions::signed_release -- --ignored",
                        ))
                }
                _ => false,
            };
            if grouped {
                return true;
            }
        }

        self.workflows
            .values()
            .chain(self.runners.values())
            .any(|text| text.contains("--ignored") && names_case(text, name))
    }
}

fn repo_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .expect("repo-relative path")
        .to_string_lossy()
        .replace('\\', "/")
}

fn audit_source(path: &str, source: &str, coverage: &Coverage, failures: &mut Vec<String>) {
    if !source.contains("ignore") {
        return;
    }
    let words = tokens(source);
    for (index, _) in words.iter().enumerate() {
        if !is_attribute(&words[index..]) {
            continue;
        }
        let Some(end) = attribute_end(&words, index + 2) else {
            continue;
        };
        let mut ignored = Vec::new();
        ignore_reasons(&words[index + 2..end], &mut ignored);
        for (line, reason) in ignored {
            let name = following_function(&words[end + 1..]).unwrap_or("(unnamed test)");
            match reason.split_once(':') {
                Some(("ci", detail)) if !detail.trim().is_empty() => {
                    if !coverage.covers(path, name, detail.trim()) {
                        failures.push(format!("{path}:{line}: {name} has no CI selector"));
                    }
                }
                Some(("helper" | "generator" | "measurement" | "attended" | "manual", detail))
                    if !detail.trim().is_empty() => {}
                _ => failures.push(format!(
                    "{path}:{line}: {name} needs an ignore reason beginning with helper:, generator:, measurement:, attended:, manual:, or ci:"
                )),
            }
        }
    }
}

fn audit_tree(root: &Path, dir: &Path, coverage: &Coverage, failures: &mut Vec<String>) {
    for entry in fs::read_dir(dir).expect("read Rust source directory") {
        let entry = entry.expect("Rust source entry");
        let path = entry.path();
        let kind = entry.file_type().expect("Rust source type");
        if kind.is_dir() {
            audit_tree(root, &path, coverage, failures);
        } else if kind.is_file() && path.extension().is_some_and(|extension| extension == "rs") {
            let source = fs::read_to_string(&path).expect("read Rust source");
            audit_source(&repo_path(root, &path), &source, coverage, failures);
        }
    }
}

#[test]
fn ignored_tests_explain_their_reason_and_ci_has_a_runner() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let coverage = Coverage::read(&root);
    let mut failures = Vec::new();
    audit_tree(&root, &root.join("crates"), &coverage, &mut failures);
    failures.sort_unstable();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn rejects_bare_and_unclassified_ignores_but_not_comments_or_literals() {
    let mut failures = Vec::new();
    audit_source(
        "sample.rs",
        r##"
        // #[ignore]
        const EXAMPLE: &str = r#"#[ignore]"#;
        #[ignore]
        fn bare() {}
        #[cfg_attr(any(unix, windows), cfg_attr(unix, ignore = "special runner"))]
        async fn unclassified() {}
        #[ignore = "manual: requires an installed recognizer"]
        fn manual() {}
        "##,
        &Coverage::default(),
        &mut failures,
    );
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert!(failures[0].contains(": bare needs an ignore reason"));
    assert!(failures[1].contains(": unclassified needs an ignore reason"));
}

#[test]
fn rejects_ci_cases_that_are_only_mentioned_in_comments_or_skipped() {
    let mut coverage = Coverage::default();
    coverage.workflows.insert(
        ".github/workflows/test.yml".into(),
        commands(
            "# cargo test orphan -- --ignored\n\
             cargo test scheduled_only -- --ignored --exact\n\
             cargo test -- --ignored --skip skipped",
        ),
    );
    let mut failures = Vec::new();
    audit_source(
        "sample.rs",
        r#"
        #[ignore = "ci: two displays"]
        fn orphan() {}
        #[ignore = "ci: two displays"]
        fn scheduled() {}
        #[ignore = "ci: two displays"]
        fn scheduled_only() {}
        #[ignore = "ci: two displays"]
        fn skipped() {}
        "#,
        &coverage,
        &mut failures,
    );
    assert_eq!(failures.len(), 3, "{failures:?}");
    assert!(failures[0].ends_with("orphan has no CI selector"));
    assert!(failures[1].ends_with("scheduled has no CI selector"));
    assert!(failures[2].ends_with("skipped has no CI selector"));
}

#[test]
fn windows_browser_phase_must_select_the_package_that_owns_the_test() {
    let mut coverage = Coverage::default();
    let source = "crates/cerebellum-browser/src/windows_launch/discovery.rs";
    let name = "windows_browser_real_fixture";
    for (packages, covered) in [
        ("'-p', 'cerebellum'", false),
        ("'-p', 'cerebellum', '-p', 'cerebellum-browser'", true),
    ] {
        coverage.workflows.insert(
            WINDOWS_BROWSER.into(),
            format!(
                "real = 'windows_browser_real_'\n\
                 ./scripts/windows-cargo-test.ps1 -Ignored -CargoArgs @({packages}, '--lib', $prefixes[$phase])"
            ),
        );
        assert_eq!(coverage.covers(source, name, "hosted Chrome"), covered);
    }
}
