//! Coverage of the broad source trees bound by the macOS readers review key.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

#[path = "../../readers_review_paths.rs"]
mod readers_review_paths;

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
    }
    for path in [
        ".github/required-checks.txt",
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
            ("crates/cerebellum/src/browser", ""),
            ("crates/cerebellum/src/browser", "Named by the crate root."),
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
    /// build directory while rustc writes hashed output, including dep-info,
    /// in the profile's `deps` directory. The build directory and hashed output
    /// carry the same hash.
    fn hashed_build_script_dep_info(output: &Path) -> Option<PathBuf> {
        if output.file_name()?.to_str()? != "build-script-build" {
            return None;
        }
        let build_dir = output.parent()?;
        let (_, hash) = build_dir.file_name()?.to_str()?.rsplit_once('-')?;
        if hash.is_empty() || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let build_parent = build_dir.parent()?;
        if build_parent.file_name()?.to_str()? != "build" {
            return None;
        }
        Some(
            build_parent
                .parent()?
                .join("deps")
                .join(format!("build_script_build-{hash}.d")),
        )
    }

    /// A cache can restore a fresh registry build script without the dep-info
    /// Cargo did not retain. Skip only that case, and only when every reported
    /// artifact is under this check's isolated target directory. The registry
    /// source check excludes every in-repository crate; the target check avoids
    /// treating Cargo's broader `build` directory layout as an exemption.
    /// In-repository units always fail without dep-info, including build
    /// scripts that compile build-provenance.rs and release-cargo-config.rs
    /// through `#[path]`. Any registry dep-info that exists is read normally.
    fn can_omit_dep_info(target_dir: &Path, message: &Message) -> bool {
        message.fresh
            && message.package_id.starts_with("registry+")
            && message
                .target
                .kind
                .iter()
                .any(|kind| kind == "custom-build")
            && !message.filenames.is_empty()
            && message
                .filenames
                .iter()
                .all(|path| path.starts_with(target_dir))
    }

    fn dep_info_for_artifact(target_dir: &Path, message: &Message) -> Result<Vec<PathBuf>, String> {
        let mut candidates = Vec::new();
        for output in &message.filenames {
            // rustc writes <crate>-<hash>.d beside the unit's output, which
            // may carry a lib prefix. Older Cargo also leaves build-script
            // dep-info beside its un-hashed executable.
            let stem = output.file_stem().unwrap().to_str().unwrap();
            for stem in [stem, stem.strip_prefix("lib").unwrap_or(stem)] {
                candidates.push(output.with_file_name(format!("{stem}.d")));
            }
            candidates.extend(hashed_build_script_dep_info(output));
        }
        candidates.sort_unstable();
        candidates.dedup();
        let found: Vec<_> = candidates
            .into_iter()
            .filter(|candidate| candidate.is_file())
            .collect();
        if found.is_empty() && !can_omit_dep_info(target_dir, message) {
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
        // a real value checks the worktree against that commit. None changes
        // which files compile on macOS, so check with all of them unset.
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
        let mut release = ReleaseInputs::default();
        for line in String::from_utf8(output.stdout).unwrap().lines() {
            let message: Message = serde_json::from_str(line).unwrap();
            if message.reason == "build-script-executed" {
                let manifest = manifests
                    .get(&message.package_id)
                    .unwrap_or_else(|| {
                        panic!(
                            "build-script package absent from metadata: {}",
                            message.package_id
                        )
                    })
                    .canonicalize()
                    .unwrap_or_else(|error| {
                        panic!("{}: {error}", manifests[&message.package_id].display())
                    });
                if !manifest.starts_with(root) {
                    continue;
                }
                let out_dir = message
                    .out_dir
                    .as_ref()
                    .expect("in-repository build-script execution without OUT_DIR");
                let run_dir = out_dir.parent().expect("build-script OUT_DIR parent");
                let output = [
                    run_dir.join("output"),
                    run_dir.join("stdout"),
                    run_dir.join("run/output"),
                    run_dir.join("run/stdout"),
                ]
                .into_iter()
                .find(|path| path.is_file())
                .unwrap_or_else(|| panic!("no build-script output beside {}", out_dir.display()));
                release.build_script.extend(rerun_inputs(
                    &output,
                    manifest.parent().expect("package manifest parent"),
                ));
                continue;
            }
            if message.reason != "compiler-artifact" {
                continue;
            }
            release.dep_info.extend(
                dep_info_for_artifact(Path::new(target_dir), &message)
                    .unwrap_or_else(|error| panic!("{error}")),
            );
        }
        release
    }

    /// Files a build script asked Cargo to watch. Relative paths belong to the
    /// package, not the workspace. A directory is only a freshness watch and
    /// names no particular runtime file input; file entries are exact inputs.
    fn rerun_inputs(output: &Path, package_root: &Path) -> Vec<PathBuf> {
        fs::read_to_string(output)
            .unwrap_or_else(|error| panic!("{}: {error}", output.display()))
            .lines()
            .filter_map(|line| {
                line.strip_prefix("cargo:rerun-if-changed=")
                    .or_else(|| line.strip_prefix("cargo::rerun-if-changed="))
            })
            .map(|path| package_root.join(path))
            .filter(|path| {
                let kind = fs::metadata(path)
                    .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
                    .file_type();
                kind.is_file()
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
    fn build_script_dep_info_is_found_in_the_hashed_deps_layout() {
        let target_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("readers-dep-info-layout");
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
            dep_info_for_artifact(&target_dir, &message).unwrap(),
            vec![dep_info]
        );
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
        let target_dir = Path::new("/check-target");
        let output = |package: &str| {
            target_dir.join(format!(
                "release/build/{package}-b7481ffeed50cc5e/build-script-build"
            ))
        };
        let registry_id = "registry+https://github.com/rust-lang/crates.io-index#serde_json@1.0.0";
        let cached_registry =
            artifact_message(registry_id, "custom-build", true, output("serde_json"));
        assert!(dep_info_for_artifact(target_dir, &cached_registry)
            .unwrap()
            .is_empty());

        let in_repo = artifact_message(
            "path+file:///repository#in-repo@0.0.0",
            "custom-build",
            true,
            output("in-repo"),
        );
        let outside_target = artifact_message(
            registry_id,
            "custom-build",
            true,
            PathBuf::from(
                "/elsewhere/release/build/serde_json-b7481ffeed50cc5e/build-script-build",
            ),
        );
        let just_compiled =
            artifact_message(registry_id, "custom-build", false, output("serde_json"));
        let registry_library = artifact_message(registry_id, "lib", true, output("serde_json"));
        for message in [in_repo, outside_target, just_compiled, registry_library] {
            assert!(
                dep_info_for_artifact(target_dir, &message).is_err(),
                "missing dep-info was accepted for {}",
                message.package_id
            );
        }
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
        let output = run_dir.join("output");
        fs::write(
            &output,
            format!(
                "cargo:rerun-if-changed=probe-bs.txt\n\
                 cargo::rerun-if-changed={}\n\
                 cargo:rerun-if-changed=src\n\
                 cargo:rerun-if-env-changed=IGNORED\n",
                package.join("absolute.txt").display()
            ),
        )
        .unwrap();

        assert_eq!(
            rerun_inputs(&output, &package),
            vec![package.join("probe-bs.txt"), package.join("absolute.txt")]
        );
    }

    fn repository_input(root: &Path, target_dir: &Path, input: &Path) -> Option<PathBuf> {
        // Cargo passes workspace sources to rustc relative to the workspace
        // root. Build-script inputs have already been resolved to their package.
        let input = root
            .join(input)
            .canonicalize()
            .unwrap_or_else(|error| panic!("{}: {error}", input.display()));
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
                if let Some(input) = repository_input(&root, &target_dir, &input) {
                    repository_inputs.insert(input);
                }
            }
            for file in release.dep_info {
                for input in inputs(&file) {
                    if let Some(input) = repository_input(&root, &target_dir, &input) {
                        repository_inputs.insert(input);
                    }
                }
            }
        }
        for known in [
            "crates/cerebellum-ability-fda/src/main.rs",
            "crates/cerebellum/src/lib.rs",
            "engram-catalog.json",
        ] {
            assert!(
                repository_inputs.contains(Path::new(known)),
                "the dependency files did not list {known}; is the reading broken?"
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
