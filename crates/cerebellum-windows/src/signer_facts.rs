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
            CertGetNameStringW, CERT_CONTEXT, CERT_NAME_ATTR_TYPE,
        },
        WinTrust::*,
    },
    Storage::FileSystem::VOLUME_NAME_DOS,
};

#[derive(Debug, PartialEq, Eq)]
pub struct SignerFields {
    pub common_name: String,
    pub organization: String,
    pub root_der: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AuthenticodeFacts {
    Signer(SignerFields),
    EmbeddedAbsent,
    Status(i32),
    SignerUnavailable,
}

#[cfg(test)]
mod tests;

impl ImageNamespace<'_> {
    /// The embedded Authenticode provider's status and signer fields.
    pub fn embedded_facts(&self) -> io::Result<AuthenticodeFacts> {
        embedded(self.image, &self.provider_path)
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
    Ok(match state.reading() {
        AuthenticodeFacts::Status(TRUST_E_NOSIGNATURE) => AuthenticodeFacts::EmbeddedAbsent,
        reading => reading,
    })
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

    fn reading(mut self) -> AuthenticodeFacts {
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        // The union and choice correspond, and caller-owned data (including
        // the retained file and strings) remains live until this state closes.
        let status = unsafe {
            WinVerifyTrust(
                null_mut(),
                &mut action,
                (&mut self.0 as *mut WINTRUST_DATA).cast(),
            )
        };
        if status != 0 {
            return AuthenticodeFacts::Status(status);
        }
        read_signer(&self.0).map_or(
            AuthenticodeFacts::SignerUnavailable,
            AuthenticodeFacts::Signer,
        )
    }
}

impl Drop for ProviderState {
    fn drop(&mut self) {
        if !self.0.hWVTStateData.is_null() {
            self.0.dwStateAction = WTD_STATEACTION_CLOSE;
            let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
            // Close the state from the same action, still borrowing its input.
            unsafe {
                WinVerifyTrust(
                    null_mut(),
                    &mut action,
                    (&mut self.0 as *mut WINTRUST_DATA).cast(),
                )
            };
        }
    }
}

fn read_signer(state: &WINTRUST_DATA) -> Option<SignerFields> {
    // These objects are owned by WinTrust, and all data is copied before the
    // provider state closes. Index zero is the actual signer, not a timestamp.
    unsafe {
        let data = WTHelperProvDataFromStateData(state.hWVTStateData);
        if data.is_null() {
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(data, 0, 0, 0);
        let leaf = WTHelperGetProvCertFromChain(signer, 0)
            .as_ref()?
            .pCert
            .as_ref()?;
        let last = signer.as_ref()?.csCertChain.checked_sub(1)?;
        let root = WTHelperGetProvCertFromChain(signer, last).as_ref()?;
        if root.fTrustedRoot == 0 {
            return None;
        }
        let root = root.pCert.as_ref()?;
        if root.pbCertEncoded.is_null() || root.cbCertEncoded == 0 {
            return None;
        }
        Some(SignerFields {
            common_name: name(leaf, c"2.5.4.3")?,
            organization: name(leaf, c"2.5.4.10")?,
            root_der: std::slice::from_raw_parts(root.pbCertEncoded, root.cbCertEncoded as usize)
                .to_vec(),
        })
    }
}

fn name(cert: &CERT_CONTEXT, oid: &std::ffi::CStr) -> Option<String> {
    // CERT_NAME_ATTR_TYPE takes a terminated ANSI OID and emits UTF-16.
    let oid = oid.as_ptr().cast_mut().cast();
    let len = unsafe { CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, oid, null_mut(), 0) };
    if len == 0 || len > 32768 {
        return None;
    }
    let mut value = vec![0; len as usize];
    let read =
        unsafe { CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, oid, value.as_mut_ptr(), len) };
    if read != len || value.pop() != Some(0) || value.contains(&0) {
        return None;
    }
    String::from_utf16(&value).ok()
}

#[derive(Clone, Copy, Debug)]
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
    admin: Rc<CatalogAdmin>,
    image: &'a LockedImageFile,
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
        let admin = Rc::new(CatalogAdmin::open(algorithm)?);
        let hash: Rc<[u8]> = admin.hash(image, algorithm)?.into();
        let mut current = admin.next(&hash, None)?;
        let mut count = 0;
        while let Some(entry) = current {
            count += 1;
            // A truncated enumeration cannot establish that all signers agree.
            if count > MAX_CATALOG_ENTRIES {
                return Err(io::Error::other("catalog enumeration exceeded its bound"));
            }
            let catalog = open_catalog(&entry.path()?)?;
            if seen.insert(file_identity(catalog.file())?) {
                matches.push(CatalogMember {
                    admin: Rc::clone(&admin),
                    image,
                    hash: Rc::clone(&hash),
                    catalog,
                });
            }
            current = admin.next(&hash, Some(entry))?;
        }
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
    if !ordinal_eq_ignore_case(&actual, &format!(r"\\?\{path}")) {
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
        if !std::ptr::eq(self.image, member.image) || !std::ptr::eq(catalog.image, &member.catalog)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // WinTrust opens the catalog by name. Keep the original catalog and
        // walked leaf open for read sharing only, and keep every ancestor open
        // without delete sharing so their names cannot be replaced underneath it.
        catalog.recheck_provider_file()?;
        let facts = catalog_facts(member, &self.provider_path, &catalog.provider_path);
        catalog.recheck_provider_file()?;
        facts
    }
}

fn catalog_facts(
    member: &CatalogMember<'_>,
    path: &Path,
    catalog: &Path,
) -> io::Result<AuthenticodeFacts> {
    let path = wide_path(path)?;
    let catalog = wide_path(catalog)?;
    let mut hash = member.hash.to_vec();
    let tag: Vec<u16> = hash
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<String>()
        .encode_utf16()
        .chain([0])
        .collect();
    let mut member = WINTRUST_CATALOG_INFO {
        cbStruct: size_of::<WINTRUST_CATALOG_INFO>() as u32,
        pcwszCatalogFilePath: catalog.as_ptr(),
        pcwszMemberTag: tag.as_ptr(),
        pcwszMemberFilePath: path.as_ptr(),
        hMemberFile: member.image.file().as_raw_handle(),
        pbCalculatedFileHash: hash.as_mut_ptr(),
        cbCalculatedFileHash: hash.len() as u32,
        hCatAdmin: member.admin.0,
        ..Default::default()
    };
    Ok(ProviderState::new(
        WTD_CHOICE_CATALOG,
        WINTRUST_DATA_0 {
            pCatalog: &mut member,
        },
    )
    .reading())
}
