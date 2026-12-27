//! Which apps are terminals.
//!
//! Whoever types into a terminal runs commands as the person, outside the
//! sandbox and the questions that a Fonso's own commands go through. So a
//! lasting yes never covers one, and its card says what it allows.
//!
//! An app is recognised by what identifies it for its approval, never by the
//! name it shows, because an app chooses that name itself. An app that isn't
//! listed counts as an ordinary one. Every entry was read from the app's own
//! files, its published manifest or its package index.

use super::AppCode;
use crate::consent_card::{Fonso, Phrase};
use cerebellum_ability::label::clean_app_name;
use cerebellum_computer::platform::windows_principal::Principal;

/// The operating systems whose apps are identified in different ways.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum System {
    MacOs,
    Windows,
    Linux,
}

impl System {
    const CURRENT: Self = if cfg!(target_os = "macos") {
        Self::MacOs
    } else if cfg!(windows) {
        Self::Windows
    } else {
        Self::Linux
    };
}

/// Bundle identifiers.
const MACOS: &[&[&str]] = &[
    // Apple Terminal
    &["com.apple.Terminal"],
    // iTerm2; its beta and nightly builds have the same identifier
    &["com.googlecode.iterm2"],
    // Ghostty
    &["com.mitchellh.ghostty", "com.mitchellh.ghostty.debug"],
    // kitty
    &["net.kovidgoyal.kitty", "net.kovidgoyal.kitty-quick-access"],
    // Alacritty; the second one is that of versions before 0.11
    &["org.alacritty", "io.alacritty"],
    // WezTerm
    &["com.github.wez.wezterm"],
    // Warp
    &[
        "dev.warp.Warp-Stable",
        "dev.warp.Warp-Preview",
        "dev.warp.Warp-Dev",
        "dev.warp.Warp-Local",
        "dev.warp.WarpOss",
    ],
    // Hyper
    &["co.zeit.hyper"],
    // Tabby
    &["org.tabby"],
    // Rio
    &["com.raphaelamorim.rio"],
    // Wave
    &["dev.commandline.waveterm"],
    // cmux
    &[
        "com.cmuxterm.app",
        "com.cmuxterm.app.nightly",
        "com.cmuxterm.app.rc",
        "com.cmuxterm.app.debug",
    ],
    // Termius, from the App Store and from its own site
    &[
        "com.termius.mac",
        "com.termius-dmg.mac",
        "com.termius-beta.mac",
    ],
    // Prompt
    &["com.panic.prompt.3"],
    // SecureCRT
    &["com.vandyke.SecureCRT"],
];

struct WindowsTerminal {
    /// The name that starts a package's family name.
    packages: &'static [&'static str],
    /// Original file names, or for a program that records none the name of its
    /// file. Without `.exe`, which some programs leave out of the original one.
    programs: &'static [&'static str],
}

const WINDOWS: &[WindowsTerminal] = &[
    // Windows Terminal
    WindowsTerminal {
        packages: &[
            "Microsoft.WindowsTerminal",
            "Microsoft.WindowsTerminalPreview",
            "Microsoft.WindowsTerminalCanary",
            "WindowsTerminalDev",
        ],
        programs: &["WindowsTerminal", "wt", "OpenConsole"],
    },
    // Alacritty
    WindowsTerminal {
        packages: &[],
        programs: &["alacritty"],
    },
    // WezTerm
    WindowsTerminal {
        packages: &[],
        programs: &["wezterm-gui", "wezterm"],
    },
    // Warp
    WindowsTerminal {
        packages: &[],
        programs: &["warp", "warp-oss"],
    },
    // Hyper
    WindowsTerminal {
        packages: &[],
        programs: &["Hyper"],
    },
    // Tabby
    WindowsTerminal {
        packages: &[],
        programs: &["Tabby"],
    },
    // Rio
    WindowsTerminal {
        packages: &[],
        programs: &["rio", "rio-portable-x86_64", "rio-portable-aarch64"],
    },
    // Wave
    WindowsTerminal {
        packages: &[],
        programs: &["Wave"],
    },
    // mintty, the window of Git Bash and Cygwin
    WindowsTerminal {
        packages: &[],
        programs: &["mintty"],
    },
    // ConEmu
    WindowsTerminal {
        packages: &[],
        programs: &["ConEmu", "ConEmu64", "ConEmuC", "ConEmuC64"],
    },
    // Cmder, which opens ConEmu
    WindowsTerminal {
        packages: &[],
        programs: &["Cmder"],
    },
    // PuTTY
    WindowsTerminal {
        packages: &[],
        programs: &["PuTTY"],
    },
    // KiTTY
    WindowsTerminal {
        packages: &[],
        programs: &["KiTTY"],
    },
    // MobaXterm
    WindowsTerminal {
        packages: &[],
        programs: &["MobaXterm"],
    },
    // Termius
    WindowsTerminal {
        packages: &["Crystalnix.Termius"],
        programs: &["Termius"],
    },
    // Tera Term
    WindowsTerminal {
        packages: &[],
        programs: &["ttermpro"],
    },
];

