//! Decide whether a running Windows packaged app may be read and acted on.
//!
//! The readings come from the Windows seam crate; the order of the checks and
//! the refusal each failure maps to live here, so every host tests them. A
//! process that has a package identity is either verified here or refused:
//! it never falls back to the classic executable identity.
//!
//! A packaged app is trusted through Windows' own install records: the
//! package identity Windows reports for the running process, the current
//! user's registration of that package, and the name Windows recorded for the
//! program when the process started. Its install files are never read: Windows
//! keeps the Store's `WindowsApps` folder unreadable to ordinary programs, and
//! lets them open the program only for its attributes. Only a package that
//! the Microsoft Store or Windows itself signed is accepted, so a program
//! running as the person can't have registered it under a lookalike name.
//! Registration alone is not enough, though: Windows lets any program be
//! started under an installed package's identity, so the running program must
//! also lie inside the package's install folder. `installed_program` explains
//! why that is decided on kernel names and never on drive paths.
use super::installed_program::{on_local_volume, plain_drive_folder, ProgramNames};
use super::Principal;

/// `Windows.ApplicationModel.PackageSignatureKind.Store`.
pub const SIGNATURE_KIND_STORE: i32 = 3;
/// `Windows.ApplicationModel.PackageSignatureKind.System`.
pub const SIGNATURE_KIND_SYSTEM: i32 = 4;

/// The top window class of a frame that `ApplicationFrameHost.exe` draws
/// around a UWP app.
pub const FRAME_CLASS: &str = "ApplicationFrameWindow";
/// The class of the app's own content window inside such a frame.
pub const CORE_WINDOW_CLASS: &str = "Windows.UI.Core.CoreWindow";
/// The program that draws those frames, in the Windows `System32` folder. Any
/// program can create a window of the frame's class and place another app's
/// content window inside it, so a frame is attributed to the app it shows only
/// when this program owns the frame.
pub const FRAME_HOST_IMAGE: &str = "ApplicationFrameHost.exe";

/// Why a packaged app that was found running cannot be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageRefusal {
    /// Neither the Microsoft Store nor Windows signed the package, or it is a
    /// developer-mode registration.
    NotStoreSigned,
    /// The package declares files outside its install folder: a sparse
    /// package, or one whose files a separate installer placed elsewhere.
    ExternalLocation,
    /// The package declares a mutable folder: a copy of its files that
    /// programs running as the person can change.
    FilesWritable,
    /// Windows reports the package as tampered, modified or otherwise unhealthy.
    StatusBad,
    /// The running program is not inside the package's install folder: a
    /// program started under the package's identity, for example with
    /// `Invoke-CommandInDesktopPackage`, that is not the package's own code.
    /// The agent sees the same reason and remedy as [`Self::ExternalLocation`]:
    /// both say the app runs from files outside the protected app folders.
    ImageOutsidePackage,
}

impl PackageRefusal {
    /// The `detail.reason` word a refused call carries.
    pub fn reason(self) -> &'static str {
        match self {
            Self::NotStoreSigned => "package_not_store_signed",
            Self::ExternalLocation | Self::ImageOutsidePackage => "package_external_location",
            Self::FilesWritable => "package_files_writable",
            Self::StatusBad => "package_status_bad",
        }
    }

    /// What the agent reads alongside the reason.
    pub fn remedy(self) -> &'static str {
        match self {
            Self::NotStoreSigned => "this Windows packaged app is not signed by the Microsoft Store or Windows (for example a developer-mode or sideloaded app), so it can't be used; nothing was done",
            Self::ExternalLocation | Self::ImageOutsidePackage => "this Windows packaged app runs from files outside the protected app folders, so it can't be used; nothing was done",
            Self::FilesWritable => "this Windows packaged app keeps a copy of its files that programs running as the person can change, so it can't be used; nothing was done",
            Self::StatusBad => "Windows reports this packaged app as damaged or modified, so it can't be used; nothing was done. Repairing or reinstalling it may help",
        }
    }
}

