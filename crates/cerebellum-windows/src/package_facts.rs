//! Read the current user's registration of a Windows package.
//!
//! These calls only look packages up. They never install, register, launch or
//! activate anything.

use crate::dll_search::require_registered_class;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use windows::core::HSTRING;
use windows::ApplicationModel::Package;
use windows::Management::Deployment::PackageManager;
use windows_sys::Win32::System::Com::CoIncrementMTAUsage;

mod applications;
pub use applications::{
    current_user_package_applications, PackageApplicationReadings, PackageApplicationRegistration,
};

/// The registration fields that describe where a package's files are and who
/// signed it, as Windows' deployment service records them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageRegistrationFacts {
    pub full_name: String,
    pub family: String,
    pub publisher: String,
    pub display_name: String,
    /// The raw `PackageSignatureKind`: 0 none, 1 developer, 2 enterprise,
    /// 3 Store, 4 system.
    pub signature_kind: i32,
    pub development_mode: bool,
    /// `Package.Status.VerifyIsOK()`.
    pub status_ok: bool,
    pub installed_path: PathBuf,
    /// `Package.MutablePath`, when the package declares one.
    pub mutable_path: Option<PathBuf>,
    /// The effective, machine and user external locations that are set.
    pub external_paths: Vec<PathBuf>,
}

fn os_error(error: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(error.code().0)
}

fn text(value: windows::core::Result<HSTRING>) -> io::Result<String> {
    Ok(value.map_err(os_error)?.to_string_lossy())
}

fn optional_path(value: windows::core::Result<HSTRING>) -> io::Result<Option<PathBuf>> {
    let value = text(value)?;
    Ok((!value.is_empty()).then(|| PathBuf::from(value)))
}

/// Keep this process's multithreaded COM apartment alive for the rest of the
/// process, before the first package lookup.
///
/// The lookups run on threads that never initialize COM, such as the
/// package-name thread and the identity worker. Such a thread joins the
/// multithreaded apartment implicitly when another thread has opened it, but
/// holds no reference to it, and the `windows` crate then stores the package
/// manager's activation factory without taking one either. Other readers in
/// this crate open and close their own apartment around each call, so the
/// apartment can end while a lookup is still using it, and the process dies
/// with an access violation. Holding one apartment reference for good,
/// which the `windows` crate itself takes when a call finds no apartment at
/// all, keeps every lookup inside a live apartment. The usage cookie is
/// deliberately never released.
fn hold_multithreaded_apartment() -> io::Result<()> {
    static HELD: Mutex<bool> = Mutex::new(false);
    let mut held = HELD.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if !*held {
        let mut cookie = std::ptr::null_mut();
        // The cookie is a writable out-parameter; it is not used again.
        let status = unsafe { CoIncrementMTAUsage(&mut cookie) };
        if status < 0 {
            return Err(io::Error::from_raw_os_error(status));
        }
        *held = true;
    }
    Ok(())
}

fn package_manager() -> io::Result<PackageManager> {
    require_registered_class::<PackageManager>()
        .and_then(|()| PackageManager::new())
        .map_err(os_error)
}

/// Find the current user's registration of `full_name` and read its fields.
/// The lookup is by full name, never by family name.
pub fn current_user_package_registration(full_name: &str) -> io::Result<PackageRegistrationFacts> {
    if full_name.is_empty() || full_name.contains('\0') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    hold_multithreaded_apartment()?;
    let manager = package_manager()?;
    // An empty user SID names the calling user; no elevation is needed.
    let package = manager
        .FindPackageByUserSecurityIdPackageFullName(&HSTRING::new(), &HSTRING::from(full_name))
        .map_err(os_error)?;
    registration_facts(&package)
}

fn registration_facts(package: &Package) -> io::Result<PackageRegistrationFacts> {
    let id = package.Id().map_err(os_error)?;
    let external_paths = external_paths(package)?;
    Ok(PackageRegistrationFacts {
        full_name: text(id.FullName())?,
        family: text(id.FamilyName())?,
        publisher: text(id.Publisher())?,
        display_name: text(package.DisplayName())?,
        signature_kind: package.SignatureKind().map_err(os_error)?.0,
        development_mode: package.IsDevelopmentMode().map_err(os_error)?,
        status_ok: status_ok(package)?,
        installed_path: PathBuf::from(text(package.InstalledPath())?),
        mutable_path: optional_path(package.MutablePath())?,
        external_paths,
    })
}

/// Identity and health fields from Windows package registration, without reading
/// localized values from the package's files.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageRegistrationIdentity {
    pub name: String,
    pub full_name: String,
    pub family: String,
    pub publisher: String,
    pub signature_kind: i32,
    pub development_mode: bool,
    pub status_ok: bool,
    pub mutable_path: Option<PathBuf>,
    pub external_paths: Vec<PathBuf>,
}

fn registration_identity(package: &Package) -> io::Result<PackageRegistrationIdentity> {
    let id = package.Id().map_err(os_error)?;
    Ok(PackageRegistrationIdentity {
        name: text(id.Name())?,
        full_name: text(id.FullName())?,
        family: text(id.FamilyName())?,
        publisher: text(id.Publisher())?,
        signature_kind: package.SignatureKind().map_err(os_error)?.0,
        development_mode: package.IsDevelopmentMode().map_err(os_error)?,
        status_ok: status_ok(package)?,
        mutable_path: optional_path(package.MutablePath())?,
        external_paths: external_paths(package)?,
    })
}

