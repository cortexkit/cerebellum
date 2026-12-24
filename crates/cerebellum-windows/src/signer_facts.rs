use crate::{
    file_identity,
    identity::{final_path, ordinal_eq_ignore_case},
    image_file_facts::lock_file,
    ImageNamespace, LockedImageFile,
};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io;
use std::mem::size_of;
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    io::AsRawHandle,
};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use windows_sys::Win32::{
    Foundation::{GetLastError, SetLastError, ERROR_NOT_FOUND, GENERIC_READ, TRUST_E_NOSIGNATURE},
    Security::{
        Cryptography::{
            Catalog::{
                CryptCATAdminAcquireContext2, CryptCATAdminCalcHashFromFileHandle2,
                CryptCATAdminEnumCatalogFromHash, CryptCATAdminReleaseCatalogContext,
                CryptCATAdminReleaseContext, CryptCATCatalogInfoFromContext, CATALOG_INFO,
            },
            CertCloseStore, CertEnumCertificatesInStore, CertGetNameStringW, CertOpenStore,
            CERT_CHAIN_CONTEXT, CERT_CONTEXT, CERT_NAME_ATTR_TYPE, CERT_STORE_OPEN_EXISTING_FLAG,
            CERT_STORE_PROV_SYSTEM_W, CERT_STORE_READONLY_FLAG, CERT_SYSTEM_STORE_LOCAL_MACHINE,
            HCERTSTORE,
        },
        WinTrust::*,
    },
    Storage::FileSystem::VOLUME_NAME_DOS,
};

mod catalog_bytes;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignerFields {
    pub common_name: String,
    pub organization: String,
    pub root_der: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthenticodeFacts {
    Signer(SignerFields),
    EmbeddedAbsent,
    Status(i32),
    SignerUnavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MicrosoftRootFacts {
    EmbeddedAbsent,
    Status(i32),
    Chain { errors: u32, microsoft_root: u32 },
    Unavailable,
}

#[cfg(test)]
mod tests;

impl ImageNamespace<'_> {
    /// The embedded Authenticode provider's status and signer fields.
    pub fn embedded_facts(&self) -> io::Result<AuthenticodeFacts> {
        embedded(self.image, &self.provider_path)
    }

    pub fn embedded_microsoft_root(&self) -> io::Result<MicrosoftRootFacts> {
        embedded_with(
            self.image,
            &self.provider_path,
            |state| match microsoft_root(state) {
                MicrosoftRootFacts::Status(TRUST_E_NOSIGNATURE) => {
                    MicrosoftRootFacts::EmbeddedAbsent
                }
                reading => reading,
            },
        )
    }

    /// Retain every distinct catalog that contains the image. A catalog found
    /// by both hashes keeps its SHA-256 membership reading.
    pub fn catalog_matches(&self) -> io::Result<Vec<CatalogMember<'_>>> {
        catalog_matches(
            self.image,
            &[CatalogAlgorithm::Sha256, CatalogAlgorithm::Sha1],
        )
    }
}

fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    if path[..path.len() - 1].contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(path)
}

fn embedded(image: &LockedImageFile, path: &Path) -> io::Result<AuthenticodeFacts> {
    embedded_with(image, path, |state| match state.reading() {
        AuthenticodeFacts::Status(TRUST_E_NOSIGNATURE) => AuthenticodeFacts::EmbeddedAbsent,
        reading => reading,
    })
}

fn embedded_with<T>(
    image: &LockedImageFile,
    path: &Path,
    read: impl FnOnce(ProviderState) -> T,
) -> io::Result<T> {
    let path = wide_path(path)?;
    let mut embedded = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: path.as_ptr(),
        hFile: image.file().as_raw_handle(),
        pgKnownSubject: null_mut(),
    };
    let state = ProviderState::new(
        WTD_CHOICE_FILE,
        WINTRUST_DATA_0 {
            pFile: &mut embedded,
        },
    );
    Ok(read(state))
}

struct ProviderState(WINTRUST_DATA);

impl ProviderState {
    fn new(choice: u32, target: WINTRUST_DATA_0) -> Self {
        Self(WINTRUST_DATA {
            cbStruct: size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
            dwUnionChoice: choice,
            Anonymous: target,
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
            ..Default::default()
        })
    }

