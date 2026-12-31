//! Coverage of the broad source trees bound by the macOS readers review key.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

#[path = "../../readers_review_paths.rs"]
pub(super) mod readers_review_paths;

const RELEASE_PACKAGES: &[&str] = &[
    "cerebellum",
    "cerebellum-ability-pim",
    "cerebellum-ability-fda",
];
const DARWIN_TARGETS: &[&str] = &["aarch64-apple-darwin", "x86_64-apple-darwin"];

#[derive(Deserialize)]
struct Metadata {
    workspace_members: BTreeSet<String>,
    packages: Vec<Package>,
    resolve: Resolve,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    manifest_path: PathBuf,
}

#[derive(Deserialize)]
struct Resolve {
    root: String,
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    id: String,
    deps: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    pkg: String,
    dep_kinds: Vec<DependencyKind>,
}

#[derive(Deserialize)]
struct DependencyKind {
    // Cargo reports a null kind for normal dependencies.
    kind: Option<String>,
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

#[allow(
    clippy::disallowed_methods,
    reason = "the test reads Cargo's dependency graph without building or running the application"
)]
fn metadata(root: &Path, package: &str, target: &str) -> Metadata {
    // release-build.sh builds these packages separately with default
    // features. Ask Cargo to resolve the graph rather than interpreting
    // feature inheritance, manifest syntax or target cfgs here.
    let output = Command::new(env!("CARGO"))
        .current_dir(root)
        .args([
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            target,
            "--manifest-path",
            &format!("crates/{package}/Cargo.toml"),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Cargo metadata for {package} on {target}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn workspace_closure(root: &Path, graph: &Metadata) -> BTreeSet<PathBuf> {
    let nodes: BTreeMap<_, _> = graph
        .resolve
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    let mut pending = vec![graph.resolve.root.as_str()];
    let mut seen = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if seen.insert(id) {
            pending.extend(
                nodes[id]
                    .deps
                    .iter()
                    .filter(|dep| {
                        dep.dep_kinds
                            .iter()
                            .any(|edge| edge.kind.as_deref() != Some("dev"))
                    })
                    .map(|dep| dep.pkg.as_str()),
            );
        }
    }
    graph
        .packages
        .iter()
        .filter(|package| {
            graph.workspace_members.contains(&package.id) && seen.contains(package.id.as_str())
        })
        .map(|package| {
            // `root` is canonical; on Windows that adds the `\\?\` prefix
            // Cargo's paths lack, so compare canonical forms.
            package
                .manifest_path
                .parent()
                .unwrap()
                .canonicalize()
                .unwrap()
                .strip_prefix(root)
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// The features Cargo gives the Calendar, Reminders and Contacts helper in a
/// build with these arguments, one set for each way it is built.
#[allow(
    clippy::disallowed_methods,
    reason = "the test reads Cargo's dependency graph without building or running the application"
)]
fn organizer_helper_features(root: &Path, args: &[&str]) -> Vec<BTreeSet<String>> {
    let output = Command::new(env!("CARGO"))
        .current_dir(root)
        .args([
            "tree",
            "--locked",
            "--no-dedupe",
            "--prefix",
            "none",
            "--format",
            "{p}|{f}",
            "--target",
            DARWIN_TARGETS[0],
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "cargo tree {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|line| line.starts_with("cerebellum-ability-pim "))
        .map(|line| {
            let features = line.rsplit_once('|').unwrap().1.split(',');
            features.map(str::to_owned).collect()
        })
        .collect()
}

/// The tests of ck-cerebellum need the helper's code over synthetic stores. No
/// build of the helper program may get that feature from them.
#[test]
fn only_tests_give_the_organizer_helper_synthetic_stores() {
    let root = workspace_root();
    let has_them = |args: &[&str]| {
        let builds = organizer_helper_features(&root, args);
        assert!(!builds.is_empty(), "{args:?} doesn't build the helper");
        builds.iter().any(|build| build.contains("test-support"))
    };
    let release_build = ["-p", "cerebellum-ability-pim", "-e", "normal,build"];
    assert!(!has_them(&release_build));
    // `cargo build --workspace`
    assert!(!has_them(&["--workspace", "-e", "normal,build"]));
    assert!(has_them(&["-p", "cerebellum", "-e", "normal,build,dev"]));
}

#[test]
fn every_release_workspace_crate_is_reviewed() {
    let root = workspace_root();
    let mut resolved = BTreeSet::new();
    for package in RELEASE_PACKAGES {
        for target in DARWIN_TARGETS {
            resolved.extend(workspace_closure(&root, &metadata(&root, package, target)));
        }
    }
    let reviewed = readers_review_paths::WORKSPACE_CRATES
        .iter()
        .map(PathBuf::from)
        .collect::<BTreeSet<_>>();
    let missing: Vec<_> = resolved.difference(&reviewed).collect();
    let stale: Vec<_> = reviewed.difference(&resolved).collect();
    assert!(
        missing.is_empty() && stale.is_empty(),
        "update the reviewed crate trees: missing {missing:?}; stale {stale:?}"
    );
}

#[test]
fn every_listed_input_exists() {
    let root = workspace_root();
    let mut seen = BTreeSet::new();
    for path in readers_review_paths::reviewed_paths() {
        assert!(root.join(path).exists(), "missing reviewed path: {path}");
        assert!(seen.insert(path), "duplicate reviewed path: {path}");
    }
    for path in readers_review_paths::WORKSPACE_CRATES {
        assert!(root.join(path).join("Cargo.toml").is_file(), "{path}");
        assert!(root.join(path).join("src").is_dir(), "{path}");
        // Cargo runs a new build.rs by itself unless the manifest forbids it.
        let manifest = std::fs::read_to_string(root.join(path).join("Cargo.toml")).unwrap();
        assert!(
            root.join(path).join("build.rs").is_file()
                || manifest.lines().any(|line| line == "build = false"),
            "{path} has no build.rs, so its Cargo.toml must say build = false"
        );
    }
    for path in [
        ".github/required-checks.txt",
        ".github/workflows/release-publish.yml",
        ".github/workflows/release.yml",
        ".github/workflows/tests.yml",
        "Cargo.toml",
        "Cargo.lock",
        "crates/cerebellum/src",
        "crates/release-cargo-config.rs",
        "engram-catalog.json",
        "scripts/check-placed-hardening.sh",
        "scripts/check-repo-path-deps.sh",
        "scripts/lib/release_ci.py",
        "scripts/lib/repo-path-deps.py",
        "scripts/release-build.sh",
        "scripts/release-ci-gate.sh",
        "scripts/release",
    ] {
        assert!(
            seen.iter().any(|entry| Path::new(path).starts_with(entry)),
            "unbound release input: {path}"
        );
    }
    assert_eq!(readers_review_paths::TOOLCHAIN_PREFIX, "rust-toolchain");
}

fn mentions_module(source: &str, module: &str) -> bool {
    // Exclusions are restricted to top-level module directories. A whole
    // name catches declarations, crate-qualified and grouped imports, and
    // literal include and #[path] arguments regardless of their formatting.
    // Count incidental mentions in files with module or include syntax too:
    // an exclusion has to be obviously isolated, not just absent from one
    // import style. A directory name in the path table alone is not a use.
    let mut words = source.split(|c: char| !(c.is_alphanumeric() || c == '_'));
    words.clone().any(|word| word == module)
        && words.any(|word| {
            matches!(
                word,
                "mod" | "use" | "include" | "include_str" | "include_bytes" | "path"
            )
        })
}

fn bound_sources(path: &Path, excluded_paths: &BTreeSet<PathBuf>, rust: &mut Vec<PathBuf>) {
    if excluded_paths.contains(path) {
        return;
    }
    let kind = fs::symlink_metadata(path).unwrap().file_type();
    if kind.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            bound_sources(&entry.unwrap().path(), excluded_paths, rust);
        }
    } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
        rust.push(path.to_owned());
    }
}

fn exclusion_problems(root: &Path, exclusions: &[(&str, &str)]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut excluded = BTreeSet::new();
    for (path, reason) in exclusions {
        let relative = Path::new(path);
        if relative.parent() != Some(Path::new("crates/cerebellum/src"))
            || !relative
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        {
            problems.push(format!(
                "not a top-level cerebellum module directory: {path}"
            ));
            continue;
        }
        if !root.join(path).is_dir() {
            problems.push(format!("missing excluded directory: {path}"));
            continue;
        }
        if reason.trim().is_empty() || reason.lines().count() != 1 {
            problems.push(format!("expected a one-line exclusion reason: {path}"));
        }
        if !excluded.insert(root.join(path)) {
            problems.push(format!("duplicate exclusion: {path}"));
        }
    }
    if excluded.is_empty() {
        return problems;
    }

    let mut rust = Vec::new();
    for input in readers_review_paths::reviewed_paths() {
        bound_sources(&root.join(input), &excluded, &mut rust);
    }
    rust.sort_unstable();
    for dir in &excluded {
        let module = dir.file_name().unwrap().to_str().unwrap();
        if let Some(source) = rust
            .iter()
            .find(|source| mentions_module(&fs::read_to_string(source).unwrap(), module))
        {
            problems.push(format!(
                "excluded directory {} is referenced from {}",
                dir.strip_prefix(root).unwrap().display(),
                source.strip_prefix(root).unwrap().display()
            ));
        }
    }
    problems
}

#[test]
fn exclusions_exist_and_are_not_referenced_from_reviewed_sources() {
    let problems = exclusion_problems(&workspace_root(), readers_review_paths::EXCLUDED);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn stale_duplicate_and_referenced_exclusions_are_refused() {
    let problems = exclusion_problems(
        &workspace_root(),
        &[
            (
                "crates/cerebellum/src/no_such_reader_review_module",
                "A stale entry.",
            ),
            ("crates/cerebellum/src/tool_dispatch", ""),
            (
                "crates/cerebellum/src/tool_dispatch",
                "Named by the crate root.",
            ),
        ],
    );
    for expected in [
        "missing excluded directory",
        "one-line exclusion reason",
        "duplicate exclusion",
        "is referenced from",
    ] {
        assert!(
            problems.iter().any(|problem| problem.contains(expected)),
            "{problems:?}"
        );
    }
}

#[test]
fn declarations_imports_and_includes_count_as_references() {
    for source in [
        "pub mod\n other_plane;",
        "use crate::other_plane::a;",
        "use crate::{a, other_plane::{b, c}};",
        r##"include!( r#"../other_plane/module.rs"# );"##,
        r#"include_str!("../other_plane/report");"#,
        r#"include_bytes!("../other_plane/data");"#,
        r#"#[path = "../other_plane/module.rs"] mod alias;"#,
    ] {
        assert!(mentions_module(source, "other_plane"), "{source}");
    }
    assert!(!mentions_module(
        "use crate::not_other_plane;",
        "other_plane"
    ));
    assert!(!mentions_module(
        r#"const EXCLUDED: &str = "crates/cerebellum/src/other_plane";"#,
        "other_plane"
    ));
}

#[test]
fn non_reader_declarations_have_reasons() {
    for (path, reason) in readers_review_paths::NON_READER_INPUTS {
        assert!(workspace_root().join(path).is_file(), "missing: {path}");
        assert!(
            !reason.trim().is_empty() && reason.lines().count() == 1,
            "expected a one-line reason: {path}"
        );
        assert!(
            !readers_review_paths::reviewed_paths().any(|bound| Path::new(path).starts_with(bound)),
            "already bound: {path}"
        );
    }
}

/// The bound crate trees and other inputs are meant to close over every file
/// the release packages compile. Rather than assume it, read rustc's
/// dependency files from a Darwin release check of each release binary and
/// refuse any in-repository input that no bound path or non-reader
/// declaration covers. Registry and toolchain sources lie outside the
/// repository and are ignored.
///
/// macOS only, for this Mac's own Darwin target: the Linux build hosts have
/// no Darwin standard library to check against.
#[cfg(target_os = "macos")]
mod dep_info {
    use super::*;

    const RELEASE_BINARIES: &[(&str, &str)] = &[
        ("cerebellum", "ck-cerebellum"),
        ("cerebellum-ability-pim", "ck-cerebellum-pim"),
        ("cerebellum-ability-fda", "ck-cerebellum-fda"),
    ];

    #[derive(Default, Deserialize)]
    struct ArtifactTarget {
        #[serde(default)]
        kind: Vec<String>,
    }

    #[derive(Deserialize)]
    struct Message {
        reason: String,
        #[serde(default)]
        filenames: Vec<PathBuf>,
        #[serde(default)]
        fresh: bool,
        #[serde(default)]
        package_id: String,
        #[serde(default)]
        out_dir: Option<PathBuf>,
        #[serde(default)]
        target: ArtifactTarget,
    }

    #[derive(Default)]
    struct ReleaseInputs {
        dep_info: Vec<PathBuf>,
        build_script: Vec<PathBuf>,
    }

    fn darwin_target() -> &'static str {
        match std::env::consts::ARCH {
            "aarch64" => "aarch64-apple-darwin",
            "x86_64" => "x86_64-apple-darwin",
            other => panic!("no Darwin release target for {other}"),
        }
    }

    /// Cargo can expose a build script through an un-hashed executable in its
    /// build directory while rustc names dep-info with the unit's hash, either
    /// beside that executable or in the profile's `deps` directory.
    fn hashed_build_script_dep_info(output: &Path) -> Option<[PathBuf; 2]> {
        if output.file_name()?.to_str()? != "build-script-build" {
            return None;
        }
        let output_dir = output.parent()?;
        let unit_dir = if output_dir.file_name()?.to_str()? == "out" {
            output_dir.parent()?
        } else {
            output_dir
        };
        let unit_name = unit_dir.file_name()?.to_str()?;
        let unit_parent = unit_dir.parent()?;
        let (hash, build_parent) = if unit_parent.file_name()?.to_str()? == "build" {
            (unit_name.rsplit_once('-')?.1, unit_parent)
        } else {
            (unit_name, unit_parent.parent()?)
        };
        if hash.is_empty() || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        if build_parent.file_name()?.to_str()? != "build" {
            return None;
        }
        let name = format!("build_script_build-{hash}.d");
        Some([
            output_dir.join(&name),
            build_parent.parent()?.join("deps").join(name),
        ])
    }

    fn cargo_registry_sources(root: &Path) -> Option<PathBuf> {
        let home = std::env::var_os("CARGO_HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))?;
        root.join(home).join("registry/src").canonicalize().ok()
    }

    /// A cache can restore a fresh registry build script without its dep-info.
    /// The readers review key binds Cargo.lock, which pins registry sources
    /// by checksum. The exception assumes these sources contain no absolute
    /// rustc includes into this checkout. Require an external registry manifest,
    /// artifacts under the isolated target, and recorded rerun paths that all
    /// resolve outside the repository. Never exempt in-repository units.
    fn can_omit_dep_info(
        root: &Path,
        target_dir: &Path,
        registry_sources: Option<&Path>,
        manifest: Option<&Path>,
        script_runs: Option<&[PathBuf]>,
        message: &Message,
    ) -> bool {
        if !message.fresh
            || !message.package_id.starts_with("registry+")
            || !message
                .target
                .kind
                .iter()
                .any(|kind| kind == "custom-build")
            || message.filenames.is_empty()
            || !message.filenames.iter().all(|path| {
                path.canonicalize()
                    .is_ok_and(|path| path.starts_with(target_dir))
            })
        {
            return false;
        }
        let Some((registry, manifest)) = registry_sources.zip(manifest) else {
            return false;
        };
        let Ok(manifest) = manifest.canonicalize() else {
            return false;
        };
        if manifest.starts_with(root) || !manifest.starts_with(registry) {
            return false;
        }
        let package_root = manifest.parent().unwrap();
        script_runs.is_some_and(|runs| {
            !runs.is_empty()
                && runs.iter().all(|out_dir| {
                    recorded_rerun_paths(out_dir, package_root).is_ok_and(|paths| {
                        paths.into_iter().all(|path| {
                            resolve_watch(&path).is_ok_and(|path| !path.starts_with(root))
                        })
                    })
                })
        })
    }

    fn dep_info_for_artifact(
        message: &Message,
        can_omit: impl FnOnce() -> bool,
    ) -> Result<Vec<PathBuf>, String> {
        let mut candidates = Vec::new();
        for output in &message.filenames {
            // rustc writes <crate>-<hash>.d beside the unit's output, which
            // may carry a lib prefix. Older Cargo also leaves build-script
            // dep-info beside its un-hashed executable.
            let stem = output.file_stem().unwrap().to_str().unwrap();
            for stem in [stem, stem.strip_prefix("lib").unwrap_or(stem)] {
                candidates.push(output.with_file_name(format!("{stem}.d")));
            }
            if stem == "build-script-build" {
                candidates.push(output.with_file_name("build_script_build.d"));
            }
            if let Some(paths) = hashed_build_script_dep_info(output) {
                candidates.extend(paths);
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        let found: Vec<_> = candidates
            .into_iter()
            .filter(|candidate| candidate.is_file())
            .collect();
        if found.is_empty() && !can_omit() {
            return Err(format!(
                "no dependency file beside or in deps for {:?}",
                message.filenames
            ));
        }
        Ok(found)
    }

    /// The compiler and build-script runtime inputs from one release check.
    #[allow(
        clippy::disallowed_methods,
        reason = "the test type-checks the release packages to read rustc's dependency files; it runs only their build scripts"
    )]
    fn release_dep_info(
        root: &Path,
        target_dir: &str,
        package: &str,
        binary: &str,
        target: &str,
    ) -> ReleaseInputs {
        let mut command = Command::new(env!("CARGO"));
        command.current_dir(root).args([
            "check",
            "--release",
            "--locked",
            "--message-format",
            "json",
            "--target",
            target,
            "--target-dir",
            target_dir,
            "-p",
            package,
            "--bin",
            binary,
        ]);
        // The CEREBELLUM_*_REVIEW_REVISION variables name the reviewed commit
        // a build may ship. Their CI test values refuse a release build, and
        // a real value checks the worktree against that commit. Check the
        // unbound release here; picture text has a separate source inventory.
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(|name| {
                name.starts_with("CEREBELLUM_") && name.ends_with("_REVIEW_REVISION")
            }) {
                command.env_remove(name);
            }
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "release check of {package} on {target}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let manifests: BTreeMap<_, _> = metadata(root, package, target)
            .packages
            .into_iter()
            .map(|package| (package.id, package.manifest_path))
            .collect();
        let registry_sources = cargo_registry_sources(root);
        let messages = String::from_utf8(output.stdout).unwrap();
        collect_release_inputs(
            root,
            Path::new(target_dir),
            registry_sources.as_deref(),
            &manifests,
            messages
                .lines()
                .map(|line| serde_json::from_str(line).unwrap()),
        )
    }

    fn collect_release_inputs(
        root: &Path,
        target_dir: &Path,
        registry_sources: Option<&Path>,
        manifests: &BTreeMap<String, PathBuf>,
        messages: impl IntoIterator<Item = Message>,
    ) -> ReleaseInputs {
        let mut script_runs = BTreeMap::<_, Vec<_>>::new();
        let mut artifacts = Vec::new();
        for message in messages {
            match message.reason.as_str() {
                "compiler-artifact" => artifacts.push(message),
                "build-script-executed" => script_runs.entry(message.package_id).or_default().push(
                    message
                        .out_dir
                        .expect("build-script execution without OUT_DIR"),
                ),
                _ => {}
            }
        }
        let mut release = ReleaseInputs::default();
        for (package_id, runs) in &script_runs {
            let manifest = manifests.get(package_id).unwrap_or_else(|| {
                panic!("build-script package absent from metadata: {package_id}")
            });
            let manifest = manifest
                .canonicalize()
                .unwrap_or_else(|error| panic!("{}: {error}", manifest.display()));
            // A dependency outside the checkout can still watch a file in it.
            for out_dir in runs {
                release
                    .build_script
                    .extend(rerun_inputs(out_dir, manifest.parent().unwrap()));
            }
        }
        for message in artifacts {
            release.dep_info.extend(
                dep_info_for_artifact(&message, || {
                    can_omit_dep_info(
                        root,
                        target_dir,
                        registry_sources,
                        manifests.get(&message.package_id).map(PathBuf::as_path),
                        script_runs.get(&message.package_id).map(Vec::as_slice),
                        &message,
                    )
                })
                .unwrap_or_else(|error| panic!("{}: {error}", message.package_id)),
            );
        }
        release
    }

    /// Cargo retains build-script stdout on fresh runs. The older layout calls
    /// the file `output`; the build-unit layout uses `stdout` in the run dir.
    /// Cargo resolves relative rerun paths from the package directory.
    fn recorded_rerun_paths(out_dir: &Path, package_root: &Path) -> Result<Vec<PathBuf>, String> {
        let run_dir = out_dir
            .parent()
            .ok_or_else(|| format!("build-script OUT_DIR has no parent: {}", out_dir.display()))?;
        for output in ["output", "stdout", "run/stdout"].map(|name| run_dir.join(name)) {
            match fs::read(&output) {
                Ok(stdout) => {
                    // Cargo skips a non-UTF-8 line rather than losing all
                    // directives from the build-script run.
                    return Ok(stdout
                        .split(|byte| *byte == b'\n')
                        .filter_map(|line| std::str::from_utf8(line).ok())
                        .map(str::trim)
                        .filter_map(|line| {
                            line.strip_prefix("cargo:rerun-if-changed=")
                                .or_else(|| line.strip_prefix("cargo::rerun-if-changed="))
                        })
                        .map(|path| package_root.join(path.trim_end()))
                        .collect());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("{}: {error}", output.display())),
            }
        }
        Err(format!(
            "no build-script output beside {}",
            out_dir.display()
        ))
    }

    /// Resolve existing symlinks even when the watched file is absent. Cargo
    /// permits missing watches, but an absent repository path still needs a
    /// binding so adding the file later invalidates the release review.
    fn resolve_watch(path: &Path) -> std::io::Result<PathBuf> {
        let mut ancestor = path;
        loop {
            match ancestor.canonicalize() {
                Ok(mut resolved) => {
                    for part in path.strip_prefix(ancestor).unwrap().components() {
                        match part {
                            std::path::Component::ParentDir => {
                                resolved.pop();
                            }
                            std::path::Component::Normal(name) => resolved.push(name),
                            _ => {}
                        }
                    }
                    return Ok(resolved);
                }
                Err(error) if missing_watch(&error) => {
                    ancestor = ancestor.parent().ok_or(error)?;
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn missing_watch(error: &std::io::Error) -> bool {
        matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        )
    }

    /// Directory watches invalidate the cache but do not name a file input.
    fn rerun_inputs(out_dir: &Path, package_root: &Path) -> Vec<PathBuf> {
        recorded_rerun_paths(out_dir, package_root)
            .unwrap_or_else(|error| panic!("{error}"))
            .into_iter()
            .filter_map(|path| {
                match fs::metadata(&path) {
                    Ok(metadata) if !metadata.is_file() => return None,
                    Ok(_) => {}
                    Err(error) if missing_watch(&error) => {}
                    Err(error) => panic!("{}: {error}", path.display()),
                }
                Some(
                    resolve_watch(&path)
                        .unwrap_or_else(|error| panic!("{}: {error}", path.display())),
                )
            })
            .collect()
    }

    /// The input files in one rustc dependency file. After the first rule,
    /// rustc writes each input as its own empty rule, `<path>:`, escaping
    /// spaces with a backslash; comment lines carry environment inputs.
    fn inputs(dep_info: &Path) -> Vec<PathBuf> {
        fs::read_to_string(dep_info)
            .unwrap()
            .lines()
            .skip(1)
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| line.strip_suffix(':'))
            .map(|path| PathBuf::from(path.replace("\\ ", " ")))
            .collect()
    }

    #[test]
    fn build_script_dep_info_is_found_in_both_hashed_layouts() {
        let target_dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("readers-dep-info-layout-{}", std::process::id()));
        let build_dir = target_dir.join("release/build/serde_json-b7481ffeed50cc5e");
        let deps_dir = target_dir.join("release/deps");
        fs::create_dir_all(&build_dir).unwrap();
        fs::create_dir_all(&deps_dir).unwrap();
        let dep_info = deps_dir.join("build_script_build-b7481ffeed50cc5e.d");
        fs::write(
            &dep_info,
            "build-script-build:\n\n/registry/serde_json/build.rs:\n",
        )
        .unwrap();
        let message = artifact_message(
            "registry+https://github.com/rust-lang/crates.io-index#serde_json@1.0.0",
            "custom-build",
            false,
            build_dir.join("build-script-build"),
        );

        assert_eq!(
            dep_info_for_artifact(&message, || false).unwrap(),
            vec![dep_info.clone()]
        );
        let beside_executable = build_dir.join(dep_info.file_name().unwrap());
        fs::rename(dep_info, &beside_executable).unwrap();
        assert_eq!(
            dep_info_for_artifact(&message, || false).unwrap(),
            vec![beside_executable.clone()]
        );
        let unit_output = target_dir.join("release/build/serde_json/b7481ffeed50cc5e/out");
        fs::create_dir_all(&unit_output).unwrap();
        let unit_dep_info = unit_output.join("build_script_build-b7481ffeed50cc5e.d");
        fs::rename(beside_executable, &unit_dep_info).unwrap();
        let mut unit = message;
        unit.filenames = vec![unit_output.join("build-script-build")];
        assert_eq!(
            dep_info_for_artifact(&unit, || false).unwrap(),
            vec![unit_dep_info.clone()]
        );
        fs::remove_file(unit_dep_info).unwrap();
    }

    fn artifact_message(package_id: &str, kind: &str, fresh: bool, output: PathBuf) -> Message {
        Message {
            reason: "compiler-artifact".to_owned(),
            filenames: vec![output],
            fresh,
            package_id: package_id.to_owned(),
            out_dir: None,
            target: ArtifactTarget {
                kind: vec![kind.to_owned()],
            },
        }
    }

    #[test]
    fn only_cached_registry_build_scripts_under_the_target_can_omit_dep_info() {
        let fixture = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("readers-dep-info-cache-{}", std::process::id()));
        fs::create_dir_all(&fixture).unwrap();
        let fixture = fixture.canonicalize().unwrap();
        let root = fixture.join("repo");
        let target_dir = fixture.join("check-target");
        let registry = fixture.join("cargo-home/registry/src");
        let package = registry.join("index/serde_json-1.0.0");
        let run_dir = target_dir.join("release/build/serde_json-run");
        let runs = [run_dir.join("out")];
        for dir in [&root, &package, &runs[0]] {
            fs::create_dir_all(dir).unwrap();
        }
        let manifest = package.join("Cargo.toml");
        let repo_file = root.join("Cargo.toml");
        fs::write(&manifest, "").unwrap();
        fs::write(&repo_file, "").unwrap();
        fs::write(
            run_dir.join("output"),
            "cargo:rerun-if-changed=Cargo.toml\n",
        )
        .unwrap();
        let output = |base: &Path, package: &str| {
            let dir = base.join(format!("release/build/{package}-b7481ffeed50cc5e"));
            fs::create_dir_all(&dir).unwrap();
            let binary = dir.join("build-script-build");
            fs::write(&binary, "").unwrap();
            binary
        };
        let check = |message: &Message, manifest, runs| {
            dep_info_for_artifact(message, || {
                can_omit_dep_info(&root, &target_dir, Some(&registry), manifest, runs, message)
            })
        };
        let artifact = output(&target_dir, "serde_json");
        let registry_id = "registry+https://github.com/rust-lang/crates.io-index#serde_json@1.0.0";
        let cached_registry = artifact_message(registry_id, "custom-build", true, artifact.clone());
        assert!(check(&cached_registry, Some(&manifest), Some(&runs))
            .unwrap()
            .is_empty());
        assert!(check(&cached_registry, Some(&repo_file), Some(&runs)).is_err());
        assert!(check(&cached_registry, Some(&manifest), None).is_err());
        let non_registry_manifest = fixture.join("Cargo.toml");
        fs::write(&non_registry_manifest, "").unwrap();
        assert!(check(&cached_registry, Some(&non_registry_manifest), Some(&runs)).is_err());

        let in_repo = artifact_message(
            "path+file:///repository#in-repo@0.0.0",
            "custom-build",
            true,
            output(&target_dir, "in-repo"),
        );
        let outside_target = artifact_message(
            registry_id,
            "custom-build",
            true,
            output(&fixture.join("elsewhere"), "serde_json"),
        );
        let just_compiled = artifact_message(registry_id, "custom-build", false, artifact.clone());
        let registry_library = artifact_message(registry_id, "lib", true, artifact);
        for message in [in_repo, outside_target, just_compiled, registry_library] {
            assert!(
                check(&message, Some(&manifest), Some(&runs)).is_err(),
                "missing dep-info was accepted for {}",
                message.package_id
            );
        }
        let second_run = target_dir.join("release/build/serde_json-other-run");
        fs::create_dir_all(&second_run).unwrap();
        let runs = [runs[0].clone(), second_run.join("out")];
        assert!(check(&cached_registry, Some(&manifest), Some(&runs)).is_err());
        fs::write(
            second_run.join("output"),
            format!(" \tcargo::rerun-if-changed={}  \t\n", repo_file.display()),
        )
        .unwrap();
        assert!(check(&cached_registry, Some(&manifest), Some(&runs)).is_err());
    }

    #[test]
    fn build_script_rerun_files_are_runtime_inputs() {
        let fixture = Path::new(env!("CARGO_TARGET_TMPDIR")).join("readers-rerun-inputs");
        let package = fixture.join("crates/probe");
        let run_dir = fixture.join("target/release/build/probe-hash");
        fs::create_dir_all(package.join("src")).unwrap();
        fs::create_dir_all(&run_dir).unwrap();
        fs::write(package.join("probe-bs.txt"), "read by the build script\n").unwrap();
        fs::write(package.join("absolute.txt"), "also read\n").unwrap();
        fs::create_dir_all(run_dir.join("run")).unwrap();
        for output in ["output", "stdout", "run/stdout"].map(|name| run_dir.join(name)) {
            fs::write(
                &output,
                format!(
                    " \tcargo:rerun-if-changed=probe-bs.txt \t\n\
                     \tcargo::rerun-if-changed={}   \n\
                     cargo:rerun-if-changed=src\n\
                     cargo:rerun-if-env-changed=IGNORED\n",
                    package.join("absolute.txt").display()
                ),
            )
            .unwrap();
            assert_eq!(
                rerun_inputs(&run_dir.join("out"), &package),
                ["probe-bs.txt", "absolute.txt"]
                    .map(|name| package.join(name).canonicalize().unwrap())
            );
            fs::remove_file(output).unwrap();
        }
    }

    #[test]
    fn external_build_script_with_dep_info_can_still_watch_a_repository_file() {
        let fixture = Path::new(env!("CARGO_TARGET_TMPDIR")).join("readers-external-watch");
        let root = fixture.join("repo");
        let package = fixture.join("registry/index/probe-1.0.0");
        let target = fixture.join("target");
        let run_dir = target.join("release/build/probe-run");
        for dir in [&root, &package, &run_dir] {
            fs::create_dir_all(dir).unwrap();
        }
        let policy = root.join("policy.txt");
        let manifest = package.join("Cargo.toml");
        fs::write(&policy, "read by a dependency's build script").unwrap();
        fs::write(&manifest, "").unwrap();
        fs::write(
            run_dir.join("output"),
            format!("cargo:rerun-if-changed={}\n", policy.display()),
        )
        .unwrap();
        let artifact = run_dir.join("build-script-build");
        let dep_info = artifact.with_extension("d");
        fs::write(&dep_info, "").unwrap();
        let id = "registry+https://github.com/rust-lang/crates.io-index#probe@1.0.0";
        let artifact = artifact_message(id, "custom-build", true, artifact);
        let run = Message {
            reason: "build-script-executed".to_owned(),
            out_dir: Some(run_dir.join("out")),
            ..artifact_message(id, "custom-build", true, PathBuf::new())
        };
        let root = root.canonicalize().unwrap();
        let target = target.canonicalize().unwrap();
        let release = collect_release_inputs(
            &root,
            &target,
            None,
            &BTreeMap::from([(id.to_owned(), manifest)]),
            [artifact, run],
        );
        assert_eq!(release.dep_info, vec![dep_info]);
        assert_eq!(
            release
                .build_script
                .iter()
                .filter_map(|path| resolved_repository_input(&root, &target, path))
                .collect::<Vec<_>>(),
            vec![PathBuf::from("policy.txt")]
        );
    }

    #[test]
    fn missing_watches_still_require_repository_binding() {
        let fixture = Path::new(env!("CARGO_TARGET_TMPDIR")).join("readers-optional-watch");
        let repo = fixture.join("repo");
        let external = fixture.join("registry/probe");
        let target = fixture.join("target");
        let run_dir = target.join("build/probe-run");
        for dir in [&repo, &external, &run_dir] {
            fs::create_dir_all(dir).unwrap();
        }
        let manifest = external.join("Cargo.toml");
        fs::write(&manifest, "").unwrap();
        let mut stdout = format!(
            "cargo:rerun-if-changed=optional/missing.txt\n\
             cargo::rerun-if-changed={}/unbound/missing.txt\n",
            repo.display()
        )
        .into_bytes();
        stdout.extend_from_slice(b"cargo:rerun-if-changed=\xff\n");
        fs::write(run_dir.join("stdout"), stdout).unwrap();
        let id = "registry+https://github.com/rust-lang/crates.io-index#probe@1.0.0";
        let run = Message {
            reason: "build-script-executed".to_owned(),
            out_dir: Some(run_dir.join("out")),
            ..artifact_message(id, "custom-build", true, PathBuf::new())
        };
        let root = repo.canonicalize().unwrap();
        let target = target.canonicalize().unwrap();
        let release = collect_release_inputs(
            &root,
            &target,
            None,
            &BTreeMap::from([(id.to_owned(), manifest)]),
            [run],
        );
        let inputs = release
            .build_script
            .iter()
            .filter_map(|path| resolved_repository_input(&root, &target, path))
            .collect::<Vec<_>>();
        assert_eq!(inputs, [PathBuf::from("unbound/missing.txt")]);
        assert!(!covered(&inputs[0]));
    }

    fn repository_input(root: &Path, target_dir: &Path, input: &Path) -> Option<PathBuf> {
        // Cargo passes workspace sources to rustc relative to the workspace
        // root. Build-script inputs have already been resolved to their package.
        let input = root
            .join(input)
            .canonicalize()
            .unwrap_or_else(|error| panic!("{}: {error}", input.display()));
        resolved_repository_input(root, target_dir, &input)
    }

    fn resolved_repository_input(root: &Path, target_dir: &Path, input: &Path) -> Option<PathBuf> {
        // Build-script output generated under the target directory is derived
        // from the compiler and runtime inputs checked here.
        if input.starts_with(target_dir) {
            return None;
        }
        input.strip_prefix(root).ok().map(Path::to_owned)
    }

    fn covered(input: &Path) -> bool {
        let bound = readers_review_paths::reviewed_paths().any(|path| input.starts_with(path))
            || input.parent() == Some(Path::new(""))
                && input
                    .to_str()
                    .is_some_and(|name| name.starts_with(readers_review_paths::TOOLCHAIN_PREFIX));
        let excluded = readers_review_paths::EXCLUDED
            .iter()
            .any(|(path, _)| input.starts_with(path));
        let declared = readers_review_paths::NON_READER_INPUTS
            .iter()
            .any(|(path, _)| input == Path::new(path));
        (bound && !excluded) || declared
    }

    #[test]
    fn every_release_compile_input_in_the_repository_is_bound() {
        const FDA_OPEN_HOOK: &str = "crates/cerebellum-macos/src/ability_store/fda/checked_open.rs";
        let root = workspace_root();
        let target_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("readers-dep-info");
        fs::create_dir_all(&target_dir).unwrap();
        let target_dir = target_dir.canonicalize().unwrap();
        let mut repository_inputs = BTreeSet::new();
        for (package, binary) in RELEASE_BINARIES {
            let release = release_dep_info(
                &root,
                target_dir.to_str().unwrap(),
                package,
                binary,
                darwin_target(),
            );
            for input in release.build_script {
                if let Some(input) = resolved_repository_input(&root, &target_dir, &input) {
                    // Provenance watches Git's HEAD and index for freshness;
                    // Git metadata is not source content bound by the review.
                    if !input.starts_with(".git") {
                        repository_inputs.insert(input);
                    }
                }
            }
            let mut compiles_fda_open_hook = false;
            for file in release.dep_info {
                for input in inputs(&file) {
                    if let Some(input) = repository_input(&root, &target_dir, &input) {
                        compiles_fda_open_hook |= input == Path::new(FDA_OPEN_HOOK);
                        repository_inputs.insert(input);
                    }
                }
            }
            assert_eq!(
                compiles_fda_open_hook,
                *package == "cerebellum-ability-fda",
                "the SQLite syscall hook must only compile into the FDA helper ({package})"
            );
        }
        for known in [
            "crates/cerebellum-ability-fda/src/main.rs",
            "crates/cerebellum/src/lib.rs",
            "engram-catalog.json",
            // These are named by the helpers' build scripts, not by rustc's
            // dep-info: the build scripts pass the plists to the macOS linker.
            "crates/cerebellum-ability-fda/Info.plist",
            "crates/cerebellum-ability-pim/Info.plist",
        ] {
            assert!(
                repository_inputs.contains(Path::new(known)),
                "the compiler and build-script input inventory did not list {known}"
            );
        }
        let unbound: Vec<_> = repository_inputs
            .iter()
            .filter(|input| !covered(input))
            .collect();
        let stale: Vec<_> = readers_review_paths::NON_READER_INPUTS
            .iter()
            .map(|(path, _)| path)
            .filter(|path| !repository_inputs.contains(Path::new(path)))
            .collect();
        assert!(
            unbound.is_empty() && stale.is_empty(),
            "bind or declare these release compile inputs: {unbound:?}; \
             declared non-reader inputs that are no longer compiled: {stale:?}"
        );
    }
}
