use super::*;
use cerebellum_computer::platform::windows_principal::Principal;

/// A signed Windows program with this original file name, as its approval
/// names it.
fn signed(program: &str) -> String {
    Principal::Signed {
        root: [7; 32],
        cn: "Publisher".into(),
        organization: String::new(),
        program: program.into(),
    }
    .to_string()
}

fn unsigned(image_name: &str) -> String {
    Principal::Unsigned {
        sha256: [7; 32],
        image_name: image_name.into(),
    }
    .to_string()
}

fn packaged(family: &str) -> String {
    Principal::Packaged {
        family: family.into(),
        application: "App".into(),
    }
    .to_string()
}

#[test]
fn macos_recognises_terminals_by_bundle_identifier_only() {
    let terminal = |identity: &str| recognised(System::MacOs, identity, None);
    for identity in [
        "com.apple.Terminal",
        "COM.APPLE.TERMINAL",
        "com.googlecode.iterm2",
        "com.mitchellh.ghostty",
        "net.kovidgoyal.kitty",
        "org.alacritty",
        "io.alacritty",
        "com.github.wez.wezterm",
        "dev.warp.Warp-Stable",
        "dev.warp.warp-preview",
        "co.zeit.hyper",
        "org.tabby",
        "com.raphaelamorim.rio",
        "dev.commandline.waveterm",
        "com.cmuxterm.app",
        "com.cmuxterm.app.nightly",
        "com.termius.mac",
        "com.termius-dmg.mac",
        "com.panic.prompt.3",
        "com.vandyke.SecureCRT",
    ] {
        assert!(terminal(identity), "{identity}");
    }
    for identity in [
        "com.apple.TerminalHelper",
        "com.apple.Terminal.helper",
        "com.example.com.apple.Terminal",
        "Terminal",
        "com.microsoft.VSCode",
        "com.apple.ScriptEditor2",
        "com.apple.shortcuts",
        "com.apple.TextEdit",
        "dpkg:kitty",
        "",
    ] {
        assert!(!terminal(identity), "{identity}");
    }
    assert!(
        !recognised(System::MacOs, "com.example.Editor", Some("kitty")),
        "a program's file name says nothing on macOS"
    );
}

#[test]
fn windows_recognises_terminals_by_package_or_original_file_name() {
    let terminal = |identity: &str| recognised(System::Windows, identity, None);
    for family in [
        "Microsoft.WindowsTerminal_8wekyb3d8bbwe",
        "microsoft.windowsterminal_8wekyb3d8bbwe",
        "Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe",
        "Microsoft.WindowsTerminalCanary_8wekyb3d8bbwe",
        "WindowsTerminalDev_8wekyb3d8bbwe",
        "Crystalnix.Termius_0m0t0j9spf6x8",
    ] {
        assert!(terminal(&packaged(family)), "{family}");
    }
    for program in [
        "WindowsTerminal.exe",
        "WINDOWSTERMINAL.EXE",
        "wt.exe",
        "OpenConsole.exe",
        "ConEmu64.exe",
        "Cmder.exe",
        "TTERMPRO.EXE",
        // These programs record their original file name without `.exe`.
        "PuTTY",
        "KiTTY",
        "MobaXterm",
    ] {
        assert!(terminal(&signed(program)), "{program}");
        assert!(terminal(&unsigned(program)), "{program}");
    }
    // These record none, so their approval names the file itself.
    for image in [
        "alacritty.exe",
        "Alacritty-v0.15.1-portable.exe",
        "alacritty-v1.0.0-rc1-portable.exe",
        "wezterm-gui.exe",
        "warp.exe",
        "Hyper.exe",
        "Tabby.exe",
        "rio.exe",
        "Wave.exe",
        "mintty.exe",
        "Termius.exe",
    ] {
        assert!(terminal(&unsigned(image)), "{image}");
    }
    for identity in [
        packaged("Microsoft.WindowsTerminalTools_8wekyb3d8bbwe"),
        packaged("Microsoft.WindowsCalculator_8wekyb3d8bbwe"),
        // A package is recognised by its own name, not by a program's.
        packaged("PuTTY_8wekyb3d8bbwe"),
        signed("puttygen.exe"),
        signed("WindowsTerminalHelper.exe"),
        signed("wt.exe.txt"),
        signed("Code.exe"),
        unsigned("Alacritty-v-portable.exe"),
        unsigned("Alacritty-v0.15.1-installer.exe"),
        "WindowsTerminal.exe".into(),
        "com.apple.Terminal".into(),
    ] {
        assert!(!terminal(&identity), "{identity}");
    }
}

#[test]
fn a_windows_program_is_a_terminal_by_its_file_name_or_the_name_it_states() {
    let terminal = |image: &str, original| recognised(System::Windows, &unsigned(image), original);
    for original in ["mintty.exe", "PuTTY", "ConEmu64.exe"] {
        assert!(terminal("notes.exe", Some(original)), "{original}");
    }
    // The stated name only adds: it can be missing, or be wrong.
    assert!(terminal("mintty.exe", Some("notes.exe")));
    assert!(terminal("mintty.exe", None));
    assert!(!terminal("notes.exe", Some("notes.exe")));
    assert!(!terminal("notes.exe", None));
}

