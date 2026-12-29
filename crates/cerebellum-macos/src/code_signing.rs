//! Raw code-signing readings for a running process.
//!
//! An application's bundle identifier is a claim the application makes about
//! itself: any program can put any identifier in its Info.plist. Its code
//! signature is not, because only the holder of the signing key can produce
//! one that validates. These readings let a caller record which signer a
//! person approved, and later ask whether the process in front of it is still
//! signed by that signer. Whether a reading admits anything is decided by the
//! platform-neutral caller, never here.
//!
//! Every call is an in-process Security.framework call, not a subprocess. The
//! timed entry points use a helper thread with an explicit wait bound: the
//! framework reads the executable from disk to validate it, and a process
//! whose image sits on a stalled network volume would otherwise hold the
//! caller for as long as the volume stays stalled. When the bound passes, the
//! caller is answered with [`CodeSigningError::TimedOut`] and the helper thread
//! is left to finish and discard its result on its own.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use objc2_core_foundation::{CFNumber, CFNumberType, CFRetained, CFString, CFURLPathStyle, CFURL};

type CfTypeRef = *const c_void;
type CfDictionaryRef = *const c_void;
type CfStringRef = *const c_void;
type SecCodeRef = *const c_void;
type SecRequirementRef = *const c_void;

/// `kSecCSInternalInformation`: adds the signature flags to the dictionary.
const SEC_CS_INTERNAL_INFORMATION: u32 = 1 << 0;
/// `kSecCSSigningInformation`: adds the Team ID to the dictionary.
const SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;
/// `kSecCSCheckAllArchitectures`: validate every slice instead of the native one.
const SEC_CS_CHECK_ALL_ARCHITECTURES: u32 = 1 << 0;
/// `kSecCodeSignatureAdhoc`: signed without a certificate, so the signature
/// names the exact code (its cdhash) and no signer.
const SEC_CODE_SIGNATURE_ADHOC: u32 = 0x0002;
/// `errSecCSUnsigned`: the code carries no signature at all.
const ERR_SEC_CS_UNSIGNED: i32 = -67062;
/// `errSecCSNoSuchCode`: no running code answers to the pid, normally because
/// the process exited between being resolved and being read.
const ERR_SEC_CS_NO_SUCH_CODE: i32 = -67065;

#[repr(C)]
struct CfDictionaryKeyCallbacks {
    version: isize,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
    equal: *const c_void,
    hash: *const c_void,
}

#[repr(C)]
struct CfDictionaryValueCallbacks {
    version: isize,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
    equal: *const c_void,
}

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecGuestAttributePid: CfStringRef;
    static kSecGuestAttributeAudit: CfStringRef;
    static kSecCodeInfoIdentifier: CfStringRef;
    static kSecCodeInfoTeamIdentifier: CfStringRef;
    static kSecCodeInfoFlags: CfStringRef;
    static kSecCodeInfoCertificates: CfStringRef;
    static kSecCodeInfoMainExecutable: CfStringRef;

    fn SecStaticCodeCreateWithPath(path: CfTypeRef, flags: u32, code: *mut SecCodeRef) -> i32;
    fn SecStaticCodeCheckValidity(
        code: SecCodeRef,
        flags: u32,
        requirement: SecRequirementRef,
    ) -> i32;
    fn SecCodeCopyGuestWithAttributes(
        host: SecCodeRef,
        attributes: CfDictionaryRef,
        flags: u32,
        guest: *mut SecCodeRef,
    ) -> i32;
    fn SecCodeCopySigningInformation(
        code: SecCodeRef,
        flags: u32,
        information: *mut CfDictionaryRef,
    ) -> i32;
    fn SecCodeCopyDesignatedRequirement(
        code: SecCodeRef,
        flags: u32,
        requirement: *mut SecRequirementRef,
    ) -> i32;
    fn SecRequirementCopyString(
        requirement: SecRequirementRef,
        flags: u32,
        text: *mut CfStringRef,
    ) -> i32;
    fn SecRequirementCreateWithString(
        text: CfStringRef,
        flags: u32,
        requirement: *mut SecRequirementRef,
    ) -> i32;
    fn SecCodeCheckValidity(code: SecCodeRef, flags: u32, requirement: SecRequirementRef) -> i32;
    fn SecCertificateGetTypeID() -> usize;
    fn SecCertificateCopyData(certificate: CfTypeRef) -> CfTypeRef;
    fn SecCertificateCopyCommonName(certificate: CfTypeRef, common_name: *mut CfStringRef) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeDictionaryKeyCallBacks: CfDictionaryKeyCallbacks;
    static kCFTypeDictionaryValueCallBacks: CfDictionaryValueCallbacks;

    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        count: isize,
        key_callbacks: *const CfDictionaryKeyCallbacks,
        value_callbacks: *const CfDictionaryValueCallbacks,
    ) -> CfDictionaryRef;
    fn CFDictionaryGetValue(dictionary: CfDictionaryRef, key: *const c_void) -> CfTypeRef;
    fn CFGetTypeID(value: CfTypeRef) -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFArrayGetCount(array: CfTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CfTypeRef, index: isize) -> CfTypeRef;
    fn CFDataGetLength(data: CfTypeRef) -> isize;
    fn CFDataGetBytePtr(data: CfTypeRef) -> *const u8;
    fn CFRelease(value: CfTypeRef);
    fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize) -> CfTypeRef;
    fn CFURLCopyFileSystemPath(url: CfTypeRef, style: CFURLPathStyle) -> CfStringRef;
}