/// The package managers name packages separately: `rio` is Raphael Amorim's
/// terminal nowhere, but a music player's tool in Debian.
struct LinuxTerminal {
    dpkg: &'static [&'static str],
    rpm: &'static [&'static str],
    snap: &'static [&'static str],
    /// File names, for a program that no package owns.
    programs: &'static [&'static str],
}

const LINUX: &[LinuxTerminal] = &[
    // GNOME Terminal; its windows belong to the server program
    LinuxTerminal {
        dpkg: &["gnome-terminal"],
        rpm: &["gnome-terminal"],
        snap: &["gnome-terminal"],
        programs: &["gnome-terminal", "gnome-terminal-server"],
    },
    // Console
    LinuxTerminal {
        dpkg: &["gnome-console", "kgx"],
        rpm: &["gnome-console"],
        snap: &[],
        programs: &["kgx"],
    },
    // Ptyxis
    LinuxTerminal {
        dpkg: &["ptyxis"],
        rpm: &["ptyxis"],
        snap: &[],
        programs: &["ptyxis"],
    },
    // Konsole
    LinuxTerminal {
        dpkg: &["konsole"],
        rpm: &["konsole"],
        snap: &["konsole"],
        programs: &["konsole"],
    },
    // Yakuake
    LinuxTerminal {
        dpkg: &["yakuake"],
        rpm: &["yakuake"],
        snap: &["yakuake"],
        programs: &["yakuake"],
    },
    // xterm and uxterm; openSUSE keeps the program in a package of its own
    LinuxTerminal {
        dpkg: &["xterm"],
        rpm: &["xterm", "xterm-bin"],
        snap: &[],
        programs: &["xterm", "uxterm"],
    },
    // Alacritty
    LinuxTerminal {
        dpkg: &["alacritty"],
        rpm: &["alacritty"],
        snap: &["alacritty", "alacritty-unofficial"],
        programs: &["alacritty"],
    },
    // kitty
    LinuxTerminal {
        dpkg: &["kitty"],
        rpm: &["kitty"],
        snap: &[],
        programs: &["kitty"],
    },
    // foot
    LinuxTerminal {
        dpkg: &["foot"],
        rpm: &["foot"],
        snap: &["foot-terminal"],
        programs: &["foot"],
    },
    // WezTerm; its RPM keeps the window's program in a package of its own
    LinuxTerminal {
        dpkg: &["wezterm", "wezterm-nightly"],
        rpm: &["wezterm", "wezterm-gui"],
        snap: &[],
        programs: &["wezterm", "wezterm-gui"],
    },
    // Ghostty
    LinuxTerminal {
        dpkg: &["ghostty"],
        rpm: &["ghostty"],
        snap: &["ghostty"],
        programs: &["ghostty"],
    },
    // Terminator
    LinuxTerminal {
        dpkg: &["terminator"],
        rpm: &["terminator"],
        snap: &[],
        programs: &["terminator"],
    },
    // Tilix
    LinuxTerminal {
        dpkg: &["tilix"],
        rpm: &["tilix"],
        snap: &[],
        programs: &["tilix"],
    },
    // Guake
    LinuxTerminal {
        dpkg: &["guake"],
        rpm: &["guake"],
        snap: &["guake"],
        programs: &["guake"],
    },
    // Tilda
    LinuxTerminal {
        dpkg: &["tilda"],
        rpm: &["tilda"],
        snap: &[],
        programs: &["tilda"],
    },
    // Xfce Terminal
    LinuxTerminal {
        dpkg: &["xfce4-terminal"],
        rpm: &["xfce4-terminal"],
        snap: &[],
        programs: &["xfce4-terminal"],
    },
    // MATE Terminal
    LinuxTerminal {
        dpkg: &["mate-terminal"],
        rpm: &["mate-terminal"],
        snap: &[],
        programs: &["mate-terminal"],
    },
    // LXTerminal, of LXDE
    LinuxTerminal {
        dpkg: &["lxterminal"],
        rpm: &["lxterminal"],
        snap: &[],
        programs: &["lxterminal"],
    },
    // QTerminal, of LXQt
    LinuxTerminal {
        dpkg: &["qterminal"],
        rpm: &["qterminal"],
        snap: &[],
        programs: &["qterminal"],
    },
    // Deepin Terminal
    LinuxTerminal {
        dpkg: &["deepin-terminal"],
        rpm: &["deepin-terminal"],
        snap: &["deepin-terminal"],
        programs: &["deepin-terminal"],
    },
    // COSMIC Terminal
    LinuxTerminal {
        dpkg: &["cosmic-term"],
        rpm: &["cosmic-term"],
        snap: &[],
        programs: &["cosmic-term"],
    },
    // urxvt; with its daemon the windows belong to that
    LinuxTerminal {
        dpkg: &["rxvt-unicode"],
        rpm: &["rxvt-unicode"],
        snap: &[],
        programs: &["urxvt", "urxvtd", "rxvt-unicode"],
    },
    // st
    LinuxTerminal {
        dpkg: &["stterm"],
        rpm: &["st"],
        snap: &[],
        programs: &["st"],
    },
    // elementary's Terminal
    LinuxTerminal {
        dpkg: &["io.elementary.terminal"],
        rpm: &[],
        snap: &[],
        programs: &["io.elementary.terminal"],
    },
    // Terminology
    LinuxTerminal {
        dpkg: &["terminology"],
        rpm: &["terminology"],
        snap: &["terminology"],
        programs: &["terminology"],
    },
    // Rio
    LinuxTerminal {
        dpkg: &["rioterm"],
        rpm: &["rioterm"],
        snap: &[],
        programs: &["rio"],
    },
    // Warp
    LinuxTerminal {
        dpkg: &["warp-terminal", "warp-terminal-preview"],
        rpm: &["warp-terminal", "warp-terminal-preview"],
        snap: &[],
        programs: &["warp", "warp-preview", "warp-oss"],
    },
    // Hyper
    LinuxTerminal {
        dpkg: &["hyper"],
        rpm: &["hyper"],
        snap: &[],
        programs: &["hyper"],
    },
    // Tabby
    LinuxTerminal {
        dpkg: &["tabby-terminal"],
        rpm: &["tabby-terminal"],
        snap: &[],
        programs: &["tabby"],
    },
    // Black Box
    LinuxTerminal {
        dpkg: &["blackbox-terminal"],
        rpm: &["blackbox-terminal"],
        snap: &[],
        programs: &["blackbox", "blackbox-terminal"],
    },
    // Wave
    LinuxTerminal {
        dpkg: &["waveterm"],
        rpm: &["waveterm"],
        snap: &["waveterm"],
        programs: &["waveterm"],
    },
    // Termius
    LinuxTerminal {
        dpkg: &["termius-app"],
        rpm: &["termius-app"],
        snap: &["termius-app"],
        programs: &["termius-app"],
    },
];

