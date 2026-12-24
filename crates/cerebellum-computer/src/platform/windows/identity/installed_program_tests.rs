use super::installed_program::*;

const FOLDER: &str =
    r"\Device\HarddiskVolume3\Program Files\WindowsApps\Contoso.App_1.0.0.0_x64__abc";

fn names(start: &str, program: &str, folder: &str) -> ProgramNames {
    ProgramNames {
        start: start.into(),
        program: program.into(),
        folder: folder.into(),
        fixed_volume: true,
    }
}

/// The same name for the start and the opened file.
fn stable(program: &str, folder: &str) -> Option<String> {
    names(program, program, folder)
        .path_below_folder()
        .map(str::to_owned)
}

#[test]
fn a_program_strictly_below_the_folder_is_inside_it() {
    assert_eq!(
        stable(&format!(r"{FOLDER}\App.exe"), FOLDER).as_deref(),
        Some("App.exe")
    );
    assert_eq!(
        stable(&format!(r"{FOLDER}\Sub\Helper.exe"), FOLDER).as_deref(),
        Some(r"Sub\Helper.exe")
    );
}

#[test]
fn a_program_on_a_removable_volume_is_outside_the_folder() {
    let program = format!(r"{FOLDER}\App.exe");
    let mut removable = names(&program, &program, FOLDER);
    removable.fixed_volume = false;
    assert_eq!(removable.path_below_folder(), None);
}