extern "C" {
    fn CC_SHA1(data: *const c_void, len: u32, digest: *mut u8) -> *mut u8;
}

/// A framework object this module owns one reference to, released on drop so
/// that no early return can leak it.
struct Owned(CfTypeRef);

impl Owned {
    /// Take ownership of a reference a Create or Copy call returned, or `None`
    /// when the call returned nothing.
    fn adopt(value: CfTypeRef) -> Option<Self> {
        // Lazily, so that a null is never wrapped: dropping a wrapped null
        // would release it.
        (!value.is_null()).then(|| Self(value))
    }

    fn get(&self) -> CfTypeRef {
        self.0
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the pointer is non-null and this value holds exactly one
        // reference to it, taken from a Create or Copy call.
        unsafe { CFRelease(self.0) };
    }
}

/// What the running code's signature says about who produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeSigningIdentity {
    /// Whether the code carries a signature at all.
    pub signed: bool,
    /// Whether the signature is ad hoc: made without a certificate, so it
    /// names this exact build and no signer.
    pub ad_hoc: bool,
    /// The Apple Developer Team ID of the signing certificate. Absent for
    /// unsigned and ad-hoc code, and for Apple's own platform binaries, which
    /// are signed by Apple rather than by a team.
    pub team_id: Option<String>,
    /// The designated requirement in its text form: the rule any later build
    /// must satisfy to count as the same program. Absent only for unsigned
    /// code, which has no signature to state one.
    pub designated_requirement: Option<String>,
    /// The common name of the certificate that signed the code, exactly as the
    /// certificate gives it. A certificate that Apple didn't issue can hold any
    /// name, so check the code against `anchor apple generic` before using it.
    pub leaf_common_name: Option<String>,
}

/// Why a signature could not be read or checked. Framework failures carry the
/// returned status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeSigningError {
    /// No running code answers to the pid; normally the process exited.
    NoSuchCode(i32),
    /// The code was found and its signing information could not be read.
    SigningInformation(i32),
    /// The designated requirement could not be derived.
    DesignatedRequirement(i32),
    /// A requirement could not be converted to or from its text form.
    RequirementText(i32),
    /// The signature names an exact build, not a signing certificate.
    AdHoc,
    /// The signing information did not contain a readable leaf certificate.
    LeafCertificateUnavailable,
    /// The framework did not answer within the caller's bound.
    TimedOut,
    /// The helper thread that bounds the call could not be started.
    ThreadUnavailable,
}

/// Whether a running process satisfies a requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequirementCheck {
    /// The code validated and satisfies the requirement.
    Satisfied,
    /// The code was read and does not validate against the requirement. The
    /// status says why: most often `errSecCSReqFailed` (-67050), a different
    /// signer; `errSecCSUnsigned` (-67062) when the code is unsigned; others
    /// when the code on disk no longer matches its signature.
    NotSatisfied(i32),
}

/// Read the code-signing identity of the process `pid`.
///
/// The code is looked up through the kernel by pid
/// (`SecCodeCopyGuestWithAttributes`), so the reading is of the image the
/// process is actually running, not of a file that may have been replaced
/// since it started. The pid names whoever holds it at the moment of the
/// call; a caller that must know the reading is about a particular process
/// checks that process's start time after the call.
pub fn code_signing_identity(
    pid: u32,
    timeout: Duration,
) -> Result<CodeSigningIdentity, CodeSigningError> {
    bounded(timeout, move || read_identity(pid))
}

