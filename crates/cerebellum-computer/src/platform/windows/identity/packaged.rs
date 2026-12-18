//! Decide whether a running Windows packaged app may be read and acted on.
//!
//! The readings come from the Windows seam crate; the order of the checks and
//! the refusal each failure maps to live here, so every host tests them. A
//! process that has a package identity is either verified here or refused:
//! it never falls back to the classic executable identity.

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

/// Why a packaged app that was found running cannot be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageRefusal {
    /// Neither the Microsoft Store nor Windows signed the package, or it is a
    /// developer-mode registration.
    NotStoreSigned,
    /// The package's files, or the program itself, live outside the protected
    /// package folders.
    ExternalLocation,
    /// Programs running as the person can change the package's files.
    FilesWritable,
    /// Windows reports the package as tampered, modified or otherwise unhealthy.
    StatusBad,
    /// Windows denied the reads that check the package's files: their
    /// identity, the program image, or their access rules.
    FilesUnreadable,
}

impl PackageRefusal {
    /// The `detail.reason` word a refused call carries.
    pub fn reason(self) -> &'static str {
        match self {
            Self::NotStoreSigned => "package_not_store_signed",
            Self::ExternalLocation => "package_external_location",
            Self::FilesWritable => "package_files_writable",
            Self::StatusBad => "package_status_bad",
            Self::FilesUnreadable => "package_files_unreadable",
        }
    }

    /// What the agent reads alongside the reason.
    pub fn remedy(self) -> &'static str {
        match self {
            Self::NotStoreSigned => "this Windows packaged app is not signed by the Microsoft Store or Windows (for example a developer-mode or sideloaded app), so it can't be used; nothing was done",
            Self::ExternalLocation => "this Windows packaged app runs from files outside the protected app folders, so it can't be used; nothing was done",
            Self::FilesWritable => "programs running as the person can change this Windows packaged app's files, so it can't be used; nothing was done",
            Self::StatusBad => "Windows reports this packaged app as damaged or modified, so it can't be used; nothing was done. Repairing or reinstalling it may help",
            Self::FilesUnreadable => "Windows did not let Browser and Computer Use check this packaged app's files, so it can't be used; nothing was done",
        }
    }
}

/// `ERROR_ACCESS_DENIED`.
const ACCESS_DENIED: i32 = 5;

/// How a failed read of the package's files ends the check: a denied open
/// is its own refusal, so the person can tell it from a reading that broke.
pub fn file_read_error(raw_os_error: Option<i32>) -> PackageCheckError {
    if raw_os_error == Some(ACCESS_DENIED) {
        PackageCheckError::Refused(PackageRefusal::FilesUnreadable)
    } else {
        PackageCheckError::Unreadable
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
}

/// Directory identities, each read from an opened handle. `Id` is the
/// file identity (volume and file number); names are never compared.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Location<Id> {
    /// The package roots: the `WindowsApps` folder of each package volume,
    /// `%SystemRoot%\SystemApps` and `%SystemRoot%`.
    pub roots: Vec<Id>,
    /// Every package root was read. When one was not, an install directory
    /// under none of the others is unproven rather than external.
    pub roots_complete: bool,
    /// The install directory's chain, the volume root first and the install
    /// directory last.
    pub install_chain: Vec<Id>,
    /// The directories that hold the process image, the volume root first and
    /// the image's own folder last, walked from the image held open.
    pub image_chain: Vec<Id>,
    /// The mutable directory, read only for a package that declares one.
    pub mutable_directory: Option<Id>,
}

/// The readings the package check takes, in the order it needs them. A
/// check that refuses stops before the next reading is taken.
pub trait PackageReads {
    type Id: Eq;
    /// The process start time from the retained handle.
    fn start_time(&mut self) -> Result<u64, PackageCheckError>;
    /// `None` for a process without a package identity.
    fn handle_package(&mut self) -> Result<Option<HandlePackage>, PackageCheckError>;
    fn registration(&mut self, full_name: &str) -> Result<Registration, PackageCheckError>;
    fn location(
        &mut self,
        registration: &Registration,
    ) -> Result<Location<Self::Id>, PackageCheckError>;
    /// The session-writability check over the image, every folder that holds
    /// it, and the install directory, which sits at `install_index` in the
    /// image chain. `true` means the person's programs can change them.
    fn files_writable(&mut self, install_index: usize) -> Result<bool, PackageCheckError>;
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

/// Verify a packaged process, in the approved order:
///
/// 1. the package identity from the retained handle, with the start time read
///    before and after it;
/// 2. the registration's signature kind (Store or System), developer mode and
///    status;
/// 3. the install directory under a package root, with no external location;
/// 4. the image inside the install directory, outside any mutable location,
///    and none of those folders writable by the session;
/// 5. the publisher as part of the identity.
///
/// `Ok(None)` means the process has no package identity at all.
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

    // 2. Signature kind and status, from the registration the full name names.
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

    // 3. The install directory under a package root.
    if registration.external_location {
        return Err(Refused(PackageRefusal::ExternalLocation));
    }
    let location = reads.location(&registration)?;
    let Some((_install, install_ancestors)) = location.install_chain.split_last() else {
        return Err(Unreadable);
    };
    if !location
        .roots
        .iter()
        .any(|root| install_ancestors.contains(root))
    {
        return Err(if location.roots_complete {
            Refused(PackageRefusal::ExternalLocation)
        } else {
            Unreadable
        });
    }

    // 4. The image inside the install directory, and the folders unwritable.
    if !location.image_chain.starts_with(&location.install_chain) {
        return Err(Refused(PackageRefusal::ExternalLocation));
    }
    if registration.mutable_location {
        let mutable = location.mutable_directory.as_ref().ok_or(Unreadable)?;
        if location.image_chain.contains(mutable) {
            return Err(Refused(PackageRefusal::FilesWritable));
        }
    }
    if reads.files_writable(location.install_chain.len() - 1)? {
        return Err(Refused(PackageRefusal::FilesWritable));
    }

    // 5. The publisher is part of the identity.
    if registration.publisher.trim().is_empty() {
        return Err(Unreadable);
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
    let (family, application) =
        split_application_user_model_id(&handle.application_user_model_id)?;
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