#[test]
fn siblings_the_folder_itself_and_other_volumes_are_outside() {
    for program in [
        // A sibling whose name starts with the folder's name.
        &format!(r"{FOLDER}Evil\App.exe"),
        FOLDER,
        &format!(r"{FOLDER}\"),
        r"\Device\HarddiskVolume3\Users\me\App.exe",
        // The same path on another volume, one of which shares the prefix.
        &FOLDER.replace("Volume3", "Volume4"),
        &format!(r"{}\App.exe", FOLDER.replace("Volume3", "Volume4")),
        &format!(r"{}\App.exe", FOLDER.replace("Volume3", "Volume33")),
    ] {
        assert_eq!(stable(program, FOLDER), None, "{program}");
    }
}

#[test]
fn another_spelling_of_a_program_in_the_folder_is_refused() {
    let program = format!(r"{FOLDER}\App.exe");
    for start in [
        // An 8.3 name and a different letter case open the same file, whose
        // final name then differs from the start name.
        r"\Device\HarddiskVolume3\PROGRA~1\WINDOW~1\CONTOS~1.0_X\App.exe".to_owned(),
        program.to_lowercase(),
        program.replace("App.exe", "APP.EXE"),
        // The program now found under the start name is not where the process
        // was started from.
        r"\Device\HarddiskVolume3\Users\me\App.exe".to_owned(),
    ] {
        assert_eq!(
            names(&start, &program, FOLDER).path_below_folder(),
            None,
            "{start}"
        );
        // The start name can't pass by itself either.
        assert_eq!(
            names(&program, &start, FOLDER).path_below_folder(),
            None,
            "{start}"
        );
    }
    // A folder in another letter case is not accepted as the same folder.
    assert_eq!(stable(&program, &FOLDER.to_lowercase()), None);
}

#[test]
fn separators_and_streams_are_never_folded() {
    for program in [
        format!(r"{FOLDER}\\App.exe"),
        format!(r"{FOLDER}\App.exe\"),
        format!(r"{FOLDER}\..\App.exe"),
        format!(r"{FOLDER}\.\App.exe"),
        format!(r"{FOLDER}\Sub/App.exe"),
        format!(r"{FOLDER}\App.exe:hidden.exe"),
    ] {
        assert_eq!(stable(&program, FOLDER), None, "{program}");
    }
    // A volume's root ends in a separator, so nothing is ever below it.
    let root = r"\Device\HarddiskVolume3\";
    assert_eq!(stable(r"\Device\HarddiskVolume3\App.exe", root), None);
    assert_eq!(
        stable(&format!(r"{FOLDER}\App.exe"), &format!(r"{FOLDER}\")),
        None
    );
    assert_eq!(stable(&format!(r"{FOLDER}\App.exe"), ""), None);
}

#[test]
fn only_a_numbered_local_volume_is_looked_up() {
    assert!(on_local_volume(FOLDER));
    for native in [
        r"\Device\Mup\server\share\App.exe",
        r"\Device\LanmanRedirector\server\share\App.exe",
        r"\Device\HarddiskVolumeShadowCopy1\App.exe",
        r"\Device\HarddiskVolume\App.exe",
        r"\Device\HarddiskVolume3",
        r"\Device\HarddiskVolume3\",
        r"\Device\CdRom0\App.exe",
        r"\\server\share\App.exe",
        r"\\?\C:\App\App.exe",
        r"\??\C:\App\App.exe",
        r"C:\App\App.exe",
        "App.exe",
        "",
    ] {
        assert!(!on_local_volume(native), "{native}");
        assert_eq!(stable(&format!(r"{native}\App.exe"), native), None);
    }
}

#[test]
fn a_registered_folder_must_be_a_plain_drive_path() {
    let folder = r"C:\Program Files\WindowsApps\Contoso.App_1.0.0.0_x64__abc";
    assert_eq!(plain_drive_folder(folder), Some(folder));
    assert_eq!(plain_drive_folder(&format!(r"{folder}\")), Some(folder));
    assert_eq!(plain_drive_folder(r"d:\Apps"), Some(r"d:\Apps"));
    for path in [
        "",
        "C:",
        r"C:\",
        r"C:\\",
        r"C:App",
        r"C:/App",
        r"C:\App\\",
        r"C:\App\\Sub",
        r"C:\App\..\Other",
        r"C:\App\.",
        r"C:\App ",
        r"C:\App:stream",
        "C:\\App\0",
        r"\\server\share\App",
        r"\\?\C:\App",
        r"\\.\C:\App",
        r"\??\C:\App",
        r"\\?\UNC\server\share\App",
        r"\\?\Volume{550e8400-e29b-41d4-a716-446655440000}\App",
        r"\\?\GLOBALROOT\Device\HarddiskVolume3\App",
        r"\Device\HarddiskVolume3\App",
        "App",
        r"É:\App",
    ] {
        assert_eq!(plain_drive_folder(path), None, "{path}");
    }
}

#[test]
fn a_system_program_is_one_exact_file_in_any_start_letter_case() {
    const SYSTEM32: &str = r"\Device\HarddiskVolume3\Windows\System32";
    const HOST: &str = r"\Device\HarddiskVolume3\Windows\System32\ApplicationFrameHost.exe";
    let is_host = |start: &str, program: &str, folder: &str| {
        names(start, program, folder).is_file_in_folder("ApplicationFrameHost.exe")
    };
    assert!(is_host(HOST, HOST, SYSTEM32));
    // Windows' own settings spell the folder `system32`.
    assert!(is_host(
        r"\Device\HarddiskVolume3\WINDOWS\system32\applicationframehost.exe",
        HOST,
        SYSTEM32
    ));
    for start in [
        r"\Device\HarddiskVolume3\Users\me\ApplicationFrameHost.exe",
        r"\Device\HarddiskVolume3\Windows\SysWOW64\ApplicationFrameHost.exe",
        r"\Device\HarddiskVolume3\Windows\System32\Sub\ApplicationFrameHost.exe",
        r"\Device\HarddiskVolume3\Windows\System32\ApplicationFrameHost.exe.evil.exe",
        r"\Device\HarddiskVolume3\WindowsEvil\System32\ApplicationFrameHost.exe",
        r"\Device\HarddiskVolume4\Windows\System32\ApplicationFrameHost.exe",
        r"\Device\Mup\server\Windows\System32\ApplicationFrameHost.exe",
        r"\Device\HarddiskVolume3\Windows\System32\APPLIC~1.EXE",
        "ApplicationFrameHost.exe",
        "",
    ] {
        // Neither the file itself nor a link from there to the real host.
        assert!(!is_host(start, start, SYSTEM32), "{start}");
        assert!(!is_host(start, HOST, SYSTEM32), "{start}");
    }
    assert!(!is_host(HOST, HOST, ""));
    assert!(!is_host(HOST, HOST, r"\Device\HarddiskVolume3\"));
}
