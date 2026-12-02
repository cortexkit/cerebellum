use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::{fs::MetadataExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cerebellum_linux::desktop_entry::{read_system_helper, SystemHelperReading};
use cerebellum_linux::identity::IdentityReader;
use cerebellum_linux::session::Environment;

use crate::platform::synthetic::SyntheticKeyModifiers;

#[derive(Clone, Default)]
pub struct Shortcuts(Option<Vec<Binding>>);

#[derive(Clone, PartialEq, Eq)]
struct Binding {
    key: u32,
    modifiers: SyntheticKeyModifiers,
    reason: &'static str,
}

impl Shortcuts {
    #[cfg(test)]
    pub(super) fn with_no_bindings() -> Self {
        Self(Some(Vec::new()))
    }

    pub fn readable(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn blocked(
        &self,
        key: u32,
        modifiers: SyntheticKeyModifiers,
    ) -> Option<&'static str> {
        self.0
            .as_ref()?
            .iter()
            .find(|binding| binding.key == fold(key) && binding.modifiers == modifiers)
            .map(|binding| binding.reason)
    }
}

pub fn read_shortcuts(environment: &Environment, identity: Option<&IdentityReader>) -> Shortcuts {
    let desktop = environment
        .get("XDG_CURRENT_DESKTOP")
        .map(String::as_str)
        .unwrap_or("");
    let names = desktop.split(':');
    let gnome = names.clone().any(|s| s.eq_ignore_ascii_case("GNOME"));
    let kde = names.clone().any(|s| s.eq_ignore_ascii_case("KDE"));
    Shortcuts(match (gnome, kde) {
        (true, false) => identity.and_then(|reader| read_gnome(environment, reader)),
        (false, true) => read_kde(environment),
        _ => None,
    })
}

fn read_gnome(environment: &Environment, identity: &IdentityReader) -> Option<Vec<Binding>> {
    const PROGRAM: &str = "/usr/bin/gsettings";
    let helper = read_system_helper(identity, Path::new(PROGRAM)).ok()?;
    if !gsettings_readings_match(&helper) {
        return None;
    }
    let bus = environment.get("DBUS_SESSION_BUS_ADDRESS")?;
    let mut bindings = Vec::new();
    for (property, reason) in [("screensaver", super::LOCK_REASON), ("logout", "logout")] {
        // No shell, no caller-supplied program or arguments, no autolaunch bus.
        let mut command = pinned_gsettings(&helper.file);
        command
            .env_clear()
            .env("LC_ALL", "C")
            .env("DBUS_SESSION_BUS_ADDRESS", bus);
        for name in ["HOME", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR"] {
            if let Some(value) = environment.get(name) {
                command.env(name, value);
            }
        }
        let mut child = command
            .args([
                "get",
                "org.gnome.settings-daemon.plugins.media-keys",
                property,
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        let end = Instant::now() + Duration::from_millis(200);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(2)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        };
        if !status.success() {
            return None;
        }
        let mut text = String::new();
        child
            .stdout
            .take()?
            .take(4097)
            .read_to_string(&mut text)
            .ok()?;
        if text.len() > 4096 {
            return None;
        }
        parse_gnome(&text, reason, &mut bindings)?;
    }
    Some(bindings)
}

fn gsettings_readings_match(reading: &SystemHelperReading) -> bool {
    let before = &reading.before;
    let after = &reading.after;
    reading
        .resolved_path
        .file_name()
        .is_some_and(|name| name == "gsettings")
        && !reading.resolved_path.starts_with("/snap")
        && before.mode() & 0o111 != 0
        && reading.magic == *b"\x7fELF"
        && matches!(&reading.package, Ok(Some(package)) if package.expected_checksum == package.observed_checksum
            && package.subject.split_once(':').is_some_and(|(kind, name)|
                matches!(kind, "dpkg" | "rpm") && !name.eq_ignore_ascii_case("alfonso")))
        && (
            before.dev(),
            before.ino(),
            before.size(),
            before.mtime(),
            before.mtime_nsec(),
            before.ctime(),
            before.ctime_nsec(),
        ) == (
            after.dev(),
            after.ino(),
            after.size(),
            after.mtime(),
            after.mtime_nsec(),
            after.ctime(),
            after.ctime_nsec(),
        )
}

fn pinned_gsettings(file: &File) -> Command {
    // The kernel resolves the held descriptor before closing close-on-exec descriptors.
    let mut command = Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()));
    command.arg0("gsettings");
    command
}