/// Check the running code of `pid` against a requirement given in its text
/// form, typically one [`code_signing_identity`] returned earlier.
///
/// `SecCodeCheckValidity` validates the running code's signature and then
/// evaluates the requirement against it, so a process signed by anyone other
/// than the signer the requirement names does not satisfy it, whatever
/// bundle identifier it declares.
pub fn code_satisfies_requirement(
    pid: u32,
    requirement: &str,
    timeout: Duration,
) -> Result<RequirementCheck, CodeSigningError> {
    let requirement = requirement.to_string();
    bounded(timeout, move || check_requirement(pid, &requirement))
}

/// Run the same running-code requirement check as [`code_satisfies_requirement`]
/// without starting a helper thread. This blocks the calling thread: callers
/// with a deadline must use their own bounded worker and retain its permit
/// until this call finishes, even if they have stopped waiting for the result.
pub fn code_satisfies_requirement_blocking(
    pid: u32,
    requirement: &str,
) -> Result<RequirementCheck, CodeSigningError> {
    check_requirement(pid, requirement)
}

/// Read the SHA-1 fingerprint of the calling process's signing certificate.
/// Unsigned, invalid and ad-hoc signatures, or a leaf that cannot be read,
/// return an error. Security.framework uses SHA-1 for certificate fingerprints
/// in code requirements; the fingerprint does not replace signature validation.
pub fn current_process_leaf_sha1(timeout: Duration) -> Result<[u8; 20], CodeSigningError> {
    bounded(timeout, || {
        // A pid lookup always identifies the caller. In a process that hosts
        // other signed code, SecCodeCopySelf can return that code instead.
        let code = guest_for_pid(std::process::id())?;
        // SAFETY: the code object is live; a null requirement checks its validity
        // without imposing a particular signer.
        let status = unsafe { SecCodeCheckValidity(code.get(), 0, std::ptr::null()) };
        if status != 0 {
            return Err(CodeSigningError::SigningInformation(status));
        }
        leaf_sha1(&signing_information(&code)?)
    })
}

/// The certificate that signed the code, borrowed from `information`.
fn leaf_certificate(information: &Owned) -> Option<CfTypeRef> {
    // SAFETY: the key is a framework constant. The dictionary owns the borrowed
    // certificate chain and its elements for as long as `information` lives.
    unsafe {
        let chain = CFDictionaryGetValue(information.get(), kSecCodeInfoCertificates);
        if chain.is_null() || CFGetTypeID(chain) != CFArrayGetTypeID() || CFArrayGetCount(chain) < 1
        {
            return None;
        }
        // Security.framework returns the chain leaf first.
        let certificate = CFArrayGetValueAtIndex(chain, 0);
        (!certificate.is_null() && CFGetTypeID(certificate) == SecCertificateGetTypeID())
            .then_some(certificate)
    }
}

fn leaf_common_name(information: &Owned) -> Option<String> {
    let leaf = leaf_certificate(information)?;
    let mut name: CfStringRef = std::ptr::null();
    // SAFETY: `information` keeps the leaf alive; the output slot receives one
    // owned string.
    let status = unsafe { SecCertificateCopyCommonName(leaf, &mut name) };
    let name = Owned::adopt(name).filter(|_| status == 0)?;
    // SAFETY: `name` owns the CFString that the call returned.
    unsafe { string_value(name.get()) }
}

fn leaf_sha1(information: &Owned) -> Result<[u8; 20], CodeSigningError> {
    // SAFETY: the key is a framework constant. The dictionary owns the borrowed
    // flags for the duration of this read.
    unsafe {
        let flags = CFDictionaryGetValue(information.get(), kSecCodeInfoFlags);
        if flags.is_null() || CFGetTypeID(flags) != CFNumberGetTypeID() {
            return Err(CodeSigningError::SigningInformation(0));
        }
        let mut bits = 0u32;
        if !(*flags.cast::<CFNumber>())
            .value(CFNumberType::SInt32Type, (&mut bits as *mut u32).cast())
        {
            return Err(CodeSigningError::SigningInformation(0));
        }
        if bits & SEC_CODE_SIGNATURE_ADHOC != 0 {
            return Err(CodeSigningError::AdHoc);
        }
    }
    let leaf = leaf_certificate(information).ok_or(CodeSigningError::LeafCertificateUnavailable)?;
    // SAFETY: the leaf is live; the Copy call returns owned certificate bytes.
    let der = Owned::adopt(unsafe { SecCertificateCopyData(leaf) })
        .ok_or(CodeSigningError::LeafCertificateUnavailable)?;
    // SAFETY: `der` owns the CFData and keeps its byte buffer live until the hash completes.
    let (len, bytes) = unsafe { (CFDataGetLength(der.get()), CFDataGetBytePtr(der.get())) };
    let len = u32::try_from(len).map_err(|_| CodeSigningError::LeafCertificateUnavailable)?;
    if len == 0 || bytes.is_null() {
        return Err(CodeSigningError::LeafCertificateUnavailable);
    }
    let mut digest = [0; 20];
    // SAFETY: `bytes` points to `len` readable bytes; `digest` has room for the SHA-1 output.
    let result = unsafe { CC_SHA1(bytes.cast(), len, digest.as_mut_ptr()) };
    if result.is_null() {
        return Err(CodeSigningError::LeafCertificateUnavailable);
    }
    Ok(digest)
}

