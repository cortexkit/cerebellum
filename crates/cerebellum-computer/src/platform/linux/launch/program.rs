use std::ffi::OsStr;
use std::path::{Component, Path};

use cerebellum_linux::desktop_entry::{
    ExecArguments, LaunchRefusal, PackageReading, Program, ProgramReader,
};
use cerebellum_linux::identity::{
    basename_kind, BasenameKind,
    Refusal::{AppIdentityUnproven, ImageReplacedSinceLaunch, OperatorAppBlocked},
};

/// Read only as far as needed to establish one launchable program. In particular,
/// a rejected path or non-ELF file must not trigger a system package query.
pub fn program_from_readings(
    reader: ProgramReader<'_>,
    arguments: &ExecArguments,
) -> Result<Program, LaunchRefusal> {
    use LaunchRefusal::Unsupported;

    let path = reader.path();
    if path.starts_with("/snap") || path.components().any(|part| part == Component::ParentDir) {
        return Err(Unsupported);
    }
    let path_reading = reader.program_at().map_err(|_| Unsupported)?;
    check_program_path(path, &path_reading.resolved_path, arguments)?;
    let mut file = path_reading.read_file().map_err(|_| Unsupported)?;
    if file.mode & 0o111 == 0 || file.read_magic().map_err(|_| Unsupported)? != *b"\x7fELF" {
        return Err(Unsupported);
    }
    let subject = package_subject(file.read_package()?)?;
    if file.image().map_err(|_| ImageReplacedSinceLaunch)? != file.before {
        return Err(ImageReplacedSinceLaunch.into());
    }
    Ok(file.into_program(subject))
}

fn package_subject(package: Option<PackageReading>) -> Result<String, LaunchRefusal> {
    let subject = package
        .filter(|reading| reading.expected_checksum == reading.observed_checksum)
        .map(|reading| reading.subject)
        .ok_or(LaunchRefusal::Unsupported)?;
    if subject
        .split_once(':')
        .is_some_and(|(_, name)| name.eq_ignore_ascii_case("alfonso"))
    {
        return Err(OperatorAppBlocked.into());
    }
    Ok(subject)
}

fn launch_wrapper(name: &str) -> bool {
    // The grant belongs to the executable's package, not the application
    // named in the desktop entry. A shared launcher cannot identify that app.
    name.starts_with("kioclient")
        || matches!(
            name,
            "env"
                | "busybox"
                | "fish"
                | "ksh"
                | "csh"
                | "tcsh"
                | "ash"
                | "pkexec"
                | "sudo"
                | "su"
                | "doas"
                | "systemd-run"
                | "flatpak"
                | "snap"
                | "gio"
                | "gtk-launch"
                | "xdg-open"
                | "setsid"
                | "nohup"
                | "nice"
                | "ionice"
                | "chrt"
                | "taskset"
                | "timeout"
                | "stdbuf"
                | "firejail"
        )
}

fn terminal_window_flags(name: &str) -> Option<&'static [&'static str]> {
    // A terminal that runs a supplied command no longer identifies the approved app.
    Some(match name {
        "gnome-terminal" | "gnome-terminal.real" | "xfce4-terminal" | "mate-terminal" => {
            &["--window", "--tab"]
        }
        "ptyxis" => &["--new-window", "--tab"],
        "konsole" => &["--new-tab"],
        "kgx"
        | "lxterminal"
        | "qterminal"
        | "tilix"
        | "terminator"
        | "xterm"
        | "uxterm"
        | "urxvt"
        | "rxvt"
        | "kitty"
        | "alacritty"
        | "wezterm"
        | "foot"
        | "st"
        | "x-terminal-emulator" => &[],
        _ => return None,
    })
}