fn parse_gnome(text: &str, reason: &'static str, out: &mut Vec<Binding>) -> Option<()> {
    let text = text.trim();
    let array = text
        .strip_prefix("@as ")
        .unwrap_or(text)
        .strip_prefix('[')?
        .strip_suffix(']')?;
    if array.trim().is_empty() {
        return Some(());
    }
    for item in array.split(',').map(str::trim) {
        let accelerator = item.strip_prefix('\'')?.strip_suffix('\'')?;
        if accelerator.is_empty() || accelerator.eq_ignore_ascii_case("disabled") {
            continue;
        }
        let mut modifiers = SyntheticKeyModifiers::NONE;
        let mut key = accelerator;
        while let Some(rest) = key.strip_prefix('<') {
            let (modifier, rest) = rest.split_once('>')?;
            apply_modifier(&mut modifiers, modifier)?;
            key = rest;
        }
        out.push(Binding {
            key: parse_key(key)?,
            modifiers,
            reason,
        });
    }
    Some(())
}

fn read_kde(environment: &Environment) -> Option<Vec<Binding>> {
    let directory = match environment.get("XDG_CONFIG_HOME") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => Path::new(environment.get("HOME")?).join(".config"),
    };
    if !directory.is_absolute() {
        return None;
    }
    let mut text = String::new();
    match cerebellum_linux::x11::Connection::open_shortcut_config(
        &directory.join("kglobalshortcutsrc"),
    ) {
        Ok(file) => {
            file.take(256 * 1024 + 1).read_to_string(&mut text).ok()?;
            if text.len() > 256 * 1024 {
                return None;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    parse_kde(&text)
}

fn parse_kde(text: &str) -> Option<Vec<Binding>> {
    let mut in_group = false;
    let mut rows = std::collections::HashMap::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_group = line == "[ksmserver]";
        } else if in_group && !line.starts_with('#') && !line.is_empty() {
            let (name, value) = line.split_once('=')?;
            if rows.insert(name.trim(), value).is_some() {
                return None;
            }
        }
    }
    let mut result = Vec::new();
    for (name, default, reason) in [
        ("Lock Session", "Meta+L\tCtrl+Alt+L", super::LOCK_REASON),
        ("Log Out", "Ctrl+Alt+Delete", "logout"),
        ("Log Out Without Confirmation", "none", "logout"),
        ("Halt Without Confirmation", "none", "logout"),
        ("Reboot Without Confirmation", "none", "logout"),
    ] {
        if rows.keys().any(|key| {
            key.starts_with(name)
                && key
                    .strip_prefix(name)
                    .is_some_and(|tail| tail.starts_with('['))
        }) {
            return None;
        }
        let configured = rows
            .get(name)
            .map(|row| row.split_once(',').map(|(active, _)| active))
            .unwrap_or(Some(default))?;
        for part in configured.split(['\t']).flat_map(|item| item.split("\\t")) {
            if part.eq_ignore_ascii_case("none") || part.is_empty() {
                continue;
            }
            let mut modifiers = SyntheticKeyModifiers::NONE;
            let fields: Vec<_> = part.split('+').collect();
            let (key, mods) = fields.split_last()?;
            for modifier in mods {
                apply_modifier(&mut modifiers, modifier)?;
            }
            result.push(Binding {
                key: parse_key(key)?,
                modifiers,
                reason,
            });
        }
    }
    Some(result)
}

fn apply_modifier(modifiers: &mut SyntheticKeyModifiers, name: &str) -> Option<()> {
    match name.to_ascii_lowercase().as_str() {
        "super" | "meta" | "hyper" | "mod4" => modifiers.command = true,
        "shift" => modifiers.shift = true,
        "control" | "ctrl" | "primary" => modifiers.control = true,
        "alt" | "mod1" => modifiers.option = true,
        _ => return None,
    }
    Some(())
}

fn fold(key: u32) -> u32 {
    if (0x41..=0x5a).contains(&key) {
        key + 0x20
    } else {
        key
    }
}

