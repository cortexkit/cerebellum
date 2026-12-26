use cerebellum_linux::desktop_entry::{read_rpm_browser_owners_until, RpmBrowser, RpmBrowserOwner};
use cerebellum_linux::identity::{IdentityReader, Refusal};
use std::io;
use std::time::Instant;

use super::invalid;

/// The version of the installed rpm package of this browser. An rpm that still
/// runs at the deadline is stopped.
pub(super) fn version(browser: RpmBrowser, deadline: Instant) -> io::Result<String> {
    let unreadable = |_: Refusal| invalid("the rpm database could not be read safely");
    let reader = IdentityReader::new().map_err(unreadable)?;
    let owners = read_rpm_browser_owners_until(&reader, browser, deadline).map_err(unreadable)?;
    owner_version(browser, &owners)
}

fn owner_version(browser: RpmBrowser, owners: &[RpmBrowserOwner]) -> io::Result<String> {
    match owners {
        [owner] if owner.name == browser.package() => Ok(owner.evr.clone()),
        _ => Err(invalid(
            "no single installed package record lists the browser",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::super::dpkg;
    use super::*;
    use std::fs::File;
    use std::path::Path;

    fn owner(name: &str) -> RpmBrowserOwner {
        RpmBrowserOwner {
            name: name.into(),
            evr: "143.0.7499.169-1".into(),
        }
    }

    #[test]
    fn a_browsers_package_must_be_the_only_owner_of_its_program_file() {
        for (browser, name, relative) in [
            (
                RpmBrowser::ChromeStable,
                "google-chrome-stable",
                "google-chrome-beta",
            ),
            (RpmBrowser::FedoraChromium, "chromium", "chromium-common"),
        ] {
            let package = owner(name);
            assert_eq!(
                owner_version(browser, std::slice::from_ref(&package)).unwrap(),
                "143.0.7499.169-1"
            );
            for refused in [
                &[][..],
                &[owner(relative)],
                &[package.clone(), package.clone()],
                &[package.clone(), owner("another-package")],
                &[owner("another-package"), package],
            ] {
                assert!(owner_version(browser, refused).is_err(), "{refused:?}");
            }
        }
    }

    #[test]
    #[ignore = "ci: requires Google Chrome from its .rpm package; run by the real-browser CI job"]
    fn native_rpm_names_the_installed_google_chrome() {
        assert_installed(RpmBrowser::ChromeStable, crate::LinuxBrowser::GoogleChrome);
    }

    #[test]
    #[ignore = "ci: requires Fedora's own Chromium package; run by the real-browser CI job"]
    fn native_rpm_names_the_installed_fedora_chromium() {
        assert_installed(RpmBrowser::FedoraChromium, crate::LinuxBrowser::Chromium);
    }

    fn assert_installed(expected: RpmBrowser, kind: crate::LinuxBrowser) {
        let program = Path::new(expected.image());
        let image = File::open(program).unwrap();
        let started = Instant::now();
        let (browser, package) = dpkg::verify_image(program, &image).unwrap();
        println!("rpm check: {:?}", started.elapsed());
        assert_eq!(browser, kind);
        assert_eq!(package.manager, crate::LinuxPackageManager::Rpm);
        assert_eq!(package.name, expected.package());
        let rpm = std::process::Command::new("/usr/bin/rpm")
            .args(["-q", "--qf", "%{EVR}", expected.package()])
            .output()
            .unwrap();
        assert!(rpm.status.success());
        assert_eq!(package.version.as_bytes(), rpm.stdout);
    }
}