/// Run `read` on a helper thread and wait at most `timeout` for it.
fn bounded<T: Send + 'static>(
    timeout: Duration,
    read: impl FnOnce() -> Result<T, CodeSigningError> + Send + 'static,
) -> Result<T, CodeSigningError> {
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("code-signing-read".to_string())
        .spawn(move || {
            // The receiver is gone when the caller stopped waiting; the
            // result is then simply discarded.
            let _ = sender.send(read());
        })
        .map_err(|_| CodeSigningError::ThreadUnavailable)?;
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(_) => Err(CodeSigningError::TimedOut),
    }
}

/// The running code object for `pid`.
fn guest_for_pid(pid: u32) -> Result<Owned, CodeSigningError> {
    let pid =
        i32::try_from(pid).map_err(|_| CodeSigningError::NoSuchCode(ERR_SEC_CS_NO_SUCH_CODE))?;
    let number = CFNumber::new_i32(pid);
    // SAFETY: the key is the framework's own constant, read once.
    let key = unsafe { kSecGuestAttributePid };
    let keys = [key];
    let values = [(&*number as *const CFNumber).cast::<c_void>()];
    // SAFETY: both arrays hold one live CF object each; the standard callbacks
    // retain them into the dictionary, which is owned below.
    let attributes = Owned::adopt(unsafe {
        CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    })
    .ok_or(CodeSigningError::NoSuchCode(ERR_SEC_CS_NO_SUCH_CODE))?;
    let mut code: SecCodeRef = std::ptr::null();
    // SAFETY: a null host asks the kernel; the attributes dictionary is live
    // and the output slot receives one owned reference.
    let status =
        unsafe { SecCodeCopyGuestWithAttributes(std::ptr::null(), attributes.get(), 0, &mut code) };
    match Owned::adopt(code) {
        Some(code) if status == 0 => Ok(code),
        _ => Err(CodeSigningError::NoSuchCode(status)),
    }
}

/// A CFString borrowed from a dictionary, as an owned Rust string.
///
/// # Safety
///
/// `value` must be null or a live CFString.
unsafe fn string_value(value: CfTypeRef) -> Option<String> {
    if value.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees `value` is a live CFString.
    Some(unsafe { &*value.cast::<CFString>() }.to_string())
}

fn read_identity(pid: u32) -> Result<CodeSigningIdentity, CodeSigningError> {
    identity_of_code(guest_for_pid(pid)?)
}

#[cfg(all(feature = "desk-probe", feature = "computer-use"))]
pub(crate) fn process_signing_identifier(
    pid: u32,
    timeout: Duration,
) -> Result<Option<String>, CodeSigningError> {
    bounded(timeout, move || {
        let code = guest_for_pid(pid)?;
        let information = signing_information(&code)?;
        // The identifier is a borrowed CFString and the dictionary owns it.
        Ok(unsafe {
            string_value(CFDictionaryGetValue(
                information.get(),
                kSecCodeInfoIdentifier,
            ))
        })
    })
}

fn signing_information(code: &Owned) -> Result<Owned, CodeSigningError> {
    let mut information: CfDictionaryRef = std::ptr::null();
    // SAFETY: `code` is live; the output slot receives one owned dictionary.
    let status = unsafe {
        SecCodeCopySigningInformation(
            code.get(),
            SEC_CS_SIGNING_INFORMATION | SEC_CS_INTERNAL_INFORMATION,
            &mut information,
        )
    };
    match Owned::adopt(information) {
        Some(information) if status == 0 => Ok(information),
        _ => Err(CodeSigningError::SigningInformation(status)),
    }
}

