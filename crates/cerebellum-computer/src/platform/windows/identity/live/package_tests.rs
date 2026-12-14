use super::package::{full_package, package_on_machine_volume};
use super::tests::exact_fixture;
use super::*;
use cerebellum_windows::identity::DosPathReading;

fn reading(normalized: Option<String>, is_directory: bool) -> DosPathReading {
    let file = File::open(std::env::current_exe().unwrap()).unwrap();
    let id = file_identity(&file).unwrap();
    let count = normalized
        .as_deref()
        .map_or(0, |name| name.split_terminator('\\').count());
    DosPathReading {
        normalized,
        identities: vec![id; count],
        is_directory,
    }
}

fn package_paths(install: &str, image: &str) -> std::io::Result<bool> {
    full_package(Path::new(install), Path::new(image), |path| {
        Ok(reading(
            Some(path.to_owned()),
            path.eq_ignore_ascii_case(r"C:\Install"),
        ))
    })
}

fn inventory_with_other(
    package: std::io::Result<bool>,
    read: impl FnOnce() -> Result<LiveIdentity, IdentityError>,
) -> (ProcessGrant, IdentityInventory) {
    let (grant, mut inventory) = exact_fixture();
    match classic_owner(package, read) {
        Ok(Some(identity)) => inventory.apps.push(RunningIdentity {
            pid: 456,
            identity,
            window_count: 1,
        }),
        Ok(None) => (),
        Err(_) => inventory.unattributed_windows += 1,
    }
    (grant, inventory)
}

fn resolve(grant: &ProcessGrant, inventory: &IdentityInventory) -> TargetResolution {
    resolve_principal(&grant.bundle_identity.parse().unwrap(), inventory)
}

#[test]
fn windows_full_package_unreadable_owner_does_not_make_classic_inventory_partial() {
    let (grant, inventory) =
        inventory_with_other(Ok(true), || Err(IdentityError::ReadingUnavailable));
    assert!(
        matches!(resolve(&grant, &inventory), TargetResolution::Resolved(found) if found == grant)
    );
}

#[test]
fn windows_full_package_readable_owner_with_equal_classic_key_is_not_a_candidate() {
    let (_, mut original) = exact_fixture();
    let (grant, inventory) =
        inventory_with_other(Ok(true), || Ok(original.apps.pop().unwrap().identity));
    assert!(
        matches!(resolve(&grant, &inventory), TargetResolution::Resolved(found) if found == grant)
    );
}

#[test]
fn windows_full_package_windows_cannot_receive_an_action_for_the_classic_pid() {
    let (_, mut original) = exact_fixture();
    let (grant, inventory) =
        inventory_with_other(Ok(true), || Ok(original.apps.pop().unwrap().identity));
    let TargetResolution::Resolved(target) = resolve(&grant, &inventory) else {
        panic!("a full-package window must not count as a second classic instance");
    };
    let mut acted_on = Vec::new();
    for (number, pid) in [(1, 456), (2, grant.pid)] {
        let root = window_root(
            Some(target.pid),
            || Ok((pid, 3)),
            || {
                Ok(WindowIdentityFacts {
                    number,
                    pid,
                    tid: 3,
                    class: "Fixture".into(),
                    title: "Fixture".into(),
                    visible_style: true,
                })
            },
        )
        .unwrap();
        if let Some(root) = root {
            acted_on.push((root.number, root.pid));
        }
    }
    assert_eq!(acted_on, [(2, grant.pid)]);
}

#[test]
fn windows_full_package_package_api_error_blocks_even_a_readable_classic_image() {
    let (_, mut original) = exact_fixture();
    let (grant, inventory) =
        inventory_with_other(Err(std::io::Error::from_raw_os_error(5)), || {
            Ok(original.apps.pop().unwrap().identity)
        });
    assert!(matches!(
        resolve(&grant, &inventory),
        TargetResolution::Unreadable(_)
    ));
}