/// Upper and lower case never matter: macOS and Windows don't tell such names
/// apart, and on Linux a difference in case alone shouldn't let a terminal by.
fn listed(names: &[&str], name: &str) -> bool {
    names.iter().any(|listed| name.eq_ignore_ascii_case(listed))
}

/// Whether a Windows program with this file name, or original file name, is a
/// terminal. Alacritty's portable edition is downloaded as
/// `Alacritty-v0.15.1-portable.exe` and states no original name.
fn windows_program(name: &str) -> bool {
    let name = match name.rsplit_once('.') {
        Some((stem, extension)) if extension.eq_ignore_ascii_case("exe") => stem,
        _ => name,
    };
    let lower = name.to_ascii_lowercase();
    WINDOWS.iter().any(|app| listed(app.programs, name))
        || lower
            .strip_prefix("alacritty-v")
            .and_then(|rest| rest.strip_suffix("-portable"))
            .is_some_and(|version| !version.is_empty())
}

/// Whether the app is a terminal. `identity` is what its approval is kept
/// under. `program` is what [`AppCode::program_name`] says about a program whose
/// identity doesn't name the app by itself.
fn recognised(system: System, identity: &str, program: Option<&str>) -> bool {
    match system {
        System::MacOs => MACOS.iter().any(|app| listed(app, identity)),
        System::Windows => match identity.parse::<Principal>() {
            Ok(Principal::Packaged { family, .. }) => {
                let name = family
                    .rsplit_once('_')
                    .map_or(family.as_str(), |(name, _publisher)| name);
                WINDOWS.iter().any(|app| listed(app.packages, name))
            }
            Ok(principal) => principal
                .executable()
                .into_iter()
                .chain(program)
                .any(windows_program),
            Err(_) => false,
        },
        System::Linux => {
            let Some((scheme, name)) = identity.split_once(':') else {
                return false;
            };
            LINUX.iter().any(|app| match scheme {
                "dpkg" => listed(app.dpkg, name),
                "rpm" => listed(app.rpm, name),
                "snap" => listed(app.snap, name),
                "sha256" => program.is_some_and(|program| listed(app.programs, program)),
                _ => false,
            })
        }
    }
}