fn identity_of_code(code: Owned) -> Result<CodeSigningIdentity, CodeSigningError> {
    let information = signing_information(&code)?;
    // SAFETY: the keys are the framework's constants; values are borrowed from
    // the dictionary, which outlives every use below, and have the types the
    // framework documents for them.
    let (identifier, team_id, flags) = unsafe {
        let identifier = CFDictionaryGetValue(information.get(), kSecCodeInfoIdentifier);
        let team = CFDictionaryGetValue(information.get(), kSecCodeInfoTeamIdentifier);
        let flags = CFDictionaryGetValue(information.get(), kSecCodeInfoFlags);
        (identifier, string_value(team), flags)
    };
    // Unsigned code has no signing identifier; everything signed, ad hoc
    // included, has one.
    let signed = !identifier.is_null();
    let mut flag_bits: u32 = 0;
    if !flags.is_null() {
        // SAFETY: the flags value is a CFNumber, and the out-pointer is a
        // writable u32.
        let read = unsafe {
            (*flags.cast::<CFNumber>()).value(
                CFNumberType::SInt32Type,
                (&mut flag_bits as *mut u32).cast::<c_void>(),
            )
        };
        if !read {
            return Err(CodeSigningError::SigningInformation(0));
        }
    }
    let ad_hoc = signed && flag_bits & SEC_CODE_SIGNATURE_ADHOC != 0;

    let mut requirement: SecRequirementRef = std::ptr::null();
    // SAFETY: `code` is live; the output slot receives one owned requirement.
    let status = unsafe { SecCodeCopyDesignatedRequirement(code.get(), 0, &mut requirement) };
    let designated_requirement = match Owned::adopt(requirement) {
        Some(requirement) if status == 0 => Some(requirement_text(&requirement)?),
        // Unsigned code states no requirement; that is a reading, not a failure.
        _ if status == ERR_SEC_CS_UNSIGNED || !signed => None,
        _ => return Err(CodeSigningError::DesignatedRequirement(status)),
    };

    Ok(CodeSigningIdentity {
        signed,
        ad_hoc,
        team_id: team_id.filter(|team| !team.is_empty()),
        designated_requirement,
        leaf_common_name: leaf_common_name(&information),
    })
}

fn requirement_text(requirement: &Owned) -> Result<String, CodeSigningError> {
    let mut text: CfStringRef = std::ptr::null();
    // SAFETY: `requirement` is live; the output slot receives one owned string.
    let status = unsafe { SecRequirementCopyString(requirement.get(), 0, &mut text) };
    let text = match Owned::adopt(text) {
        Some(text) if status == 0 => text,
        _ => return Err(CodeSigningError::RequirementText(status)),
    };
    // SAFETY: SecRequirementCopyString returns a CFString, owned by `text`.
    unsafe { string_value(text.get()) }.ok_or(CodeSigningError::RequirementText(status))
}

fn check_requirement(pid: u32, requirement: &str) -> Result<RequirementCheck, CodeSigningError> {
    let code = guest_for_pid(pid)?;
    let compiled = compiled_requirement(requirement)?;
    // SAFETY: both objects are live for the duration of the call.
    let status = unsafe { SecCodeCheckValidity(code.get(), 0, compiled.get()) };
    match status {
        0 => Ok(RequirementCheck::Satisfied),
        ERR_SEC_CS_NO_SUCH_CODE => Err(CodeSigningError::NoSuchCode(status)),
        other => Ok(RequirementCheck::NotSatisfied(other)),
    }
}

/// Validate the running code named by a kernel audit token. Its pid version
/// distinguishes the process image from a later exec or PID reuse. Use a token
/// read from the kernel, not one supplied by the peer being verified.
pub fn audit_token_satisfies_requirement(
    token: [u32; 8],
    requirement: &str,
    timeout: Duration,
) -> Result<RequirementCheck, CodeSigningError> {
    let requirement = requirement.to_owned();
    bounded(timeout, move || check_audit_token(token, &requirement))
}

fn check_audit_token(
    token: [u32; 8],
    requirement: &str,
) -> Result<RequirementCheck, CodeSigningError> {
    // SAFETY: audit_token_t is eight native-endian u32s; CFData copies the bytes.
    let data = Owned::adopt(unsafe { CFDataCreate(std::ptr::null(), token.as_ptr().cast(), 32) })
        .ok_or(CodeSigningError::NoSuchCode(-1))?;
    let keys = [unsafe { kSecGuestAttributeAudit }];
    let values = [data.get()];
    // SAFETY: one live key and one live data value; the dictionary retains both.
    let attributes = Owned::adopt(unsafe {
        CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    })
    .ok_or(CodeSigningError::NoSuchCode(-1))?;
    let mut code = std::ptr::null();
    // SAFETY: the kernel code host receives the full audit token as CFData.
    let status =
        unsafe { SecCodeCopyGuestWithAttributes(std::ptr::null(), attributes.get(), 0, &mut code) };
    let code = match Owned::adopt(code) {
        Some(code) if status == 0 => code,
        _ => return Err(CodeSigningError::NoSuchCode(status)),
    };
    let compiled = compiled_requirement(requirement)?;
    // SAFETY: both owned Security.framework objects remain live during validation.
    let status = unsafe { SecCodeCheckValidity(code.get(), 0, compiled.get()) };
    Ok(if status == 0 {
        RequirementCheck::Satisfied
    } else {
        RequirementCheck::NotSatisfied(status)
    })
}

