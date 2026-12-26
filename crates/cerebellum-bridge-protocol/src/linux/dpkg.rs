use crate::{LinuxBrowser, LinuxPackage, LinuxPackageManager};
use cerebellum_linux::bridge::{
    open_root_image, read_dpkg_file_list_contains, read_dpkg_records, read_dpkg_status,
};
use cerebellum_linux::desktop_entry::{read_dpkg_package_status, DpkgPackageStatus, RpmBrowser};
use std::fs::{File, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

use super::{invalid, rpm};

/// The time in which the browser's package has to be found. The callers of this
/// check, the native host and the service, must wait longer. The host exits as soon
/// as it stops waiting, and then nobody would stop an rpm that hangs.
pub const PACKAGE_CHECK_LIMIT: Duration = Duration::from_millis(800);

#[derive(Clone, Copy)]
struct Browser {
    kind: LinuxBrowser,
    package: &'static str,
    executable: &'static str,
    /// Whether a .deb package puts the browser at this path.
    dpkg: bool,
    /// The .rpm package that puts it there, if there is one.
    rpm: Option<RpmBrowser>,
}

const BROWSERS: [Browser; 3] = [
    Browser {
        kind: LinuxBrowser::GoogleChrome,
        package: "google-chrome-stable",
        executable: RpmBrowser::ChromeStable.image(),
        dpkg: true,
        rpm: Some(RpmBrowser::ChromeStable),
    },
    Browser {
        kind: LinuxBrowser::Chromium,
        package: "chromium",
        executable: "/usr/lib/chromium/chromium",
        dpkg: true,
        rpm: None,
    },
    // Fedora's package. Its name is the same as Debian's, but not its path.
    Browser {
        kind: LinuxBrowser::Chromium,
        package: RpmBrowser::FedoraChromium.package(),
        executable: RpmBrowser::FedoraChromium.image(),
        dpkg: false,
        rpm: Some(RpmBrowser::FedoraChromium),
    },
];

pub(super) fn verify_image(path: &Path, image: &File) -> io::Result<(LinuxBrowser, LinuxPackage)> {
    let deadline = Instant::now() + PACKAGE_CHECK_LIMIT;
    let browser = browser_at_path(path)?;
    let image = image.metadata()?;
    let allowed = open_root_image(Path::new(browser.executable))?.metadata()?;
    if !same_inode(&image, &allowed) {
        return Err(invalid(
            "running browser inode differs from the packaged image",
        ));
    }
    for other in BROWSERS
        .into_iter()
        .filter(|other| other.executable != browser.executable)
    {
        if open_root_image(Path::new(other.executable))
            .and_then(|file| file.metadata())
            .is_ok_and(|other| same_inode(&image, &other))
        {
            return Err(invalid(
                "running browser matches more than one package path",
            ));
        }
    }

    let package = installed_package(
        browser,
        dpkg_version(browser),
        || {
            read_dpkg_package_status(browser.package)
                .map_err(|_| invalid("dpkg's record of the browser is damaged or incomplete"))
        },
        |package| rpm::version(package, deadline),
    )?;
    Ok((browser.kind, package))
}

/// rpm is asked only when dpkg has no database, or its database says that the
/// browser isn't installed. No version alone doesn't show that: the record may be
/// damaged, half-installed, or without its list of files. It's unknown then who
/// installed the browser, so it's refused.
///
/// `dpkg_status` is asked only when there is no version, because it needs Linux
/// 5.6, and Chrome from a .deb package also works on older kernels.
fn installed_package(
    browser: Browser,
    dpkg: io::Result<Option<String>>,
    dpkg_status: impl FnOnce() -> io::Result<DpkgPackageStatus>,
    rpm: impl FnOnce(RpmBrowser) -> io::Result<String>,
) -> io::Result<LinuxPackage> {
    let (manager, version) = match (dpkg?, browser.rpm) {
        (Some(version), _) if browser.dpkg => (LinuxPackageManager::Dpkg, version),
        (None, Some(package)) if dpkg_status()? != DpkgPackageStatus::Installed => {
            (LinuxPackageManager::Rpm, rpm(package)?)
        }
        _ => {
            return Err(invalid(
                "no installed package of the expected kind lists the browser",
            ))
        }
    };
    Ok(LinuxPackage {
        manager,
        name: browser.package.to_owned(),
        version,
    })
}

fn dpkg_version(browser: Browser) -> io::Result<Option<String>> {
    let native_arch = dpkg_architecture(std::env::consts::ARCH)
        .ok_or_else(|| invalid("unsupported native dpkg architecture"))?;
    let status = match read_dpkg_status() {
        // A computer that uses rpm has no dpkg database.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        status => status?,
    };
    package_version(&status, browser.package, native_arch, |suffix| {
        read_dpkg_file_list_contains(browser.package, suffix, Path::new(browser.executable))
    })
}

fn browser_at_path(path: &Path) -> io::Result<Browser> {
    BROWSERS
        .into_iter()
        .find(|browser| path.as_os_str() == browser.executable)
        .ok_or_else(|| invalid("running browser is outside the allowed package paths"))
}

fn same_inode(left: &Metadata, right: &Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

fn dpkg_architecture(target_arch: &str) -> Option<&'static str> {
    match target_arch {
        "x86_64" => Some("amd64"),
        "aarch64" => Some("arm64"),
        _ => None,
    }
}

fn package_version(
    status: &str,
    package: &str,
    native_arch: &str,
    mut list_contains: impl FnMut(Option<&str>) -> io::Result<bool>,
) -> io::Result<Option<String>> {
    let mut lists_path = |suffix| match list_contains(suffix) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result,
    };
    let mut matched = None;
    for record in read_dpkg_records(status) {
        let arch = record.architecture;
        let version = record.version;
        if record.name != package
            || !matches!(record.status, "install ok installed" | "hold ok installed")
            || arch.is_empty()
            || !arch
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            || version.is_empty()
            || version.chars().any(char::is_whitespace)
        {
            continue;
        }
        let listed = lists_path(Some(arch))?
            || ((arch == native_arch || arch == "all") && lists_path(None)?);
        if listed && matched.replace(version).is_some() {
            return Err(invalid("multiple installed dpkg records match the browser"));
        }
    }
    Ok(matched.map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEDORA_CHROMIUM: &str = "/usr/lib64/chromium-browser/chromium-browser";
    const CHROMIUM_RECORD: &str = "Package: chromium\nStatus: install ok installed\nArchitecture: amd64\nVersion: 2:132.0.0-1~deb12u1+test\nDescription: Chromium\n a multiline description\n";

    fn listed_version(status: &str, available_list: Option<&str>) -> io::Result<String> {
        package_version(status, "chromium", "amd64", |list| {
            if list == available_list {
                Ok(true)
            } else {
                Err(io::ErrorKind::NotFound.into())
            }
        })?
        .ok_or_else(|| invalid("no installed record"))
    }

    fn chrome() -> Browser {
        browser_at_path(Path::new("/opt/google/chrome/chrome")).unwrap()
    }

    #[test]
    fn rpm_is_asked_only_when_dpkg_says_that_google_chrome_is_not_installed() {
        let package = |manager, version: &str| LinuxPackage {
            manager,
            name: "google-chrome-stable".into(),
            version: version.into(),
        };
        let unasked = |_| panic!("rpm must not be asked");
        let known = || panic!("dpkg has already named the package");
        assert_eq!(
            installed_package(chrome(), Ok(Some("143.0-1".into())), known, unasked).unwrap(),
            package(LinuxPackageManager::Dpkg, "143.0-1")
        );
        for absent in [
            DpkgPackageStatus::NoDatabase,
            DpkgPackageStatus::NotInstalled,
        ] {
            let ask = |rpm| {
                installed_package(
                    chrome(),
                    Ok(None),
                    || Ok(absent),
                    |asked| {
                        assert_eq!(asked, RpmBrowser::ChromeStable);
                        rpm
                    },
                )
            };
            assert_eq!(
                ask(Ok("143.0-2".into())).unwrap(),
                package(LinuxPackageManager::Rpm, "143.0-2")
            );
            assert!(ask(Err(invalid("rpm"))).is_err());
        }
        for unclear in [
            // dpkg has it installed, but no list names the program file.
            Ok(DpkgPackageStatus::Installed),
            // What a damaged or half-installed record gives.
            Err(invalid("dpkg")),
        ] {
            assert!(installed_package(chrome(), Ok(None), || unclear, unasked).is_err());
        }

        let chromium = browser_at_path(Path::new("/usr/lib/chromium/chromium")).unwrap();
        let absent = || Ok(DpkgPackageStatus::NotInstalled);
        assert!(installed_package(chromium, Ok(None), absent, unasked).is_err());
    }

    #[test]
    fn fedoras_chromium_comes_from_rpm_only() {
        let chromium = || browser_at_path(Path::new(FEDORA_CHROMIUM)).unwrap();
        let absent = || Ok(DpkgPackageStatus::NoDatabase);
        let package = installed_package(chromium(), Ok(None), absent, |asked| {
            assert_eq!(asked, RpmBrowser::FedoraChromium);
            Ok("159.0-1.fc45".into())
        });
        assert_eq!(
            package.unwrap(),
            LinuxPackage {
                manager: LinuxPackageManager::Rpm,
                name: "chromium".into(),
                version: "159.0-1.fc45".into(),
            }
        );
        let refused = |_| Err(invalid("rpm"));
        assert!(installed_package(chromium(), Ok(None), absent, refused).is_err());

        let unasked = |_| panic!("rpm must not be asked");
        let installed = || Ok(DpkgPackageStatus::Installed);
        assert!(installed_package(chromium(), Ok(None), installed, unasked).is_err());
        let damaged = || Err(invalid("dpkg"));
        assert!(installed_package(chromium(), Ok(None), damaged, unasked).is_err());
        let from_deb = Ok(Some("159.0-1".into()));
        assert!(installed_package(chromium(), from_deb, installed, unasked).is_err());
    }

    #[test]
    fn a_dpkg_error_refuses_without_asking_rpm() {
        let two_records = package_version(
            &format!("{CHROMIUM_RECORD}\n{CHROMIUM_RECORD}"),
            "chromium",
            "amd64",
            |_| Ok(true),
        );
        for failed in [
            two_records,
            Err(io::ErrorKind::PermissionDenied.into()),
            Err(invalid("package path is not protected")),
        ] {
            assert!(failed.is_err());
            let absent = || Ok(DpkgPackageStatus::NotInstalled);
            let unasked = |_| panic!("rpm must not be asked");
            assert!(installed_package(chrome(), failed, absent, unasked).is_err());
        }
    }

    #[test]
    fn installed_record_preserves_debian_version_verbatim() {
        let status = format!("Package: other\nStatus: install ok installed\n\n{CHROMIUM_RECORD}\n");
        assert_eq!(
            listed_version(&status, None).unwrap(),
            "2:132.0.0-1~deb12u1+test"
        );
        assert_eq!(
            listed_version(&status, Some("amd64")).unwrap(),
            "2:132.0.0-1~deb12u1+test"
        );
        let upgraded = status.replace("-1~deb12u1", "-1~deb12u2");
        assert_eq!(
            listed_version(&upgraded, None).unwrap(),
            "2:132.0.0-1~deb12u2+test"
        );
    }

    #[test]
    fn held_installed_record_preserves_debian_version() {
        let held = CHROMIUM_RECORD.replace("install ok installed", "hold ok installed");
        for list in [None, Some("amd64")] {
            assert_eq!(
                listed_version(&held, list).unwrap(),
                "2:132.0.0-1~deb12u1+test"
            );
        }
    }

    #[test]
    fn records_that_are_not_plainly_installed_give_no_version() {
        let version =
            |status: &str| package_version(status, "chromium", "amd64", |list| Ok(list.is_none()));
        assert!(version(CHROMIUM_RECORD).unwrap().is_some());
        for state in [
            "deinstall ok config-files",
            "install ok unpacked",
            "hold ok half-configured",
            "install reinstreq installed",
            "hold reinstreq installed",
            "deinstall ok installed",
            "purge ok installed",
        ] {
            let status = CHROMIUM_RECORD.replace("install ok installed", state);
            assert_eq!(version(&status).unwrap(), None, "{state}");
        }
        for malformed in [
            CHROMIUM_RECORD.replace("Package: chromium", "Package: chromium-browser"),
            CHROMIUM_RECORD.replace("Version: 2:132.0.0-1~deb12u1+test\n", ""),
            CHROMIUM_RECORD.replace("Architecture: amd64", "Architecture: ../../amd64"),
            CHROMIUM_RECORD.replace(
                "Architecture: amd64",
                "Architecture: arm64\nArchitecture: amd64",
            ),
        ] {
            assert_eq!(version(&malformed).unwrap(), None, "{malformed}");
        }
        for ambiguous in [
            format!("{CHROMIUM_RECORD}\n{CHROMIUM_RECORD}"),
            format!(
                "{CHROMIUM_RECORD}\n{}",
                CHROMIUM_RECORD.replace("install ok installed", "hold ok installed")
            ),
        ] {
            assert!(version(&ambiguous).is_err(), "{ambiguous}");
        }
    }

    #[test]
    fn dpkg_architectures_distinguish_suffixed_and_unsuffixed_lists() {
        assert_eq!(dpkg_architecture("x86_64"), Some("amd64"));
        assert_eq!(dpkg_architecture("aarch64"), Some("arm64"));
        assert_eq!(dpkg_architecture("riscv64"), None);

        let arm64 = CHROMIUM_RECORD.replace("Architecture: amd64", "Architecture: arm64");
        assert!(listed_version(&arm64, None).is_err());
        assert!(listed_version(&arm64, Some("amd64")).is_err());
        assert!(listed_version(&arm64, Some("arm64")).is_ok());
        let all = CHROMIUM_RECORD.replace("Architecture: amd64", "Architecture: all");
        assert!(listed_version(&all, None).is_ok());
        assert!(
            package_version(CHROMIUM_RECORD, "chromium", "amd64", |list| {
                Ok(list.is_none())
            })
            .is_ok()
        );

        let denied = package_version(CHROMIUM_RECORD, "chromium", "amd64", |_| {
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(denied.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn only_the_allowed_main_executable_paths_are_eligible() {
        assert_eq!(
            browser_at_path(Path::new("/opt/google/chrome/chrome"))
                .unwrap()
                .kind,
            LinuxBrowser::GoogleChrome
        );
        assert_eq!(
            browser_at_path(Path::new("/usr/lib/chromium/chromium"))
                .unwrap()
                .kind,
            LinuxBrowser::Chromium
        );
        assert_eq!(
            browser_at_path(Path::new(FEDORA_CHROMIUM)).unwrap().kind,
            LinuxBrowser::Chromium
        );
        for path in [
            "/usr/lib64/chromium-browser/chromium-browser.sh",
            "/usr/lib64/chromium-browser/headless_shell",
            "/usr/bin/chromium-browser",
            "/opt/google/chrome/chrome (deleted)",
            "/opt/google/chrome/chrome-sandbox",
            "/opt/google/chrome/chrome_crashpad_handler",
            "/snap/chromium/current/usr/lib/chromium-browser/chrome",
            "/usr/bin/python3",
        ] {
            assert!(browser_at_path(Path::new(path)).is_err(), "{path}");
        }
    }
}
