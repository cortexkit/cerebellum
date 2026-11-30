//! The former provider input, only for comparing and pinning native test observations.

use super::*;
use windows_sys::Win32::Security::Cryptography::{
    CertFreeCTLContext, CryptQueryObject, CERT_QUERY_CONTENT_FLAG_CTL,
    CERT_QUERY_FORMAT_FLAG_BINARY, CERT_QUERY_OBJECT_BLOB, CRYPT_INTEGER_BLOB, CTL_CONTEXT,
};

pub(super) struct CatalogContext(pub(super) *mut CTL_CONTEXT);

impl Drop for CatalogContext {
    fn drop(&mut self) {
        unsafe { CertFreeCTLContext(self.0) };
    }
}

impl CatalogContext {
    pub(super) fn from_file(file: &LockedImageFile) -> io::Result<Self> {
        let mut bytes = catalog_bytes::read_catalog(file.file())?;
        let blob = CRYPT_INTEGER_BLOB {
            cbData: bytes.len() as u32,
            pbData: bytes.as_mut_ptr(),
        };
        let mut context = null_mut();
        // No file is opened by the decoder; the context owns its returned bytes.
        if unsafe {
            CryptQueryObject(
                CERT_QUERY_OBJECT_BLOB,
                (&blob as *const CRYPT_INTEGER_BLOB).cast(),
                CERT_QUERY_CONTENT_FLAG_CTL,
                CERT_QUERY_FORMAT_FLAG_BINARY,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut context,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if context.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self(context.cast()))
    }
}

pub(super) fn catalog_with<T>(
    member: &CatalogMember<'_>,
    path: &Path,
    catalog: &Path,
    context: Option<&CatalogContext>,
    read: impl FnOnce(ProviderState) -> T,
) -> io::Result<T> {
    let path = wide_path(path)?;
    let catalog = wide_path(catalog)?;
    let mut hash = member.hash.to_vec();
    let tag = member_tag(&hash);
    let mut input = WINTRUST_CATALOG_INFO {
        cbStruct: size_of::<WINTRUST_CATALOG_INFO>() as u32,
        pcwszCatalogFilePath: catalog.as_ptr(),
        pcwszMemberTag: tag.as_ptr(),
        pcwszMemberFilePath: path.as_ptr(),
        hMemberFile: member.image.file().as_raw_handle(),
        pbCalculatedFileHash: hash.as_mut_ptr(),
        cbCalculatedFileHash: hash.len() as u32,
        pcCatalogContext: context.map_or(null_mut(), |context| context.0),
        hCatAdmin: member.admin.0,
        ..Default::default()
    };
    Ok(read(ProviderState::new(
        WTD_CHOICE_CATALOG,
        WINTRUST_DATA_0 {
            pCatalog: &mut input,
        },
    )))
}