fn compiled_requirement(requirement: &str) -> Result<Owned, CodeSigningError> {
    let text: CFRetained<CFString> = CFString::from_str(requirement);
    let mut compiled: SecRequirementRef = std::ptr::null();
    // SAFETY: `text` is a live CFString; the output slot receives one owned
    // requirement.
    let status = unsafe {
        SecRequirementCreateWithString(
            (&*text as *const CFString).cast::<c_void>(),
            0,
            &mut compiled,
        )
    };
    let compiled = match Owned::adopt(compiled) {
        Some(compiled) if status == 0 => compiled,
        _ => return Err(CodeSigningError::RequirementText(status)),
    };
    Ok(compiled)
}

/// Validate the signature on disk before describing its signer. An invalid
/// seal must not become an approved application merely by carrying metadata.
pub fn bundle_code_signing_identity(
    path: &std::path::Path,
    timeout: Duration,
) -> Result<CodeSigningIdentity, CodeSigningError> {
    let path = path.to_owned();
    bounded(timeout, move || {
        let code = static_code(&path)?;
        // SAFETY: the static code is live; a null requirement validates its seal.
        let status = unsafe { SecStaticCodeCheckValidity(code.get(), 0, std::ptr::null()) };
        if status != 0 {
            return Err(CodeSigningError::SigningInformation(status));
        }
        identity_of_code(code)
    })
}

/// Validate the installed code and read its signing identifier and code hash.
/// This synchronous framework call belongs on a bounded worker.
pub fn installed_image_identity(path: &Path) -> Option<crate::ExecutedImageIdentity> {
    let code = static_code(path).ok()?;
    // SAFETY: the code object is live. A null requirement checks its signature
    // against its contents without applying an additional caller policy.
    let status = unsafe { SecStaticCodeCheckValidity(code.get(), 0, std::ptr::null()) };
    if status != 0 {
        return None;
    }
    // SAFETY: the live code object passed static validation above.
    unsafe { crate::launch::image_signing_information(code.get()) }.ok()
}

pub fn bundle_code_satisfies_requirement(
    path: &std::path::Path,
    requirement: &str,
    timeout: Duration,
) -> Result<RequirementCheck, CodeSigningError> {
    let path = path.to_owned();
    let requirement = requirement.to_owned();
    bounded(timeout, move || {
        let code = static_code(&path)?;
        static_requirement(&code, &requirement, 0)
    })
}

/// The result of applying a caller-supplied requirement to every slice on disk.
#[derive(Debug, PartialEq, Eq)]
pub enum BundleCodeReading {
    Satisfied { main_executable: PathBuf },
    NotSatisfied(i32),
}

/// Run the same installed-code requirement check as
/// [`bundle_code_satisfies_requirement`], but for all architectures. On success
/// also report the main executable named by the checked code object. This
/// blocks the calling thread: callers with a deadline must use their own
/// bounded worker and retain its permit until this call really finishes.
pub fn bundle_code_requirement_all_architectures(
    path: &Path,
    requirement: &str,
) -> Result<BundleCodeReading, CodeSigningError> {
    let code = static_code(path)?;
    match static_requirement(&code, requirement, SEC_CS_CHECK_ALL_ARCHITECTURES)? {
        RequirementCheck::Satisfied => Ok(BundleCodeReading::Satisfied {
            main_executable: main_executable(&code)?,
        }),
        RequirementCheck::NotSatisfied(status) => Ok(BundleCodeReading::NotSatisfied(status)),
    }
}

fn static_requirement(
    code: &Owned,
    requirement: &str,
    flags: u32,
) -> Result<RequirementCheck, CodeSigningError> {
    let requirement = compiled_requirement(requirement)?;
    // SAFETY: both owned framework objects are live.
    let status = unsafe { SecStaticCodeCheckValidity(code.get(), flags, requirement.get()) };
    Ok(if status == 0 {
        RequirementCheck::Satisfied
    } else {
        RequirementCheck::NotSatisfied(status)
    })
}