/// Every way the package check can end without a verified package.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageCheckError {
    /// A named refusal for a package that was read in full up to that check.
    Refused(PackageRefusal),
    /// A reading failed or was inconsistent.
    Unreadable,
    /// The process exited or was replaced while it was being read.
    ProcessChanged,
    /// The call's time ran out before the check finished.
    Deadline,
}

/// The package claims read from the retained process handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandlePackage {
    /// `GetPackageFullName` on the handle.
    pub full_name: String,
    /// `GetApplicationUserModelId` on the handle: `<family>!<application>`.
    pub application_user_model_id: String,
}

/// The current user's registration of the package, found by the full name
/// read from the handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Registration {
    pub full_name: String,
    pub family: String,
    /// The signer's subject, as the registration records it.
    pub publisher: String,
    /// Windows can read this from the package's files through the session's own
    /// drive letters, so another program may have written it. It is only ever
    /// shown or matched as a name, never trusted.
    pub display_name: String,
    /// The raw `PackageSignatureKind` value.
    pub signature_kind: i32,
    pub development_mode: bool,
    /// `Package.Status.VerifyIsOK()`.
    pub status_ok: bool,
    /// The package declares an external location (a sparse package, or one
    /// whose files a separate installer placed elsewhere).
    pub external_location: bool,
    /// The package declares a mutable location (`MutablePath`).
    pub mutable_location: bool,
    /// `Package.InstalledPath`: the folder Windows installed the package to.
    pub installed_path: String,
}

/// The readings the package check takes, in the order it needs them. A
/// check that refuses stops before the next reading is taken. Every reading of
/// the process comes from one handle, and none reads the package's files.
pub trait PackageReads {
    /// The process start time from the retained handle.
    fn start_time(&mut self) -> Result<u64, PackageCheckError>;
    /// `GetPackageFullName` and `GetApplicationUserModelId` on the retained
    /// handle. `None` for a process without a package identity.
    fn handle_package(&mut self) -> Result<Option<HandlePackage>, PackageCheckError>;
    /// The current user's registration of `full_name`, from Windows'
    /// package manager.
    fn registration(&mut self, full_name: &str) -> Result<Registration, PackageCheckError>;
    /// The name Windows recorded for the program when the process started,
    /// from the retained handle: `\Device\HarddiskVolumeN\...`.
    fn start_name(&mut self) -> Result<String, PackageCheckError>;
    /// Open `folder` through the machine-wide drive letters and the program by
    /// `start`, both for attributes only, and hand their final names to
    /// `compare` while both are still open.
    fn compare_program(
        &mut self,
        folder: &str,
        start: &str,
        compare: fn(&ProgramNames) -> Option<String>,
    ) -> Result<Option<String>, PackageCheckError>;
    /// Confirm that the console's signed-in person is the one this process
    /// runs for, the same logon check every app's identity read takes.
    fn console_logon(&mut self) -> Result<(), PackageCheckError>;
}

/// A package that passed every check, with what its approval binds to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedPackage {
    /// `win-package:<family>!<application>`.
    pub principal: Principal,
    pub publisher: String,
    /// The registration's display name, which is not trusted, or the package's
    /// name when that is empty.
    pub display_name: String,
    pub signature_kind: i32,
    /// The running program, as a path below the registered install folder.
    pub image_path: String,
    /// The process start time the whole check saw.
    pub generation: u64,
}

fn split_application_user_model_id(value: &str) -> Option<(&str, &str)> {
    let (family, application) = value.split_once('!')?;
    (!family.is_empty() && !application.is_empty() && !application.contains('!'))
        .then_some((family, application))
}

