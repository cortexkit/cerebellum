//! Decide whether a running Windows packaged app may be read and acted on.
//!
//! The readings come from the Windows seam crate; the order of the checks and
//! the refusal each failure maps to live here, so every host tests them. A
//! process that has a package identity is either verified here or refused:
//! it never falls back to the classic executable identity.
//!
//! A packaged app is trusted through Windows' own install records: the
//! package identity Windows reports for the running process, the current
//! user's registration of that package, and the path of the program the
//! process runs. Its install files are never opened: Windows keeps the
//! Store's `WindowsApps` folder unreadable to ordinary programs. Only a
//! package that the Microsoft Store or Windows itself signed is accepted, so
//! a program running as the person can't have registered it under a
//! lookalike name. Registration alone is not enough, though: Windows lets
//! any program be started under an installed package's identity, so the
//! running program must also lie inside the package's install folder.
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
/// The program that draws those frames, in the Windows `System32` folder.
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
    pub display_name: String,
    pub publisher_display_name: String,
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
    /// `Package.EffectivePath`, when Windows reports one.
    pub effective_path: Option<String>,
}

/// The readings the package check takes, in the order it needs them. A
/// check that refuses stops before the next reading is taken. None of them
/// reads the package's install files.
pub trait PackageReads {
    /// The process start time from the retained handle.
    fn start_time(&mut self) -> Result<u64, PackageCheckError>;
    /// `GetPackageFullName` and `GetApplicationUserModelId` on the retained
    /// handle. `None` for a process without a package identity.
    fn handle_package(&mut self) -> Result<Option<HandlePackage>, PackageCheckError>;
    /// The current user's registration of `full_name`, from Windows'
    /// package manager.
    fn registration(&mut self, full_name: &str) -> Result<Registration, PackageCheckError>;
    /// `QueryFullProcessImageNameW` on the retained handle: the path of the
    /// program the process runs.
    fn image_path(&mut self) -> Result<String, PackageCheckError>;
    /// The long form of `path`, with every 8.3 short name replaced by its
    /// long name. Asked only for a path with a name that may be a short
    /// name.
    fn long_path(&mut self, path: &str) -> Result<String, PackageCheckError>;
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
    pub display_name: String,
    pub publisher_display_name: String,
    pub signature_kind: i32,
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

/// An absolute path on a drive letter, as the names a folder comparison
/// needs.
#[derive(Clone, Debug, Eq, PartialEq)]
struct DrivePath {
    /// The drive letter, upper-cased.
    drive: char,
    /// Every name after the drive's root, without empty names, so a trailing
    /// separator or a doubled one changes nothing.
    names: Vec<String>,
}

impl DrivePath {
    /// Read `C:\…`, `\\?\C:\…` or `\??\C:\…`; the last two name the same file
    /// as the first. Anything else (a UNC share, a device path, a relative
    /// path, `.` or `..` names, `/` separators, or text a lossy conversion
    /// replaced) is not compared at all, so it can never match.
    fn parse(path: &str) -> Option<Self> {
        let rest = path
            .strip_prefix(r"\\?\")
            .or_else(|| path.strip_prefix(r"\??\"))
            .unwrap_or(path);
        let mut chars = rest.chars();
        let drive = chars.next().filter(char::is_ascii_alphabetic)?;
        let rest = chars.as_str().strip_prefix(":\\")?;
        if rest.contains(['/', '\u{FFFD}', '\0']) {
            return None;
        }
        let names: Vec<String> = rest
            .split('\\')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        if names.iter().any(|name| name == "." || name == "..") {
            return None;
        }
        Some(Self {
            drive: drive.to_ascii_uppercase(),
            names,
        })
    }

    /// The plain DOS spelling, for the long-name reading.
    fn dos(&self) -> String {
        let mut path = format!("{}:", self.drive);
        for name in &self.names {
            path.push('\\');
            path.push_str(name);
        }
        if self.names.is_empty() {
            path.push('\\');
        }
        path
    }

    /// Whether `self` is a file or folder strictly inside `folder`. Names are
    /// compared whole, so `…\App` never contains `…\AppEvil\x.exe`. Case is
    /// folded for ASCII letters only: folding more than Windows does could
    /// make two different folders equal, while folding less can only refuse.
    fn inside(&self, folder: &Self) -> bool {
        self.drive == folder.drive
            && !folder.names.is_empty()
            && self.names.len() > folder.names.len()
            && folder
                .names
                .iter()
                .zip(&self.names)
                .all(|(folder, name)| folder.eq_ignore_ascii_case(name))
    }
}

/// `path` read as a drive path, with any 8.3 short names replaced by their
/// long names. Only a name with a `~` can be a short name Windows made up,
/// so a path without one is taken as it is and nothing more is read.
fn long_drive_path<R: PackageReads>(
    reads: &mut R,
    path: &str,
) -> Result<Option<DrivePath>, PackageCheckError> {
    let Some(parsed) = DrivePath::parse(path) else {
        return Ok(None);
    };
    if !parsed.names.iter().any(|name| name.contains('~')) {
        return Ok(Some(parsed));
    }
    Ok(DrivePath::parse(&reads.long_path(&parsed.dos())?))
}

/// Whether the running program lies inside the package's install folder or
/// the folder Windows runs it from. Windows gives any program the package's
/// identity when it is started inside the package (for example with
/// `Invoke-CommandInDesktopPackage`), so the identity alone does not prove
/// that the package's own code is running. Both paths are Windows' own
/// records; no file is opened.
fn image_inside_package<R: PackageReads>(
    reads: &mut R,
    registration: &Registration,
) -> Result<bool, PackageCheckError> {
    let image = reads.image_path()?;
    let installed = long_drive_path(reads, &registration.installed_path)?
        .filter(|folder| !folder.names.is_empty())
        .ok_or(PackageCheckError::Unreadable)?;
    let mut folders = vec![installed];
    if let Some(effective) = registration.effective_path.as_deref() {
        folders.extend(long_drive_path(reads, effective)?);
    }
    let Some(image) = long_drive_path(reads, &image)? else {
        return Ok(false);
    };
    Ok(folders.iter().any(|folder| image.inside(folder)))
}

/// Verify a packaged process from Windows' own records, in the approved
/// order:
///
/// 1. the package identity from the retained handle, with the start time read
///    before and after it; the family the application id names must be the
///    full name's own family, publisher id included;
/// 2. the current user's registration of that full name: signed by the Store
///    or Windows and not a developer-mode registration, a healthy status, no
///    external location and no mutable folder; and the running program
///    inside the registration's install folder;
/// 3. the publisher, which the approval binds together with the family;
/// 4. the console logon;
/// 5. the handle's package identity read again and unchanged, and the same
///    start time, so the process that was checked is the one acted on.
///
/// The family and publisher, never the display name, are what an approval
/// is later matched against. Every action re-reads the process through this
/// check. `Ok(None)` means the process has no package identity at all.
pub fn verify_package<R: PackageReads>(
    reads: &mut R,
) -> Result<Option<VerifiedPackage>, PackageCheckError> {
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
    if !image_inside_package(reads, &registration)? {
        return Err(Refused(PackageRefusal::ImageOutsidePackage));
    }

    // 3. The publisher is part of the identity.
    if registration.publisher.trim().is_empty() {
        return Err(Unreadable);
    }

    // 4. The console logon.
    reads.console_logon()?;

    // 5. The same process, still with the same package identity.
    if reads.handle_package()?.as_ref() != Some(&handle) {
        return Err(ProcessChanged);
    }
    if reads.start_time()? != generation {
        return Err(ProcessChanged);
    }
    Ok(Some(VerifiedPackage {
        principal: Principal::Packaged {
            family: family.to_owned(),
            application: application.to_owned(),
        },
        publisher: registration.publisher,
        display_name: registration.display_name,
        publisher_display_name: registration.publisher_display_name,
        signature_kind: registration.signature_kind,
        generation,
    }))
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

/// Whether `image` is Windows' own frame host,
/// `<windows_directory>\System32\ApplicationFrameHost.exe`. Any program can
/// create a window of the frame's class and place another app's content
/// window inside it, so a frame is attributed to the app it shows only when
/// this program owns the frame.
pub fn frame_host_image(image: &str, windows_directory: &str) -> bool {
    let (Some(image), Some(windows)) =
        (DrivePath::parse(image), DrivePath::parse(windows_directory))
    else {
        return false;
    };
    let depth = windows.names.len();
    image.names.len() == depth + 2
        && image.inside(&windows)
        && image.names[depth].eq_ignore_ascii_case("System32")
        && image.names[depth + 1].eq_ignore_ascii_case(FRAME_HOST_IMAGE)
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