fn main_executable(code: &Owned) -> Result<PathBuf, CodeSigningError> {
    let information = signing_information(code)?;
    // SAFETY: the framework key identifies a CFURL borrowed from `information`.
    let url = unsafe { CFDictionaryGetValue(information.get(), kSecCodeInfoMainExecutable) };
    if url.is_null() {
        return Err(CodeSigningError::SigningInformation(0));
    }
    // SAFETY: the URL is live; Copy returns one owned CFString reference.
    let path =
        Owned::adopt(unsafe { CFURLCopyFileSystemPath(url, CFURLPathStyle::CFURLPOSIXPathStyle) })
            .ok_or(CodeSigningError::SigningInformation(0))?;
    // SAFETY: `path` owns the CFString copied from the URL.
    unsafe { string_value(path.get()) }
        .map(PathBuf::from)
        .ok_or(CodeSigningError::SigningInformation(0))
}

fn static_code(path: &Path) -> Result<Owned, CodeSigningError> {
    let text = CFString::from_str(path.to_str().ok_or(CodeSigningError::NoSuchCode(0))?);
    // Security takes a CFURL, so static code reads do not need Foundation.
    let url = CFURL::with_file_system_path(
        None,
        Some(&text),
        CFURLPathStyle::CFURLPOSIXPathStyle,
        path.is_dir(),
    )
    .ok_or(CodeSigningError::NoSuchCode(0))?;
    let mut code = std::ptr::null();
    // SAFETY: the retained CFURL lives through the call, and the output slot
    // receives an owned static-code reference.
    let status =
        unsafe { SecStaticCodeCreateWithPath((&*url as *const CFURL).cast(), 0, &mut code) };
    match Owned::adopt(code) {
        Some(code) if status == 0 => Ok(code),
        _ => Err(CodeSigningError::NoSuchCode(status)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUND: Duration = Duration::from_secs(10);

    #[test]
    fn the_unsigned_or_ad_hoc_caller_has_no_leaf_fingerprint() {
        assert!(matches!(
            current_process_leaf_sha1(BOUND),
            Err(CodeSigningError::AdHoc | CodeSigningError::SigningInformation(ERR_SEC_CS_UNSIGNED))
        ));
    }

    #[test]
    fn signing_information_without_a_certificate_has_no_fingerprint() {
        let flags = CFNumber::new_i32(0);
        // SAFETY: the key is a framework constant. The one-element arrays
        // contain live CF objects that the dictionary retains.
        let information = Owned::adopt(unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                [kSecCodeInfoFlags].as_ptr(),
                [(&*flags as *const CFNumber).cast()].as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        })
        .unwrap();
        assert_eq!(
            leaf_sha1(&information),
            Err(CodeSigningError::LeafCertificateUnavailable)
        );
    }

    #[test]
    fn a_leaf_fingerprint_matches_the_security_framework_requirement() {
        use std::fmt::Write as _;

        let path = std::path::Path::new("/usr/bin/true");
        let code = static_code(path).unwrap();
        let digest = leaf_sha1(&signing_information(&code).unwrap()).unwrap();
        let mut hex = String::new();
        for byte in digest {
            write!(&mut hex, "{byte:02x}").unwrap();
        }
        assert_eq!(
            bundle_code_satisfies_requirement(
                path,
                &format!("certificate leaf = H\"{hex}\""),
                BOUND
            ),
            Ok(RequirementCheck::Satisfied)
        );
    }

    #[test]
    fn file_and_bundle_paths_resolve_to_apple_signed_code() {
        for path in ["/usr/bin/true", "/System/Library/CoreServices/Finder.app"] {
            assert_eq!(
                bundle_code_satisfies_requirement(
                    std::path::Path::new(path),
                    "anchor apple",
                    BOUND
                ),
                Ok(RequirementCheck::Satisfied),
                "{path}"
            );
        }
    }

    #[test]
    fn all_architectures_bundle_check_reports_the_main_executable_without_a_process() {
        let bundle = Path::new("/System/Library/CoreServices/Finder.app");
        assert_eq!(
            bundle_code_requirement_all_architectures(bundle, "anchor apple"),
            Ok(BundleCodeReading::Satisfied {
                main_executable: bundle.join("Contents/MacOS/Finder"),
            })
        );
        assert!(matches!(
            bundle_code_requirement_all_architectures(bundle, crate::CHROME_PARENT_REQUIREMENT),
            Ok(BundleCodeReading::NotSatisfied(_))
        ));
    }

    /// The pid of the first running process whose executable path ends with
    /// `suffix`, read from the process table.
    fn running(suffix: &str) -> Option<u32> {
        crate::all_process_ids().ok()?.into_iter().find(|pid| {
            crate::process_executable_path(*pid)
                .ok()
                .flatten()
                .is_some_and(|path| path.to_string_lossy().ends_with(suffix))
        })
    }

    /// Finder is signed by Apple, so its designated requirement is anchored in
    /// Apple's own root and names no team. A requirement naming some other
    /// signer fails against it; its own requirement passes.
    #[test]
    fn finder_reads_as_apple_signed_and_fails_a_foreign_requirement() {
        let Some(finder) = running("/Finder.app/Contents/MacOS/Finder") else {
            eprintln!("SKIPPED: Finder is not running in this session");
            return;
        };
        let identity = code_signing_identity(finder, BOUND).expect("Finder's signature reads");
        assert!(identity.signed);
        assert!(!identity.ad_hoc);
        assert!(identity
            .leaf_common_name
            .as_deref()
            .is_some_and(|name| !name.is_empty()));
        let requirement = identity
            .designated_requirement
            .clone()
            .expect("signed code states a designated requirement");
        assert!(
            requirement.contains("anchor apple"),
            "Finder's requirement is not Apple-anchored: {requirement}"
        );
        assert!(
            requirement.contains("\"com.apple.finder\""),
            "{requirement}"
        );

        assert_eq!(
            code_satisfies_requirement(finder, &requirement, BOUND),
            Ok(RequirementCheck::Satisfied)
        );
        let foreign = "identifier \"com.apple.finder\" and anchor apple generic and \
                       certificate leaf[subject.OU] = \"ABCDE12345\"";
        assert!(matches!(
            code_satisfies_requirement(finder, foreign, BOUND),
            Ok(RequirementCheck::NotSatisfied(_))
        ));
    }

    /// The linker signs ad hoc on Apple silicon. On Intel the test signs a
    /// copy instead. Neither has a team, and both must name this exact build.
    #[test]
    fn a_test_binary_reads_as_ad_hoc_bound_to_its_cdhash() {
        #[cfg(target_arch = "x86_64")]
        if crate::pinned_executable::run_in_signed_copy(
            "code_signing::tests::a_test_binary_reads_as_ad_hoc_bound_to_its_cdhash",
        ) {
            return;
        }
        let identity = code_signing_identity(std::process::id(), BOUND)
            .expect("this binary's signature reads");
        assert!(identity.signed);
        assert!(identity.ad_hoc);
        assert_eq!(identity.team_id, None);
        let requirement = identity
            .designated_requirement
            .expect("ad-hoc code states one");
        assert!(requirement.starts_with("cdhash H\""), "{requirement}");
        assert_eq!(
            code_satisfies_requirement(std::process::id(), &requirement, BOUND),
            Ok(RequirementCheck::Satisfied)
        );
    }

    /// A pid nothing holds is reported as no such code, never as a reading.
    #[test]
    fn a_pid_nobody_holds_reads_as_no_such_code() {
        // Pids are bounded well below this on macOS.
        let unused = 999_999;
        assert!(matches!(
            code_signing_identity(unused, BOUND),
            Err(CodeSigningError::NoSuchCode(_))
        ));
        assert!(matches!(
            code_satisfies_requirement(unused, "anchor apple", BOUND),
            Err(CodeSigningError::NoSuchCode(_))
        ));
    }

    /// Text that is not a requirement is refused as such, not treated as a
    /// requirement nobody satisfies.
    #[test]
    fn malformed_requirement_text_is_refused() {
        assert!(matches!(
            code_satisfies_requirement(std::process::id(), "this is not a requirement (", BOUND),
            Err(CodeSigningError::RequirementText(_))
        ));
    }

    /// Measures both calls against a system application and a third-party
    /// one. Run with `--ignored --nocapture` to see the numbers; it asserts
    /// only that each call answers inside the bound.
    #[test]
    #[ignore = "measurement: prints latencies"]
    fn measure_latency() {
        for suffix in [
            "/Finder.app/Contents/MacOS/Finder",
            "/TextEdit.app/Contents/MacOS/TextEdit",
            "/Discord.app/Contents/MacOS/Discord",
        ] {
            let Some(pid) = running(suffix) else {
                eprintln!("{suffix}: not running");
                continue;
            };
            let started = std::time::Instant::now();
            let identity = code_signing_identity(pid, BOUND).expect("identity reads");
            let read = started.elapsed();
            let requirement = identity.designated_requirement.clone().unwrap_or_default();
            let mut checks = Vec::new();
            for _ in 0..5 {
                let started = std::time::Instant::now();
                let _ = code_satisfies_requirement(pid, &requirement, BOUND);
                checks.push(started.elapsed());
            }
            eprintln!(
                "{suffix}: team={:?} ad_hoc={} identity_read={read:?} checks={checks:?}",
                identity.team_id, identity.ad_hoc
            );
        }
    }
}
