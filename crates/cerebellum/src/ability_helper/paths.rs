//! Where the installed helper executables live and what they are called.
//! Kept apart from the session code so the standalone signing test binary can
//! compile the macOS launcher against these same functions.

use crate::ability_source::UnitKind;

#[cfg(any(target_os = "macos", test))]
pub(super) fn executable_directory(executable: &std::path::Path) -> Option<std::path::PathBuf> {
    executable
        .parent()
        .filter(|directory| directory.is_absolute())
        .map(std::path::Path::to_path_buf)
}

pub(super) fn helper_identifier(kind: UnitKind) -> &'static str {
    match kind {
        UnitKind::Pim => "ck-cerebellum-pim",
        UnitKind::Fda => "ck-cerebellum-fda",
        _ => unreachable!("in-process sources have no helper"),
    }
}