    fn reading(self) -> AuthenticodeFacts {
        self.read_with(AuthenticodeFacts::Status, |state| {
            read_signer(state).map_or(
                AuthenticodeFacts::SignerUnavailable,
                AuthenticodeFacts::Signer,
            )
        })
    }

    fn read_with<T>(
        mut self,
        status_reading: impl FnOnce(i32) -> T,
        read: impl FnOnce(&WINTRUST_DATA) -> T,
    ) -> T {
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        // The union and choice correspond, and caller-owned data (including
        // the retained file and strings) remains live until this state closes.
        let status = crate::desk_step!("WinVerifyTrust(VERIFY)", {
            let status = unsafe {
                WinVerifyTrust(
                    null_mut(),
                    &mut action,
                    (&mut self.0 as *mut WINTRUST_DATA).cast(),
                )
            };
            if status == 0 {
                Ok(())
            } else {
                Err(status)
            }
        });
        if let Err(status) = status {
            return status_reading(status);
        }
        read(&self.0)
    }
}

impl Drop for ProviderState {
    fn drop(&mut self) {
        if !self.0.hWVTStateData.is_null() {
            self.0.dwStateAction = WTD_STATEACTION_CLOSE;
            let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
            // Close the state from the same action, still borrowing its input.
            let _ = crate::desk_step!("WinVerifyTrust(CLOSE)", {
                let status = unsafe {
                    WinVerifyTrust(
                        null_mut(),
                        &mut action,
                        (&mut self.0 as *mut WINTRUST_DATA).cast(),
                    )
                };
                if status == 0 {
                    Ok(())
                } else {
                    Err(status)
                }
            });
        }
    }
}