/// Whether an identity by itself names a terminal on this computer. That of a
/// Linux program without a package can't, and that of an unsigned Windows
/// program has only its file name: [`is_terminal`] recognises those.
pub(crate) fn names_terminal(identity: &str) -> bool {
    recognised(System::CURRENT, identity, None)
}

/// Whether the app that a call needs is a terminal, or runs in a console window
/// of Windows, as `ssh`, `wsl` and Git's `bash` do. One whose program can't be
/// read counts as one, so that no lasting yes lets it through unrecognised.
pub(crate) fn is_terminal(identity: &str, code: &dyn AppCode) -> bool {
    if names_terminal(identity) || code.has_console_window() {
        return true;
    }
    let named_by_program = match System::CURRENT {
        System::MacOs => false,
        System::Windows => identity.starts_with("win-unsigned:"),
        System::Linux => identity.starts_with("sha256:"),
    };
    if !named_by_program {
        return false;
    }
    code.program_name().map_or(true, |name| {
        recognised(System::CURRENT, identity, name.as_deref())
    })
}

/// What a terminal's card says in addition to every other app's.
pub(super) fn warning(fonso: Option<&Fonso>) -> Phrase {
    Phrase::TerminalRunsCommands {
        fonso: fonso.cloned(),
    }
}

/// The Fonso of a card with a name that can stand in a sentence, if it has one.
pub(super) fn named(id: &str, name: &str) -> Option<Fonso> {
    Some(Fonso {
        id: id.into(),
        name: clean_app_name(name)?,
    })
}

/// A terminal as this computer's system identifies it, for tests of the rules.
#[cfg(test)]
pub(crate) const FIXTURE: &str = match System::CURRENT {
    System::MacOs => "com.mitchellh.ghostty",
    System::Windows => "win-package:Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
    System::Linux => "dpkg:ghostty",
};

#[cfg(test)]
mod tests;