#[test]
fn a_windows_publisher_named_like_a_terminal_isnt_one() {
    let identity = Principal::Signed {
        root: [7; 32],
        cn: "mintty.exe".into(),
        organization: "PuTTY".into(),
        program: "notes.exe".into(),
    };
    assert!(!recognised(System::Windows, &identity.to_string(), None));
}

#[test]
fn linux_recognises_terminals_by_the_package_of_each_manager() {
    let terminal = |identity: &str| recognised(System::Linux, identity, None);
    for identity in [
        "dpkg:gnome-terminal",
        "dpkg:gnome-console",
        "dpkg:kgx",
        "rpm:ptyxis",
        "dpkg:konsole",
        "snap:konsole",
        "rpm:yakuake",
        "dpkg:xterm",
        "rpm:xterm-bin",
        "dpkg:kitty",
        "rpm:Kitty",
        "snap:foot-terminal",
        "rpm:wezterm-gui",
        "dpkg:wezterm-nightly",
        "snap:ghostty",
        "dpkg:terminator",
        "dpkg:tilix",
        "snap:guake",
        "dpkg:tilda",
        "dpkg:xfce4-terminal",
        "dpkg:mate-terminal",
        "dpkg:lxterminal",
        "dpkg:qterminal",
        "dpkg:deepin-terminal",
        "rpm:cosmic-term",
        "dpkg:rxvt-unicode",
        "dpkg:stterm",
        "rpm:st",
        "dpkg:terminology",
        "dpkg:io.elementary.terminal",
        "dpkg:rioterm",
        "dpkg:warp-terminal",
        "dpkg:hyper",
        "rpm:tabby-terminal",
        "dpkg:blackbox-terminal",
        "snap:waveterm",
        "dpkg:termius-app",
    ] {
        assert!(terminal(identity), "{identity}");
    }
    for identity in [
        "dpkg:kitty-doc",
        "dpkg:kitty-terminfo",
        "dpkg:foot-terminfo",
        "dpkg:konsole-kpart",
        "dpkg:nautilus",
        // Debian's `rio` is a music player's tool and its `black-box` a game.
        "dpkg:rio",
        "dpkg:black-box",
        "dpkg:st",
        "kitty",
        "flatpak:kitty",
        "com.apple.Terminal",
    ] {
        assert!(!terminal(identity), "{identity}");
    }
    assert!(
        !recognised(System::Linux, "dpkg:editor", Some("kitty")),
        "a package says which app it is, whatever its program is called"
    );
}

#[test]
fn a_linux_program_without_a_package_is_recognised_by_its_file_name() {
    let terminal = |program| recognised(System::Linux, "sha256:0123", program);
    for program in [
        "gnome-terminal-server",
        "kgx",
        "xterm",
        "uxterm",
        "alacritty",
        "Alacritty",
        "wezterm-gui",
        "urxvt",
        "st",
        "rio",
        "warp",
        "hyper",
        "tabby",
        "blackbox",
        "io.elementary.terminal",
    ] {
        assert!(terminal(Some(program)), "{program}");
    }
    for program in ["kitty-doc", "stat", "xterm.desktop", "editor", ""] {
        assert!(!terminal(Some(program)), "{program}");
    }
    assert!(!terminal(None));
}

#[test]
fn no_name_is_listed_twice_for_one_way_to_identify_an_app() {
    let macos: Vec<_> = MACOS.iter().copied().flatten().collect();
    let packages: Vec<_> = WINDOWS.iter().flat_map(|app| app.packages).collect();
    let programs: Vec<_> = WINDOWS.iter().flat_map(|app| app.programs).collect();
    let mut lists = vec![macos, packages, programs];
    for names in [
        |app: &LinuxTerminal| app.dpkg,
        |app: &LinuxTerminal| app.rpm,
        |app: &LinuxTerminal| app.snap,
        |app: &LinuxTerminal| app.programs,
    ] {
        lists.push(LINUX.iter().flat_map(names).collect());
    }
    for list in lists {
        let mut seen = std::collections::BTreeSet::new();
        for name in list {
            assert!(!name.is_empty());
            assert!(seen.insert(name.to_ascii_lowercase()), "{name}");
        }
    }
}

#[test]
fn the_legacy_warning_names_the_fonso_when_its_name_is_known() {
    use crate::consent_card::{Fonso, Phrase};
    assert_eq!(
        Phrase::TerminalRunsCommands {
            fonso: Fonso::named("agent-cedar", "Cedar")
        }
        .english(),
        "In a terminal, Cedar can run any command as you."
    );
    assert_eq!(
        Phrase::TerminalRunsCommands { fonso: None }.english(),
        "In a terminal, this Fonso can run any command as you."
    );
}