fn read_signer(state: &WINTRUST_DATA) -> Option<SignerFields> {
    // These objects are owned by WinTrust, and all data is copied before the
    // provider state closes. Index zero is the actual signer, not a timestamp.
    unsafe {
        let data = WTHelperProvDataFromStateData(state.hWVTStateData);
        if data.is_null() {
            crate::desk_note!("WTHelperProvDataFromStateData", "no provider data");
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(data, 0, 0, 0);
        let leaf = crate::desk_step!(
            "WTHelperGetProvCertFromChain(leaf)",
            WTHelperGetProvCertFromChain(signer, 0)
                .as_ref()
                .and_then(|cert| cert.pCert.as_ref())
                .ok_or("no leaf certificate")
        )
        .ok()?;
        crate::desk_step!(
            "signer_fields",
            signer_fields(signer.as_ref()?, leaf).ok_or("signer fields unavailable")
        )
        .ok()
    }
}

fn signer_fields(signer: &CRYPT_PROVIDER_SGNR, leaf: &CERT_CONTEXT) -> Option<SignerFields> {
    let last = signer.csCertChain.checked_sub(1)?;
    // The signer and its certificates are live until the provider closes.
    let root = unsafe {
        WTHelperGetProvCertFromChain(std::ptr::from_ref(signer).cast_mut(), last).as_ref()?
    };
    if root.fTrustedRoot == 0 {
        return None;
    }
    let root = unsafe { root.pCert.as_ref()? };
    Some(SignerFields {
        common_name: name(leaf, c"2.5.4.3")?,
        organization: name(leaf, c"2.5.4.10")?,
        root_der: certificate_der(root)?.to_vec(),
    })
}

/// The certificates in the computer's own list of trusted roots. Only
/// administrators and Windows can add to it, unlike the account's own list.
pub fn machine_root_certificates() -> io::Result<Vec<Vec<u8>>> {
    struct Store(HCERTSTORE);
    impl Drop for Store {
        fn drop(&mut self) {
            // This wrapper owns the open store and closes it exactly once.
            unsafe { CertCloseStore(self.0, 0) };
        }
    }
    let name: Vec<u16> = "ROOT\0".encode_utf16().collect();
    // The name is terminated and outlives the call.
    let store = Store(unsafe {
        CertOpenStore(
            CERT_STORE_PROV_SYSTEM_W,
            0,
            0,
            CERT_SYSTEM_STORE_LOCAL_MACHINE
                | CERT_STORE_READONLY_FLAG
                | CERT_STORE_OPEN_EXISTING_FLAG,
            name.as_ptr().cast(),
        )
    });
    if store.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut roots = Vec::new();
    let mut last = null_mut();
    loop {
        // Each call releases the previous certificate; the last one returns null.
        last = unsafe { CertEnumCertificatesInStore(store.0, last) };
        let Some(certificate) = (unsafe { last.as_ref() }) else {
            return Ok(roots);
        };
        roots.extend(certificate_der(certificate).map(<[u8]>::to_vec));
    }
}

fn certificate_der(cert: &CERT_CONTEXT) -> Option<&[u8]> {
    if cert.pbCertEncoded.is_null() || cert.cbCertEncoded == 0 {
        return None;
    }
    // The returned slice borrows the encoded bytes from the live certificate.
    Some(unsafe { std::slice::from_raw_parts(cert.pbCertEncoded, cert.cbCertEncoded as usize) })
}

fn microsoft_root(state: ProviderState) -> MicrosoftRootFacts {
    state.read_with(MicrosoftRootFacts::Status, |state| {
        // The primary signer's chain is owned by the live provider state.
        let chain = unsafe {
            let data = WTHelperProvDataFromStateData(state.hWVTStateData);
            if data.is_null() {
                crate::desk_note!("WTHelperProvDataFromStateData", "no provider data");
                return MicrosoftRootFacts::Unavailable;
            }
            WTHelperGetProvSignerFromChain(data, 0, 0, 0)
                .as_ref()
                .and_then(|signer| signer.pChainContext.as_ref())
        };
        let Some(chain) = chain else {
            crate::desk_note!("WTHelperGetProvSignerFromChain", "no primary signer chain");
            return MicrosoftRootFacts::Unavailable;
        };
        project_microsoft_root(chain)
    })
}

fn project_microsoft_root(chain: &CERT_CHAIN_CONTEXT) -> MicrosoftRootFacts {
    match crate::desk_step!(
        "CertVerifyCertificateChainPolicy(MICROSOFT_ROOT)",
        crate::browser_image::trust::microsoft_root_status(chain)
    ) {
        Ok(microsoft_root) => MicrosoftRootFacts::Chain {
            errors: chain.TrustStatus.dwErrorStatus,
            microsoft_root,
        },
        Err(_) => MicrosoftRootFacts::Unavailable,
    }
}

fn name(cert: &CERT_CONTEXT, oid: &std::ffi::CStr) -> Option<String> {
    // CERT_NAME_ATTR_TYPE takes a terminated ANSI OID and emits UTF-16.
    let oid = oid.as_ptr().cast_mut().cast();
    let len = unsafe { CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, oid, null_mut(), 0) };
    if len == 0 || len > 32768 {
        crate::desk_note!("CertGetNameStringW(size)", "unexpected length={len}");
        return None;
    }
    let mut value = vec![0; len as usize];
    let read =
        unsafe { CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, oid, value.as_mut_ptr(), len) };
    if read != len || value.pop() != Some(0) || value.contains(&0) {
        crate::desk_note!(
            "CertGetNameStringW(read)",
            "unexpected returned length or malformed UTF-16 buffer"
        );
        return None;
    }
    String::from_utf16(&value).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CatalogAlgorithm {
    Sha256,
    Sha1,
}

impl CatalogAlgorithm {
    fn name(self) -> &'static str {
        match self {
            Self::Sha256 => "SHA256",
            Self::Sha1 => "SHA1",
        }
    }

    fn bytes(self) -> u32 {
        match self {
            Self::Sha256 => 32,
            Self::Sha1 => 20,
        }
    }
}

pub struct CatalogMember<'a> {
    #[cfg(test)]
    admin: Rc<CatalogAdmin>,
    image: &'a LockedImageFile,
    #[cfg(test)]
    hash: Rc<[u8]>,
    catalog: LockedImageFile,
}

impl CatalogMember<'_> {
    pub fn catalog_namespace(&self) -> io::Result<ImageNamespace<'_>> {
        self.catalog.device_namespace()
    }
}

