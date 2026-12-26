use cerebellum_linux::desktop_entry::{read_rpm_chrome_owners_until, RpmChromeOwner};
use cerebellum_linux::identity::{IdentityReader, Refusal};
use std::io;
use std::time::Instant;

use super::invalid;

/// The version of the installed rpm package of Google Chrome. An rpm that still
/// runs at the deadline is stopped.
pub(super) fn chrome_version(deadline: Instant) -> io::Result<String> {
    let unreadable = |_: Refusal| invalid("the rpm database could not be read safely");
    let reader = IdentityReader::new().map_err(unreadable)?;
    owner_version(&read_rpm_chrome_owners_until(&reader, deadline).map_err(unreadable)?)
}

fn owner_version(owners: &[RpmChromeOwner]) -> io::Result<String> {
    match owners {
        [owner] if owner.name == "google-chrome-stable" => Ok(owner.evr.clone()),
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

    fn owner(name: &str) -> RpmChromeOwner {
        RpmChromeOwner {
            name: name.into(),
            evr: "143.0.7499.169-1".into(),
        }
    }

    #[test]
    fn google_chrome_must_be_the_only_owner_of_its_program_file() {
        let chrome = owner("google-chrome-stable");
        assert_eq!(
            owner_version(std::slice::from_ref(&chrome)).unwrap(),
            "143.0.7499.169-1"
        );
        for refused in [
            &[][..],
            &[owner("google-chrome-beta")],
            &[chrome.clone(), chrome.clone()],
            &[chrome.clone(), owner("another-package")],
            &[owner("another-package"), chrome],
        ] {
            assert!(owner_version(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    #[ignore = "ci: requires Google Chrome from its .rpm package; run by the real-browser CI job"]
    fn native_rpm_names_the_installed_google_chrome() {
        let chrome = Path::new("/opt/google/chrome/chrome");
        let image = File::open(chrome).unwrap();
        let started = Instant::now();
        let (browser, package) = dpkg::verify_image(chrome, &image).unwrap();
        println!("rpm check: {:?}", started.elapsed());
        assert_eq!(browser, crate::LinuxBrowser::GoogleChrome);
        assert_eq!(package.manager, crate::LinuxPackageManager::Rpm);
        let rpm = std::process::Command::new("/usr/bin/rpm")
            .args(["-q", "--qf", "%{EVR}", "google-chrome-stable"])
            .output()
            .unwrap();
        assert!(rpm.status.success());
        assert_eq!(package.version.as_bytes(), rpm.stdout);
    }
}