fn status_ok(package: &Package) -> io::Result<bool> {
    package
        .Status()
        .and_then(|status| status.VerifyIsOK())
        .map_err(os_error)
}

fn external_paths(package: &Package) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for path in [
        package.EffectiveExternalPath(),
        package.MachineExternalPath(),
        package.UserExternalPath(),
    ] {
        paths.extend(optional_path(path)?);
    }
    Ok(paths)
}

/// The display names of the main packages registered to the current user,
/// skipping frameworks, resource packages and bundles. A package whose name
/// cannot be read is left out.
pub fn current_user_package_display_names() -> io::Result<Vec<String>> {
    hold_multithreaded_apartment()?;
    let manager = package_manager()?;
    let packages = manager
        .FindPackagesByUserSecurityId(&HSTRING::new())
        .map_err(os_error)?;
    let mut names = Vec::new();
    for package in &packages {
        let main = !package.IsFramework().unwrap_or(true)
            && !package.IsResourcePackage().unwrap_or(true)
            && !package.IsBundle().unwrap_or(true);
        if !main {
            continue;
        }
        if let Ok(name) = package.DisplayName() {
            let name = name.to_string_lossy();
            if !name.trim().is_empty() {
                names.push(name);
            }
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETTINGS_FAMILY: &str = "windows.immersivecontrolpanel_cw5n1h2txyewy";

    #[test]
    fn the_settings_registration_reads_as_a_system_package_under_the_windows_folder() {
        let Some(settings) = crate::registered_packages()
            .expect("read the packages registered to this user")
            .into_iter()
            .flatten()
            .find(|package| package.family.eq_ignore_ascii_case(SETTINGS_FAMILY))
        else {
            println!("Settings is not registered to this user; nothing to read");
            return;
        };
        let facts = current_user_package_registration(&settings.full_name)
            .expect("look the registration up by its full name");
        assert_eq!(facts.full_name, settings.full_name);
        assert!(facts.family.eq_ignore_ascii_case(SETTINGS_FAMILY));
        assert_eq!(facts.signature_kind, 4, "{facts:?}");
        assert!(!facts.development_mode);
        assert!(facts.status_ok);
        assert!(facts.external_paths.is_empty(), "{facts:?}");
        assert!(!facts.publisher.is_empty());
        let windows = crate::system_windows_directory().unwrap();
        let installed = facts.installed_path.to_string_lossy().to_lowercase();
        assert!(
            installed.starts_with(&format!("{}\\", windows.to_string_lossy().to_lowercase())),
            "{facts:?} not under {windows:?}"
        );
        assert!(current_user_package_display_names()
            .unwrap()
            .iter()
            .any(|name| !name.is_empty()));
    }

    #[test]
    fn an_unknown_full_name_is_an_error_not_a_registration() {
        assert!(
            current_user_package_registration("Not.A.Package_1.0.0.0_x64__0000000000000").is_err()
        );
        assert!(current_user_package_registration("").is_err());
    }

    /// The first lookup runs while another thread holds the process's only
    /// multithreaded apartment, which the lookup thread, never initializing
    /// COM itself, joins implicitly. That thread then keeps closing and
    /// reopening the apartment, as this crate's shortcut and package readers
    /// do around each of their calls, while lookups continue. Without a
    /// reference of its own, a lookup can be in the middle of a call when the
    /// apartment ends under it; the lookups must all still succeed. Run alone
    /// to see a failure: another test that already holds the apartment hides
    /// it.
    #[test]
    fn package_lookups_survive_another_thread_closing_the_apartment() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{mpsc, Arc};
        use windows_sys::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED,
        };
        let enter = || unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) };
        let (entered, apartment) = mpsc::channel();
        let (first_done, first) = mpsc::channel::<()>();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let cycler = std::thread::spawn(move || {
            // A null reserved pointer and a valid flag; every successful
            // initialization below is balanced by one CoUninitialize.
            let mut status = enter();
            entered.send(status).unwrap();
            let _ = first.recv();
            let mut cycles = 0;
            while !stopped.load(Ordering::Relaxed) {
                if status >= 0 {
                    unsafe { CoUninitialize() };
                }
                status = enter();
                cycles += 1;
            }
            if status >= 0 {
                unsafe { CoUninitialize() };
            }
            cycles
        });
        assert!(apartment.recv().unwrap() >= 0);
        let lookups = std::thread::spawn(move || {
            let first = current_user_package_display_names().map(|names| names.len());
            first_done.send(()).unwrap();
            let mut counts = vec![first];
            for _ in 0..20 {
                counts.push(current_user_package_display_names().map(|names| names.len()));
            }
            counts
        })
        .join();
        stop.store(true, Ordering::Relaxed);
        let cycles = cycler.join().unwrap();
        let counts = lookups.expect("the lookup thread panicked");
        println!("apartment cycles during the lookups: {cycles}");
        for count in counts {
            count.expect("a lookup while another thread closed the apartment");
        }
    }
}
