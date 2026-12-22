//! Runs a small program beside planted system DLLs and a planted manifest, and
//! reports what Windows loaded. The planted DLLs are unmodified copies of the
//! machine's own System32 files, so loading one is harmless; only its path
//! shows where Windows found it.
#![cfg(all(windows, feature = "spawn-test-fixtures"))]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const PROTECTED: &str = env!("CARGO_BIN_EXE_ckdev-dll-search-protected");
const UNPROTECTED: &str = env!("CARGO_BIN_EXE_ckdev-dll-search-unprotected");

// Switches the process to the UTF-8 code page, which no Windows locale uses by
// default on the machines these tests run on.
const PLANTED_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>
    </windowsSettings>
  </application>
</assembly>
"#;
const UTF8_CODE_PAGE: &str = "65001";

struct Folder {
    path: PathBuf,
    program: PathBuf,
}

struct Report {
    code_page: String,
    components: Vec<String>,
    modules: Vec<PathBuf>,
}

impl Folder {
    fn with(program: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = PathBuf::from(r"C:\tmp").join(format!(
            "cerebellum-dll-search-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        let folder = Self {
            program: path.join("program.exe"),
            path,
        };
        fs::copy(program, &folder.program).unwrap();
        folder
    }

    fn plant(&self, dll: &str) {
        let system = cerebellum_windows::system_windows_directory()
            .unwrap()
            .join("System32");
        fs::copy(system.join(dll), self.path.join(dll)).unwrap();
    }

    fn plant_manifest(&self) {
        fs::write(self.path.join("program.exe.manifest"), PLANTED_MANIFEST).unwrap();
    }

    fn run(&self, args: &[&str]) -> Report {
        let mut command = Command::new(&self.program);
        command.args(args).current_dir(&self.path);
        let output = cerebellum_windows::spawn::capture_command(&mut command).unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}\n{text}{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        println!("{} {args:?}:\n{text}", self.program.display());
        let values = |key: &str| {
            text.lines()
                .filter_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let report = Report {
            code_page: values("code-page").concat(),
            components: values("component"),
            modules: values("module").into_iter().map(PathBuf::from).collect(),
        };
        assert!(report.modules.len() > 1 && !report.code_page.is_empty());
        report
    }

    /// The names of the DLLs that the reported process loaded from this folder.
    fn loaded_from_here(&self, report: &Report) -> BTreeSet<String> {
        report
            .modules
            .iter()
            .filter(|module| {
                module.parent().and_then(Path::file_name) == self.path.file_name()
                    && module.file_name() != self.program.file_name()
            })
            .map(|module| lowercase_name(module))
            .collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn lowercase_name(path: &Path) -> String {
    path.file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_ascii_lowercase()
}

#[test]
fn only_the_unprotected_program_loads_a_planted_import() {
    let control = Folder::with(UNPROTECTED);
    control.plant("version.dll");
    let report = control.run(&[]);
    assert_eq!(
        control.loaded_from_here(&report),
        BTreeSet::from(["version.dll".to_owned()]),
        "the planted DLL must work, or the protected run below proves nothing"
    );

    let protected = Folder::with(PROTECTED);
    protected.plant("version.dll");
    let report = protected.run(&[]);
    assert_eq!(protected.loaded_from_here(&report), BTreeSet::new());
}

#[test]
fn only_the_unprotected_program_uses_a_planted_manifest() {
    let control = Folder::with(UNPROTECTED);
    let default = control.run(&[]).code_page;
    assert_ne!(default, UTF8_CODE_PAGE, "this machine cannot show a change");
    // A new folder, because Windows can remember that a program had no manifest.
    let control = Folder::with(UNPROTECTED);
    control.plant_manifest();
    assert_eq!(
        control.run(&[]).code_page,
        UTF8_CODE_PAGE,
        "the planted manifest must work, or the protected run below proves nothing"
    );

    let protected = Folder::with(PROTECTED);
    protected.plant_manifest();
    assert_eq!(protected.run(&[]).code_page, default);
}

#[test]
fn a_dll_loaded_by_name_comes_from_the_folder_only_without_the_startup_call() {
    let folder = Folder::with(PROTECTED);
    folder.plant("dbghelp.dll");
    let report = folder.run(&["load-dbghelp"]);
    assert!(
        folder.loaded_from_here(&report).contains("dbghelp.dll"),
        "the link options do not cover a DLL loaded by name at run time"
    );

    let report = folder.run(&["restrict", "load-dbghelp"]);
    assert_eq!(folder.loaded_from_here(&report), BTreeSet::new());
    assert!(report
        .modules
        .iter()
        .any(|module| lowercase_name(module) == "dbghelp.dll"));
}

/// The released programs use UI Automation, Windows Runtime, imaging, shell
/// and Direct3D components. Each must start as well with the startup call as
/// without it, and none may bring in a planted copy of a DLL it depends on.
#[test]
fn components_still_start_and_load_nothing_planted() {
    let folder = Folder::with(PROTECTED);
    let before = folder.run(&["load-dbghelp", "components"]);
    let after = folder.run(&["restrict", "load-dbghelp", "components"]);
    assert_eq!(after.components, before.components);
    for name in ["ui-automation", "imaging", "shell-link"] {
        assert!(
            after.components.contains(&format!("{name} 0x00000000")),
            "{name}: {:?}",
            after.components
        );
    }

    let system: BTreeSet<_> = after
        .modules
        .iter()
        .filter(|module| {
            module
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|parent| parent.eq_ignore_ascii_case("System32"))
        })
        .map(|module| lowercase_name(module))
        .collect();
    for dll in [
        "bcrypt.dll",
        "bcryptprimitives.dll",
        "credui.dll",
        "crypt32.dll",
        "dbghelp.dll",
        "dwmapi.dll",
        "dxgi.dll",
        "msasn1.dll",
        "version.dll",
        "wintrust.dll",
        "wtsapi32.dll",
    ] {
        assert!(system.contains(dll), "{dll} is not covered: {system:?}");
    }
    let folder = Folder::with(PROTECTED);
    for dll in &system {
        folder.plant(dll);
    }
    folder.plant_manifest();
    let planted = folder.run(&["restrict", "load-dbghelp", "components"]);
    assert_eq!(folder.loaded_from_here(&planted), BTreeSet::new());
    assert_eq!(planted.components, before.components);
}