fn check_program_path(
    path: &Path,
    actual: &Path,
    arguments: &ExecArguments,
) -> Result<(), LaunchRefusal> {
    for path in [path, actual] {
        if path.starts_with("/snap")
            || path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(launch_wrapper)
        {
            return Err(LaunchRefusal::Unsupported);
        }
        match basename_kind(path) {
            BasenameKind::MissingOrNonUtf8 | BasenameKind::NamespaceHelper => {
                return Err(AppIdentityUnproven.into());
            }
            BasenameKind::DesktopOrOperator => return Err(OperatorAppBlocked.into()),
            BasenameKind::Interpreter => return Err(LaunchRefusal::Unsupported),
            BasenameKind::Other => {}
        }
    }
    let terminal_flags = |path: &Path| {
        path.file_name()
            .and_then(OsStr::to_str)
            .and_then(terminal_window_flags)
    };
    // The safe window flags depend on the resolved executable, not the alias used to reach it.
    let flags = terminal_flags(actual).or_else(|| terminal_flags(path).map(|_| &[][..]));
    if flags.is_some_and(|flags| {
        arguments.has_field_codes
            || arguments
                .argv
                .iter()
                .any(|arg| !flags.iter().any(|flag| arg == OsStr::new(flag)))
    }) {
        return Err(LaunchRefusal::Unsupported);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_identity_requires_a_matching_checksum_and_is_not_the_operator() {
        let package = |subject: &str, observed: &str| PackageReading {
            subject: subject.into(),
            expected_checksum: "recorded".into(),
            observed_checksum: observed.into(),
        };
        assert_eq!(package_subject(None), Err(LaunchRefusal::Unsupported));
        assert_eq!(
            package_subject(Some(package("dpkg:Alfonso", "different"))),
            Err(LaunchRefusal::Unsupported),
        );
        assert_eq!(
            package_subject(Some(package("dpkg:Alfonso", "recorded"))),
            Err(OperatorAppBlocked.into()),
        );
        assert_eq!(
            package_subject(Some(package("rpm:viewer", "recorded"))),
            Ok("rpm:viewer".into()),
        );
    }

    #[test]
    fn shared_launchers_cannot_identify_the_approved_application() {
        let wrappers = [
            "pkexec",
            "sudo",
            "su",
            "doas",
            "systemd-run",
            "flatpak",
            "snap",
            "env",
            "gio",
            "gtk-launch",
            "kioclient",
            "kioclient5",
            "kioclient6",
            "xdg-open",
            "setsid",
            "nohup",
            "nice",
            "ionice",
            "chrt",
            "taskset",
            "timeout",
            "stdbuf",
            "firejail",
        ];
        let allowed: Vec<_> = wrappers
            .into_iter()
            .filter(|name| !launch_wrapper(name))
            .collect();
        assert!(allowed.is_empty(), "shared launchers allowed: {allowed:?}");
        assert!(!launch_wrapper("gio-viewer"));
    }

    #[test]
    fn terminal_exec_accepts_only_documented_window_or_tab_flags() {
        let mut unexpected = Vec::new();
        for (exec, allowed) in [
            ("gnome-terminal -- sh -c x", false),
            ("konsole -e x", false),
            ("xterm -e x", false),
            ("gnome-terminal -x x", false),
            ("gnome-terminal --command=x", false),
            ("gnome-terminal -c x", false),
            ("gnome-terminal --exec x", false),
            ("gnome-terminal x", false),
            ("gnome-terminal --window --unknown", false),
            ("gnome-terminal --window=x", false),
            ("gnome-terminal %U", false),
            ("xterm --window", false),
            ("x-terminal-emulator -e x", false),
            ("terminal-alias -- x", false),
            ("gnome-terminal", true),
            ("gnome-terminal --window --tab", true),
            ("konsole --new-tab", true),
            ("ptyxis --new-window", true),
            ("x-terminal-emulator --window", true),
            ("viewer --unknown x", true),
        ] {
            let mut words = exec.split_ascii_whitespace();
            let name = words.next().unwrap();
            let path = Path::new("/usr/bin").join(name);
            let resolved = match name {
                "x-terminal-emulator" | "terminal-alias" => Path::new("/usr/bin/gnome-terminal"),
                _ => &path,
            };
            let mut arguments = ExecArguments {
                argv: vec![],
                has_field_codes: false,
            };
            for word in words {
                if word == "%U" {
                    arguments.has_field_codes = true;
                } else {
                    arguments.argv.push(word.into());
                }
            }
            let result = check_program_path(&path, resolved, &arguments);
            let expected = if allowed {
                Ok(())
            } else {
                Err(LaunchRefusal::Unsupported)
            };
            if result != expected {
                unexpected.push((exec, result, expected));
            }
        }
        assert!(
            unexpected.is_empty(),
            "unexpected Exec checks: {unexpected:?}"
        );
    }
}