/// The family name a package full name belongs to. A full name is
/// `<name>_<version>_<architecture>_<resource id>_<publisher id>` and its
/// family is `<name>_<publisher id>`; package names never contain `_`.
fn full_name_family(full_name: &str) -> Option<String> {
    let parts: Vec<&str> = full_name.split('_').collect();
    let [name, version, architecture, _resource, publisher_id] = parts.as_slice() else {
        return None;
    };
    [name, version, architecture, publisher_id]
        .iter()
        .all(|part| !part.is_empty())
        .then(|| format!("{name}_{publisher_id}"))
}

/// The package's name in its family name, `<name>_<publisher id>`.
pub fn package_name(family: &str) -> &str {
    family.split_once('_').map_or(family, |(name, _)| name)
}

/// The path of the running program when it lies inside the package's install
/// folder. Windows gives any program the package's identity when it is started
/// inside the package (for example with `Invoke-CommandInDesktopPackage`), so
/// the identity alone does not prove that the package's own code is running.
/// Only the registered install folder counts.
fn program_in_package<R: PackageReads>(
    reads: &mut R,
    registration: &Registration,
) -> Result<Option<String>, PackageCheckError> {
    let folder =
        plain_drive_folder(&registration.installed_path).ok_or(PackageCheckError::Unreadable)?;
    let start = reads.start_name()?;
    if !on_local_volume(&start) {
        return Ok(None);
    }
    let below = reads.compare_program(folder, &start, |names| {
        names.path_below_folder().map(str::to_owned)
    })?;
    Ok(below.map(|below| format!(r"{folder}\{below}")))
}

/// A process proven to run the installed package it claims.
struct ProvenPackage {
    generation: u64,
    handle: HandlePackage,
    family: String,
    application: String,
    registration: Registration,
    image_path: String,
}

/// Prove that the process runs the installed package it claims to be:
///
/// 1. the package identity from the retained handle, with the start time read
///    before and after it; the family the application id names must be the
///    full name's own family, publisher id included;
/// 2. the current user's registration of that full name: signed by the Store
///    or Windows and not a developer-mode registration, a healthy status, no
///    external location and no mutable folder;
/// 3. the running program inside the registration's install folder.
fn prove_package<R: PackageReads>(
    reads: &mut R,
) -> Result<Option<ProvenPackage>, PackageCheckError> {
    use PackageCheckError::{ProcessChanged, Refused, Unreadable};

    // 1. Identity from the handle, bracketed by the start time.
    let generation = reads.start_time()?;
    let Some(handle) = reads.handle_package()? else {
        return Ok(None);
    };
    if reads.start_time()? != generation {
        return Err(ProcessChanged);
    }
    let (family, application) =
        split_application_user_model_id(&handle.application_user_model_id).ok_or(Unreadable)?;
    if !full_name_family(&handle.full_name).is_some_and(|own| own.eq_ignore_ascii_case(family)) {
        return Err(Unreadable);
    }

    // 2. The registration the full name names, as Windows records it.
    let registration = reads.registration(&handle.full_name)?;
    if !registration
        .full_name
        .eq_ignore_ascii_case(&handle.full_name)
        || !registration.family.eq_ignore_ascii_case(family)
    {
        return Err(Unreadable);
    }
    if !matches!(
        registration.signature_kind,
        SIGNATURE_KIND_STORE | SIGNATURE_KIND_SYSTEM
    ) || registration.development_mode
    {
        return Err(Refused(PackageRefusal::NotStoreSigned));
    }
    if !registration.status_ok {
        return Err(Refused(PackageRefusal::StatusBad));
    }
    if registration.external_location {
        return Err(Refused(PackageRefusal::ExternalLocation));
    }
    // The running image may be the person-writable copy, and telling which
    // would mean reading the folder, so any declared mutable folder refuses.
    if registration.mutable_location {
        return Err(Refused(PackageRefusal::FilesWritable));
    }

    // 3. The program that runs is the package's own.
    let Some(image_path) = program_in_package(reads, &registration)? else {
        return Err(Refused(PackageRefusal::ImageOutsidePackage));
    };
    let (family, application) = (family.to_owned(), application.to_owned());
    Ok(Some(ProvenPackage {
        generation,
        handle,
        family,
        application,
        registration,
        image_path,
    }))
}