fn parse_key(key: &str) -> Option<u32> {
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        let code = c as u32;
        return Some(if code <= 0xff {
            fold(code)
        } else {
            0x0100_0000 | code
        });
    }
    let key = key.to_ascii_lowercase();
    if let Some(n) = key
        .strip_prefix('f')
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| (1..=35).contains(n))
    {
        return Some(0xffbd + n);
    }
    Some(match key.as_str() {
        "delete" | "del" => 0xffff,
        "return" | "enter" => 0xff0d,
        "escape" | "esc" => 0xff1b,
        "tab" => 0xff09,
        "backspace" => 0xff08,
        "space" => 0x20,
        "pause" => 0xff13,
        "print" => 0xff61,
        "xf86screensaver" | "screensaver" => 0x1008ff2d,
        "xf86poweroff" | "poweroff" => 0x1008ff21,
        "xf86logoff" | "logoff" => 0x1008ff61,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gsettings_policy_requires_the_expected_native_packaged_helper() {
        use cerebellum_linux::desktop_entry::PackageReading;
        use cerebellum_linux::identity::Refusal;
        let package = |subject: &str, observed_checksum: &str| {
            Ok(Some(PackageReading {
                subject: subject.into(),
                expected_checksum: "recorded".into(),
                observed_checksum: observed_checksum.into(),
            }))
        };
        let sample = || {
            let file = File::open("/usr/bin/true").unwrap();
            SystemHelperReading {
                before: file.metadata().unwrap(),
                after: file.metadata().unwrap(),
                file,
                resolved_path: PathBuf::from("/usr/bin/gsettings"),
                magic: *b"\x7fELF",
                package: package("dpkg:libglib2.0-bin", "recorded"),
            }
        };
        assert!(gsettings_readings_match(&sample()));
        for reading in [
            SystemHelperReading {
                resolved_path: "/usr/bin/alias".into(),
                ..sample()
            },
            SystemHelperReading {
                resolved_path: "/snap/foo/1/gsettings".into(),
                ..sample()
            },
            SystemHelperReading {
                magic: *b"#!sh",
                ..sample()
            },
            SystemHelperReading {
                before: std::fs::metadata("/proc/self/status").unwrap(),
                ..sample()
            },
            SystemHelperReading {
                package: Ok(None),
                ..sample()
            },
            SystemHelperReading {
                package: package("sha256:fixture", "recorded"),
                ..sample()
            },
            SystemHelperReading {
                package: package("rpm:alfonso", "recorded"),
                ..sample()
            },
            SystemHelperReading {
                package: package("dpkg:libglib2.0-bin", "mismatch"),
                ..sample()
            },
            SystemHelperReading {
                package: Err(Refusal::PackageChecksumUnavailable),
                ..sample()
            },
            SystemHelperReading {
                after: std::fs::metadata("/usr/bin/false").unwrap(),
                ..sample()
            },
        ] {
            assert!(!gsettings_readings_match(&reading));
        }
    }

    #[test]
    fn gsettings_command_runs_the_pinned_elf_after_path_replacement() {
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = Path::new("/tmp").join(format!("ck-gsettings-pin-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let scratch = Scratch(dir);
        let path = scratch.0.join("gsettings");
        let replacement = scratch.0.join("next");
        std::fs::copy("/usr/bin/true", &path).unwrap();
        let pinned = File::open(&path).unwrap();
        std::fs::copy("/usr/bin/false", &replacement).unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert!(!Command::new(path).status().unwrap().success());
        assert!(pinned_gsettings(&pinned).status().unwrap().success());
    }

    #[test]
    fn both_desktop_formats_resolve_the_same_rebound_floor() {
        let mut gnome = Vec::new();
        parse_gnome(
            "['<Control><Shift>a']",
            crate::platform::linux::input::keyboard::LOCK_REASON,
            &mut gnome,
        )
        .unwrap();
        let kde = parse_kde("[ksmserver]\nLock Session=Ctrl+Shift+A,Meta+L,Lock Session").unwrap();
        let held = SyntheticKeyModifiers {
            control: true,
            shift: true,
            ..SyntheticKeyModifiers::NONE
        };
        for bindings in [gnome, kde] {
            assert_eq!(
                Shortcuts(Some(bindings)).blocked(u32::from(b'A'), held),
                Some(crate::platform::linux::input::keyboard::LOCK_REASON)
            );
        }
    }

    #[test]
    fn unreadable_accelerator_is_not_a_readable_empty_store() {
        assert!(parse_kde("[ksmserver]\nLock Session=Ctrl+MadeUp,Meta+L,Lock Session").is_none());
        let mut result = Vec::new();
        assert!(parse_gnome(
            "['<made-up>x']",
            crate::platform::linux::input::keyboard::LOCK_REASON,
            &mut result
        )
        .is_none());
    }
}