fn catalog_matches<'a>(
    image: &'a LockedImageFile,
    algorithms: &[CatalogAlgorithm],
) -> io::Result<Vec<CatalogMember<'a>>> {
    const MAX_CATALOG_ENTRIES: usize = 128;
    let mut matches = Vec::new();
    let mut seen = HashSet::new();
    for &algorithm in algorithms {
        crate::desk_note!("catalog_matches", "algorithm={algorithm:?}");
        let admin = Rc::new(crate::desk_step!(
            "CryptCATAdminAcquireContext2",
            CatalogAdmin::open(algorithm)
        )?);
        let hash: Rc<[u8]> = crate::desk_step!(
            "CryptCATAdminCalcHashFromFileHandle2",
            admin.hash(image, algorithm)
        )?
        .into();
        let mut current =
            crate::desk_step!("CryptCATAdminEnumCatalogFromHash", admin.next(&hash, None))?;
        let mut count = 0;
        while let Some(entry) = current {
            count += 1;
            // A truncated enumeration cannot establish that all signers agree.
            if count > MAX_CATALOG_ENTRIES {
                return Err(io::Error::other("catalog enumeration exceeded its bound"));
            }
            let path = crate::desk_step!("CryptCATCatalogInfoFromContext", entry.path())?;
            let catalog = crate::desk_step!("catalog.open_catalog", open_catalog(&path))?;
            if seen.insert(crate::desk_step!(
                "catalog.file_identity",
                file_identity(catalog.file())
            )?) {
                matches.push(CatalogMember {
                    #[cfg(test)]
                    admin: Rc::clone(&admin),
                    image,
                    #[cfg(test)]
                    hash: Rc::clone(&hash),
                    catalog,
                });
            }
            current = crate::desk_step!(
                "CryptCATAdminEnumCatalogFromHash",
                admin.next(&hash, Some(entry))
            )?;
        }
        crate::desk_note!(
            "catalog_matches",
            "algorithm={algorithm:?} matching_entries={count}"
        );
    }
    Ok(matches)
}

fn open_catalog(path: &Path) -> io::Result<LockedImageFile> {
    // The catalog database names the machine's DOS path, not one interpreted
    // through the caller's local DOS-device map. Require the provider's normal
    // absolute drive syntax before looking it up in the global map.
    let path = path.to_str().ok_or(io::ErrorKind::InvalidData)?;
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    if !matches!(path.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
        || path[3..]
            .split('\\')
            .any(crate::identity::ambiguous_component)
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let global = format!(r"\\?\GLOBALROOT\GLOBAL??\{path}");
    let catalog = lock_file(Path::new(&global), GENERIC_READ)?;
    let actual = final_path(catalog.file(), VOLUME_NAME_DOS)?;
    // Do not substitute a different, even protected, catalog reached through
    // a junction or alias in the database's stored locator.
    if !ordinal_eq_ignore_case(actual.as_ref(), format!(r"\\?\{path}").as_ref()) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(catalog)
}

struct CatalogAdmin(isize);

impl Drop for CatalogAdmin {
    fn drop(&mut self) {
        // This owns the catalog admin context returned by AcquireContext2.
        unsafe { CryptCATAdminReleaseContext(self.0, 0) };
    }
}

struct Catalog<'a>(&'a CatalogAdmin, isize);

impl Drop for Catalog<'_> {
    fn drop(&mut self) {
        // Release the catalog before the borrowing administrator context.
        unsafe { CryptCATAdminReleaseCatalogContext(self.0 .0, self.1, 0) };
    }
}