/// The same process, still running the same program of the same package. Read
/// last, on the handle the proof was made on.
fn require_unchanged<R: PackageReads>(
    reads: &mut R,
    proven: &ProvenPackage,
) -> Result<(), PackageCheckError> {
    if program_in_package(reads, &proven.registration)?.as_ref() != Some(&proven.image_path)
        || reads.handle_package()?.as_ref() != Some(&proven.handle)
        || reads.start_time()? != proven.generation
    {
        return Err(PackageCheckError::ProcessChanged);
    }
    Ok(())
}

/// Verify a packaged process from Windows' own records: the proof that it runs
/// the installed package it claims, the publisher, which the approval binds
/// together with the family, and the console logon. Then the process is read
/// again and must be unchanged, so the process that was checked is the one
/// that is named.
///
/// The family and publisher, never the display name, are what an approval
/// is later matched against. Every action re-reads the process through this
/// check. `Ok(None)` means the process has no package identity at all.
pub fn verify_package<R: PackageReads>(
    reads: &mut R,
) -> Result<Option<VerifiedPackage>, PackageCheckError> {
    let Some(proven) = prove_package(reads)? else {
        return Ok(None);
    };
    // The publisher is part of the identity.
    if proven.registration.publisher.trim().is_empty() {
        return Err(PackageCheckError::Unreadable);
    }
    reads.console_logon()?;
    require_unchanged(reads, &proven)?;
    let display_name = if proven.registration.display_name.trim().is_empty() {
        package_name(&proven.family).to_owned()
    } else {
        proven.registration.display_name.clone()
    };
    let ProvenPackage {
        generation,
        family,
        application,
        registration,
        image_path,
        ..
    } = proven;
    Ok(Some(VerifiedPackage {
        principal: Principal::Packaged {
            family,
            application,
        },
        publisher: registration.publisher,
        display_name,
        signature_kind: registration.signature_kind,
        image_path,
        generation,
    }))
}

/// Prove the program again on the handle an action holds, right before the
/// action. The approval was already matched against [`verify_package`]; this
/// ties the process that is about to be acted on to the same proof. A process
/// without a package identity has nothing to prove here.
pub fn reprove_package<R: PackageReads>(reads: &mut R) -> Result<(), PackageCheckError> {
    match prove_package(reads)? {
        Some(proven) => require_unchanged(reads, &proven),
        None => Ok(()),
    }
}

/// The package principal a handle claims, for naming a refused package. It
/// identifies nothing on its own and never becomes a grant.
pub fn claimed_principal(handle: &HandlePackage) -> Option<Principal> {
    let (family, application) = split_application_user_model_id(&handle.application_user_model_id)?;
    Some(Principal::Packaged {
        family: family.to_owned(),
        application: application.to_owned(),
    })
}

/// One direct child window of a frame: its number, owner and class.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChildWindow {
    pub number: u32,
    pub pid: u32,
    pub tid: u32,
    pub class: String,
}

/// The content window a frame hosts: its single direct `CoreWindow` child,
/// owned by a process other than the frame's own host. A frame with no such
/// child, or with more than one, has no content owner.
pub fn frame_content(frame_pid: u32, children: &[ChildWindow]) -> Option<&ChildWindow> {
    let mut content = children
        .iter()
        .filter(|child| child.class == CORE_WINDOW_CLASS);
    let child = content.next()?;
    if content.next().is_some() || child.pid == 0 || child.tid == 0 || child.pid == frame_pid {
        return None;
    }
    Some(child)
}

#[cfg(test)]
#[path = "packaged_tests.rs"]
mod tests;
