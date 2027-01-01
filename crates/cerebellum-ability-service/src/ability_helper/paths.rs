//! Where the installed helper executables live and what they are called.
//! Kept apart from the session code so the standalone signing test binary can
//! compile the macOS launcher against these same functions.

use crate::ability_source::UnitKind;

#[cfg(any(target_os = "macos", test, ability_fixtures))]
pub(super) fn executable_directory(executable: &std::path::Path) -> Option<std::path::PathBuf> {
    executable
        .parent()
        .filter(|directory| directory.is_absolute())
        .map(std::path::Path::to_path_buf)
}

/// The folder that holds one helper's executable, found from the module's own.
///
/// A macOS release packs the module and each helper as an app of its own, so
/// that macOS lists them under readable names and keeps their permissions
/// apart. The apps lie side by side in one folder. In every other layout the
/// helpers lie beside the module. A wrong folder can't start a wrong program:
/// the launcher checks the helper's signature before it lets it run.
#[cfg(any(target_os = "macos", test, ability_fixtures))]
pub(super) fn helper_directory(
    executable: &std::path::Path,
    kind: UnitKind,
) -> Option<std::path::PathBuf> {
    let directory = executable_directory(executable)?;
    Some(match folder_of_apps(&directory) {
        Some(apps) => apps.join(helper_app(kind)).join("Contents/MacOS"),
        None => directory,
    })
}

/// The folder around `<Name>.app`, if `directory` is that app's `Contents/MacOS`.
#[cfg(any(target_os = "macos", test, ability_fixtures))]
fn folder_of_apps(directory: &std::path::Path) -> Option<&std::path::Path> {
    let app = directory
        .ends_with("Contents/MacOS")
        .then(|| directory.ancestors().nth(2))??;
    (app.extension()? == "app").then(|| app.parent())?
}

/// The release step names the app folders. These two have to be its names, or
/// a packed module finds no helper.
#[cfg(any(target_os = "macos", test, ability_fixtures))]
fn helper_app(kind: UnitKind) -> &'static str {
    match kind {
        UnitKind::Pim => "Calendars and Contacts for Fonsos.app",
        UnitKind::Fda => "Mail and Messages for Fonsos.app",
        _ => unreachable!("in-process sources have no helper"),
    }
}

/// A helper by the names it can be signed with: its own as a plain program, and
/// that of its app when a release packs it as one.
#[cfg(any(target_os = "macos", all(test, unix)))]
pub(super) fn helper_requirement(kind: UnitKind) -> String {
    let name = helper_identifier(kind);
    let app = name.trim_start_matches("ck-");
    format!("(identifier \"{name}\" or identifier \"io.cortexkit.{app}\")")
}

pub(super) fn helper_identifier(kind: UnitKind) -> &'static str {
    match kind {
        UnitKind::Pim => "ck-cerebellum-pim",
        UnitKind::Fda => "ck-cerebellum-fda",
        _ => unreachable!("in-process sources have no helper"),
    }
}

// Only a macOS release packs apps, and the sample paths are absolute on Unix only.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn a_packed_module_finds_its_helpers_in_their_own_apps() {
        let apps = Path::new("/home/ada/.local/share/cortexkit/apps/cerebellum");
        let module = apps.join("Browser and Computer Use.app/Contents/MacOS/ck-cerebellum");
        for (kind, app) in [
            (UnitKind::Pim, "Calendars and Contacts for Fonsos.app"),
            (UnitKind::Fda, "Mail and Messages for Fonsos.app"),
        ] {
            assert_eq!(
                helper_directory(&module, kind),
                Some(apps.join(app).join("Contents/MacOS"))
            );
        }
    }

    #[test]
    fn a_helper_is_known_as_a_program_and_as_an_app() {
        assert_eq!(
            helper_requirement(UnitKind::Pim),
            "(identifier \"ck-cerebellum-pim\" or identifier \"io.cortexkit.cerebellum-pim\")"
        );
        assert_eq!(
            helper_requirement(UnitKind::Fda),
            "(identifier \"ck-cerebellum-fda\" or identifier \"io.cortexkit.cerebellum-fda\")"
        );
    }

    #[test]
    fn every_other_layout_has_the_helpers_beside_the_module() {
        for folder in [
            "/home/ada/.local/share/cortexkit/bin",
            "/home/ada/Contents/MacOS",
            "/home/ada/Tools.app/MacOS",
            "/home/ada/Tools.app/Contents/MacOS/bin",
        ] {
            let folder = Path::new(folder);
            assert_eq!(
                helper_directory(&folder.join("ck-cerebellum"), UnitKind::Pim).as_deref(),
                Some(folder)
            );
        }
    }
}