impl Catalog<'_> {
    fn path(&self) -> io::Result<PathBuf> {
        let mut info = CATALOG_INFO {
            cbStruct: size_of::<CATALOG_INFO>() as u32,
            wszCatalogFile: [0; 260],
        };
        // The catalog context supplies a terminated catalog filename.
        if unsafe { CryptCATCatalogInfoFromContext(self.1, &mut info, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let end = info
            .wszCatalogFile
            .iter()
            .position(|&unit| unit == 0)
            .filter(|&end| end != 0)
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(OsString::from_wide(&info.wszCatalogFile[..end]).into())
    }
}

impl CatalogAdmin {
    fn open(algorithm: CatalogAlgorithm) -> io::Result<Self> {
        let algorithm: Vec<u16> = algorithm.name().encode_utf16().chain([0]).collect();
        let mut handle = 0;
        // A null subsystem selects the system catalog; a null policy leaves
        // the explicit hash algorithm in effect.
        if unsafe {
            CryptCATAdminAcquireContext2(&mut handle, null(), algorithm.as_ptr(), null(), 0)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    fn hash(&self, image: &LockedImageFile, algorithm: CatalogAlgorithm) -> io::Result<Vec<u8>> {
        let file = image.file().as_raw_handle();
        let mut len = 0;
        // First ask the same provider for the required digest size.
        let sized =
            unsafe { CryptCATAdminCalcHashFromFileHandle2(self.0, file, &mut len, null_mut(), 0) };
        if sized == 0 || len != algorithm.bytes() {
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            if sized == 0 {
                let error = unsafe { GetLastError() };
                crate::desk_note!(
                    "CryptCATAdminCalcHashFromFileHandle2(size)",
                    "Win32={error}"
                );
            } else {
                crate::desk_note!(
                    "CryptCATAdminCalcHashFromFileHandle2(size)",
                    "unexpected digest length={len}"
                );
            }
            return Err(io::Error::other("catalog digest size unavailable"));
        }
        let mut hash = vec![0; len as usize];
        // The buffer has the required size and the image is still locked.
        if unsafe {
            CryptCATAdminCalcHashFromFileHandle2(self.0, file, &mut len, hash.as_mut_ptr(), 0)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if len as usize != hash.len() {
            return Err(io::Error::other("catalog digest size changed"));
        }
        Ok(hash)
    }

    fn next(&self, hash: &[u8], previous: Option<Catalog<'_>>) -> io::Result<Option<Catalog<'_>>> {
        let mut previous = previous.map(std::mem::ManuallyDrop::new);
        // Enumeration takes over the preceding context. A context that is
        // not passed back to the API is released by Catalog::drop instead.
        let entry = unsafe {
            SetLastError(0);
            CryptCATAdminEnumCatalogFromHash(
                self.0,
                hash.as_ptr(),
                hash.len() as u32,
                0,
                previous
                    .as_mut()
                    .map_or(null_mut(), |previous| &mut previous.1),
            )
        };
        if entry == 0 {
            let error = unsafe { GetLastError() };
            return if error == ERROR_NOT_FOUND {
                Ok(None)
            } else {
                Err(io::Error::from_raw_os_error(error as i32))
            };
        }
        Ok(Some(Catalog(self, entry)))
    }
}

impl ImageNamespace<'_> {
    pub fn catalog_facts(
        &self,
        member: &CatalogMember<'_>,
        catalog: &ImageNamespace<'_>,
    ) -> io::Result<AuthenticodeFacts> {
        Ok(
            match self.catalog_with(member, catalog, |signer| {
                signer_fields(signer.primary, signer.leaf)
            })? {
                CatalogReading::Value(fields) => AuthenticodeFacts::Signer(fields),
                CatalogReading::Status(code) => AuthenticodeFacts::Status(code),
                CatalogReading::Unavailable => AuthenticodeFacts::SignerUnavailable,
            },
        )
    }

    pub fn catalog_microsoft_root(
        &self,
        member: &CatalogMember<'_>,
        catalog: &ImageNamespace<'_>,
    ) -> io::Result<MicrosoftRootFacts> {
        Ok(
            match self.catalog_with(member, catalog, |signer| {
                Some(project_microsoft_root(signer.chain))
            })? {
                CatalogReading::Value(facts) => facts,
                CatalogReading::Status(code) => MicrosoftRootFacts::Status(code),
                CatalogReading::Unavailable => MicrosoftRootFacts::Unavailable,
            },
        )
    }

    fn catalog_with<T>(
        &self,
        member: &CatalogMember<'_>,
        catalog: &ImageNamespace<'_>,
        project: impl FnOnce(BoundSigner<'_>) -> Option<T>,
    ) -> io::Result<CatalogReading<T>> {
        if !std::ptr::eq(self.image, member.image) || !std::ptr::eq(catalog.image, &member.catalog)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        catalog.recheck_provider_file()?;
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        trace_catalog_path(&member.catalog);
        let bytes = catalog_bytes::read_catalog(member.catalog.file())?;
        let reading = catalog_from_bytes(member.image, &catalog.provider_path, &bytes, project)?;
        catalog.recheck_provider_file()?;
        Ok(reading)
    }
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
fn trace_catalog_path(catalog: &LockedImageFile) {
    if crate::desk_trace::Context::capture().is_none() {
        return;
    }
    if let (Ok(actual), Ok(system)) = (
        final_path(catalog.file(), VOLUME_NAME_DOS),
        crate::windows_system_directory(),
    ) {
        if let Some(path) = system_catroot_path(&actual, &system) {
            crate::desk_note!("catalog.held_proof", "catalog_path={path:?}");
        }
    }
}

#[cfg(any(test, all(feature = "desk-probe", debug_assertions)))]
fn system_catroot_path<'a>(actual: &'a str, system: &Path) -> Option<&'a Path> {
    let path = Path::new(actual.strip_prefix(r"\\?\")?);
    let system_catroot = system.join("CatRoot");
    // Report only the installed system catalog directory, not arbitrary paths
    // that the catalog index or a test fixture might name.
    let catalog_root = path.parent()?.parent()?;
    (ordinal_eq_ignore_case(catalog_root.as_os_str(), system_catroot.as_os_str())
        && path.extension()?.eq_ignore_ascii_case("cat"))
    .then_some(path)
}

#[derive(Debug, PartialEq, Eq)]
enum CatalogReading<T> {
    Value(T),
    Status(i32),
    Unavailable,
}

fn catalog_from_bytes<T>(
    member: &LockedImageFile,
    catalog_path: &Path,
    bytes: &[u8],
    project: impl FnOnce(BoundSigner<'_>) -> Option<T>,
) -> io::Result<CatalogReading<T>> {
    let proof = catalog_bytes::prove(bytes, member)?;
    catalog_from_proof(member, catalog_path, proof, project)
}

fn catalog_from_proof<T>(
    member: &LockedImageFile,
    catalog_path: &Path,
    proof: catalog_bytes::CatalogProof,
    project: impl FnOnce(BoundSigner<'_>) -> Option<T>,
) -> io::Result<CatalogReading<T>> {
    let catalog_path = wide_path(catalog_path)?;
    let mut digest = proof.digest;
    let tag = member_tag(&digest);
    crate::desk_note!(
        "catalog.held_proof",
        "member_hash={}",
        String::from_utf16_lossy(&tag[..tag.len() - 1])
    );
    let mut input = WINTRUST_CATALOG_INFO {
        cbStruct: size_of::<WINTRUST_CATALOG_INFO>() as u32,
        pcwszCatalogFilePath: catalog_path.as_ptr(),
        pcwszMemberTag: tag.as_ptr(),
        pcwszMemberFilePath: null(),
        hMemberFile: member.file().as_raw_handle(),
        pbCalculatedFileHash: digest.as_mut_ptr(),
        cbCalculatedFileHash: digest.len() as u32,
        hCatAdmin: proof.admin.0,
        ..Default::default()
    };
    // WinTrust alone decides catalog trust and timestamp validity. It sees
    // only a handle for the member and the digest found in the held list.
    let state = ProviderState::new(
        WTD_CHOICE_CATALOG,
        WINTRUST_DATA_0 {
            pCatalog: &mut input,
        },
    );
    Ok(state.read_with(CatalogReading::Status, |state| {
        bound_primary_signer(state, &proof.leaf_der)
            .and_then(project)
            .map_or(CatalogReading::Unavailable, CatalogReading::Value)
    }))
}

fn member_tag(digest: &[u8]) -> Vec<u16> {
    digest
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<String>()
        .encode_utf16()
        .chain([0])
        .collect()
}

struct BoundSigner<'a> {
    primary: &'a CRYPT_PROVIDER_SGNR,
    leaf: &'a CERT_CONTEXT,
    chain: &'a CERT_CHAIN_CONTEXT,
}

fn bound_primary_signer<'a>(state: &'a WINTRUST_DATA, expected: &[u8]) -> Option<BoundSigner<'a>> {
    // Require a unique provider primary signer. Its timestamp countersigners
    // are separate and cannot be the source of either leaf or projection.
    let (primary, chain, leaf) = unsafe {
        let data = WTHelperProvDataFromStateData(state.hWVTStateData).as_ref()?;
        if data.csSigners != 1 {
            return None;
        }
        let primary = data.pasSigners.as_ref()?;
        let chain = primary.pChainContext.as_ref()?;
        if chain.cChain == 0 {
            return None;
        }
        let signer_chain = (*chain.rgpChain.as_ref()?).as_ref()?;
        if signer_chain.cElement == 0 {
            return None;
        }
        let leaf = (*signer_chain.rgpElement.as_ref()?)
            .as_ref()?
            .pCertContext
            .as_ref()?;
        (primary, chain, leaf)
    };
    let actual = certificate_der(leaf)?;
    let leaf_matched = same_leaf_der(expected, actual);
    crate::desk_note!("catalog.held_proof", "leaf_der_matched={leaf_matched}");
    if !leaf_matched {
        return None;
    }
    Some(BoundSigner {
        primary,
        leaf,
        chain,
    })
}

fn same_leaf_der(expected: &[u8], actual: &[u8]) -> bool {
    expected == actual
}