#[test]
fn windows_full_package_paths_use_win32_prefix_and_case_insensitive_components() {
    assert!(package_paths(r"\\?\C:\Install\", r"c:\INSTALL\bin\Fixture.exe").unwrap());
}

#[test]
fn windows_full_package_sparse_unreadable_images_still_block() {
    let package = package_paths(r"C:\Install", r"C:\External\Fixture.exe");
    assert!(matches!(package, Ok(false)));
    let (grant, inventory) =
        inventory_with_other(package, || Err(IdentityError::ReadingUnavailable));
    assert!(matches!(
        resolve(&grant, &inventory),
        TargetResolution::Unreadable(_)
    ));
}

#[test]
fn windows_full_package_prefix_siblings_still_block_when_unreadable() {
    let package = package_paths(r"C:\Install", r"C:\InstallX\Fixture.exe");
    assert!(matches!(package, Ok(false)));
    let (grant, inventory) =
        inventory_with_other(package, || Err(IdentityError::ReadingUnavailable));
    assert!(matches!(
        resolve(&grant, &inventory),
        TargetResolution::Unreadable(_)
    ));
}

#[test]
fn windows_full_package_parent_traversal_refuses_without_lookup() {
    let result = full_package(
        Path::new(r"C:\Install"),
        Path::new(r"C:\Install\..\x.exe"),
        |_| panic!("a malformed observation must not be used for a file lookup"),
    );
    assert!(result.is_err());
}

#[test]
fn windows_full_package_short_name_refuses_even_if_it_expands_under_install() {
    let result = full_package(
        Path::new(r"C:\Install"),
        Path::new(r"C:\Install\LONGNA~1.EXE"),
        |path| {
            if path.ends_with("LONGNA~1.EXE") {
                Ok(reading(Some(r"C:\Install\LongName.exe".into()), false))
            } else {
                Ok(reading(Some(path.into()), true))
            }
        },
    );
    assert!(result.is_err());
}

#[test]
fn windows_full_package_reparse_point_in_either_path_refuses() {
    for reparse_is_install in [false, true] {
        let result = full_package(
            Path::new(r"C:\Install"),
            Path::new(r"C:\Install\Fixture.exe"),
            |path| {
                let is_install = path == r"C:\Install";
                Ok(reading(
                    (is_install != reparse_is_install).then(|| path.into()),
                    is_install,
                ))
            },
        );
        assert!(result.is_err());
    }
}

const PACKAGE_ROOT: &str = r"C:\Program Files\WindowsApps";
const TERMINAL_NAME: &str = "Microsoft.WindowsTerminal_1.25.3131.0_arm64__8wekyb3d8bbwe";
const TERMINAL_INSTALL: &str =
    r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.25.3131.0_arm64__8wekyb3d8bbwe";
const TERMINAL_IMAGE: &str = r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.25.3131.0_arm64__8wekyb3d8bbwe\WindowsTerminal.exe";

fn denied_walk(_: &str) -> std::io::Result<DosPathReading> {
    Err(std::io::Error::from_raw_os_error(5))
}

fn machine_package(install: &str, image: &str) -> std::io::Result<bool> {
    package_on_machine_volume(
        TERMINAL_NAME,
        Path::new(install),
        Path::new(image),
        Ok(PACKAGE_ROOT.into()),
        || Ok(Vec::new()),
        denied_walk,
    )
}

#[test]
fn windows_full_package_machine_root_accepts_terminal_run_8_paths_without_object_access() {
    assert!(machine_package(TERMINAL_INSTALL, TERMINAL_IMAGE).unwrap());
    let install = format!("\\\\?\\{}\\", TERMINAL_INSTALL.to_ascii_uppercase());
    assert!(machine_package(&install, TERMINAL_IMAGE).unwrap());
}

#[test]
fn windows_full_package_machine_root_accepts_a_system_listed_secondary_volume() {
    let install = format!(r"D:\WindowsApps\{TERMINAL_NAME}");
    let image = format!(r"{install}\WindowsTerminal.exe");
    assert!(package_on_machine_volume(
        TERMINAL_NAME,
        Path::new(&install),
        Path::new(&image),
        Ok(PACKAGE_ROOT.into()),
        || Ok(vec![r"D:\WindowsApps".into()]),
        denied_walk,
    )
    .unwrap());
}

#[test]
fn windows_full_package_machine_root_outside_install_still_uses_the_object_walk() {
    let image = r"C:\Install\WindowsTerminal.exe";
    let mut opened = Vec::new();
    assert!(package_on_machine_volume(
        TERMINAL_NAME,
        Path::new(r"C:\Install"),
        Path::new(image),
        Ok(PACKAGE_ROOT.into()),
        || Ok(Vec::new()),
        |path| {
            opened.push(path.to_owned());
            Ok(reading(Some(path.into()), path == r"C:\Install"))
        },
    )
    .unwrap());
    assert_eq!(opened, [r"C:\Install", image]);
}

#[test]
fn windows_full_package_machine_root_refuses_other_package_names_and_non_descendant_images() {
    let other = format!(r"{PACKAGE_ROOT}\Other.Package_1.0.0.0_arm64__8wekyb3d8bbwe");
    let other_image = format!(r"{other}\WindowsTerminal.exe");
    for (install, image) in [
        (other.as_str(), other_image.as_str()),
        (TERMINAL_INSTALL, other_image.as_str()),
        (TERMINAL_INSTALL, TERMINAL_INSTALL),
    ] {
        let result = machine_package(install, image);
        assert!(result.is_err_and(|e| e.kind() == std::io::ErrorKind::InvalidData));
    }
}

#[test]
fn windows_full_package_machine_root_refuses_short_names_and_parent_traversal() {
    for suffix in [
        r"WINDOW~1.EXE",
        r"SHORTDIR\WindowsTerminal.exe",
        r"..\WindowsTerminal.exe",
    ] {
        let image = format!(r"{TERMINAL_INSTALL}\{suffix}");
        let result = machine_package(TERMINAL_INSTALL, &image);
        assert!(result.is_err_and(|e| e.kind() == std::io::ErrorKind::InvalidData));
    }
}

#[test]
fn windows_full_package_machine_root_prefix_sibling_does_not_get_a_textual_verdict() {
    let sibling = format!(r"{PACKAGE_ROOT}X\{TERMINAL_NAME}");
    let image = format!(r"{sibling}\WindowsTerminal.exe");
    assert_eq!(
        machine_package(&sibling, &image)
            .unwrap_err()
            .raw_os_error(),
        Some(5)
    );
}

#[test]
fn windows_full_package_machine_root_unreadable_default_keeps_the_blocking_walk() {
    let result = package_on_machine_volume(
        TERMINAL_NAME,
        Path::new(TERMINAL_INSTALL),
        Path::new(TERMINAL_IMAGE),
        Err(std::io::ErrorKind::PermissionDenied.into()),
        || panic!("the default machine root was unreadable"),
        denied_walk,
    );
    assert_eq!(result.unwrap_err().raw_os_error(), Some(5));
}
