//! Native measurements only. None of these readings can admit an identity.

use super::*;
use std::ffi::CStr;
use std::fmt::Write as _;
use std::os::windows::fs::FileExt;
use windows_sys::core::{GUID, PCSTR};
use windows_sys::Win32::Security::Cryptography::{
    CertCloseStore, CertCreateCTLContext, CertFindCertificateInStore, CertFreeCertificateChain,
    CertFreeCertificateContext, CertGetCertificateChain, CertGetCertificateContextProperty,
    CertOpenStore, CertVerifyCertificateChainPolicy, CryptMsgClose, CryptMsgControl,
    CryptMsgGetParam, CryptMsgOpenToDecode, CryptMsgUpdate, Sip::CryptSIPRetrieveSubjectGuid,
    CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL, CERT_CHAIN_CONTEXT, CERT_CHAIN_PARA,
    CERT_CHAIN_POLICY_AUTHENTICODE, CERT_CHAIN_POLICY_MICROSOFT_ROOT, CERT_CHAIN_POLICY_PARA,
    CERT_CHAIN_POLICY_STATUS, CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY,
    CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT, CERT_FIND_SUBJECT_CERT, CERT_INFO,
    CERT_SHA256_HASH_PROP_ID, CERT_STORE_PROV_MSG, CERT_USAGE_MATCH, CMSG_CTRL_VERIFY_SIGNATURE_EX,
    CMSG_CTRL_VERIFY_SIGNATURE_EX_PARA, CMSG_SIGNED, CMSG_SIGNER_CERT_INFO_PARAM,
    CMSG_SIGNER_COUNT_PARAM, CMSG_SIGNER_INFO, CMSG_SIGNER_INFO_PARAM, CMSG_TYPE_PARAM,
    CMSG_VERIFY_SIGNER_CERT, CTL_USAGE, HCERTSTORE, PKCS_7_ASN_ENCODING, USAGE_MATCH_TYPE_AND,
    X509_ASN_ENCODING,
};

const ENCODING: u32 = X509_ASN_ENCODING | PKCS_7_ASN_ENCODING;

#[test]
fn windows_measures_catalog_byte_routes() {
    let system = crate::windows_system_directory().unwrap();
    for name in ["cmd.exe", "notepad.exe"] {
        let image = lock_image_file(&system.join(name)).unwrap();
        let namespace = image.device_namespace().unwrap();
        let candidates = namespace.catalog_matches().unwrap();
        assert!(!candidates.is_empty(), "{name}: no indexed catalogs");
        let ids: HashSet<_> = candidates
            .iter()
            .map(|member| file_identity(member.catalog.file()).unwrap())
            .collect();
        let hashes = ALGORITHMS.map(|algorithm| {
            let hash = CatalogAdmin::open(algorithm)
                .and_then(|admin| admin.hash(&image, algorithm))
                .unwrap();
            (algorithm, hash)
        });
        let (other_name, other_bytes) = unrelated_bytes(name, &ids);
        for (index, member) in candidates.iter().enumerate() {
            let catalog = member.catalog_namespace().unwrap();
            let label = format!("{name} catalog {}", index + 1);
            let mut bytes = read_once(&member.catalog).unwrap();
            let named = catalog_with(
                member,
                &namespace.provider_path,
                &catalog.provider_path,
                None,
                ProviderState::reading,
            )
            .unwrap();
            println!(
                "catalog-bytes {label}: name-based WinTrust={}",
                status(&named)
            );
            match subject_guid(&member.catalog, &catalog.provider_path) {
                Ok(subject) => {
                    let code = blob_status(&mut bytes.clone(), subject);
                    println!(
                        "catalog-bytes {label}: A WTD_CHOICE_BLOB={code} ({:#010x})",
                        code as u32
                    );
                    let code = blob_status(&mut read_once(&image).unwrap(), subject);
                    println!(
                        "catalog-bytes {label}: A PE bytes with catalog SIP={code} ({:#010x})",
                        code as u32
                    );
                }
                Err(error) => println!("catalog-bytes {label}: A catalog SIP discovery={error:?}"),
            }

            report_bytes(&label, &bytes, &hashes, &named);
            report_bytes(
                &format!("{label} crossed with {other_name}"),
                &other_bytes,
                &hashes,
                &named,
            );
            let flip =
                signature_byte(&bytes).expect("locate a byte of the catalog's PKCS#7 signature");
            bytes[flip] ^= 1;
            report_bytes(
                &format!("{label} one-byte signature change at {flip}"),
                &bytes,
                &hashes,
                &named,
            );
        }
    }
}

fn read_once(held: &LockedImageFile) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 64 * 1024 * 1024;
    let file = held.file();
    let length = file.metadata()?.len();
    if !(1..=LIMIT).contains(&length) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; length as usize];
    let mut offset = 0;
    while offset < bytes.len() {
        let count = file.seek_read(&mut bytes[offset..], offset as u64)?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        offset += count;
    }
    if file.metadata()?.len() != offset as u64 {
        return Err(io::Error::other(
            "held byte count differs from the final file size",
        ));
    }
    Ok(bytes)
}

pub(super) fn unrelated_bytes(
    name: &str,
    ids: &HashSet<crate::FileIdentity>,
) -> (&'static str, Vec<u8>) {
    for (other_name, path) in built_in_paths() {
        if other_name == name || !path.try_exists().unwrap() {
            continue;
        }
        let image = lock_image_file(&path).unwrap();
        let namespace = image.device_namespace().unwrap();
        let matches = namespace.catalog_matches().unwrap();
        if let Some(other) = matches
            .iter()
            .find(|m| !ids.contains(&file_identity(m.catalog.file()).unwrap()))
        {
            return (other_name, read_once(&other.catalog).unwrap());
        }
    }
    panic!("{name}: no distinct catalog among the other fixtures");
}

fn subject_guid(held: &LockedImageFile, path: &Path) -> io::Result<GUID> {
    let path = wide_path(path)?;
    let mut subject = GUID::default();
    // Let Windows identify the subject interface package from the retained catalog.
    if unsafe {
        CryptSIPRetrieveSubjectGuid(path.as_ptr(), held.file().as_raw_handle(), &mut subject)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(subject)
}

fn blob_status(bytes: &mut [u8], subject: GUID) -> i32 {
    let name = windows_sys::core::w!("held catalog bytes");
    let mut blob = WINTRUST_BLOB_INFO {
        cbStruct: size_of::<WINTRUST_BLOB_INFO>() as u32,
        gSubject: subject,
        pcwszDisplayName: name,
        cbMemObject: bytes.len() as u32,
        pbMemObject: bytes.as_mut_ptr(),
        ..Default::default()
    };
    // Use the same WinTrust action, revocation flags, and state cleanup as the
    // existing catalog call. The display name does not locate a file.
    ProviderState::new(WTD_CHOICE_BLOB, WINTRUST_DATA_0 { pBlob: &mut blob })
        .read_with(|status| status, |_| 0)
}

struct Message(*mut std::ffi::c_void);

impl Drop for Message {
    fn drop(&mut self) {
        // The successful decode opened this message.
        unsafe { CryptMsgClose(self.0) };
    }
}

impl Message {
    fn decode(bytes: &[u8]) -> io::Result<Self> {
        // Let CryptoAPI decode the PKCS#7 header, then check the message type.
        let handle = unsafe { CryptMsgOpenToDecode(ENCODING, 0, 0, 0, null(), null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let message = Self(handle);
        if unsafe { CryptMsgUpdate(message.0, bytes.as_ptr(), bytes.len() as u32, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let kind = message.param(CMSG_TYPE_PARAM, 0, size_of::<u32>())?;
        if unsafe { *kind.as_ptr().cast::<u32>() } != CMSG_SIGNED {
            return Err(io::Error::other(
                "catalog bytes did not decode as signed PKCS#7",
            ));
        }
        Ok(message)
    }

    fn param(&self, kind: u32, index: u32, minimum: usize) -> io::Result<Vec<usize>> {
        let mut len = 0;
        // The decoded message is live; the initial query only returns a size.
        if unsafe { CryptMsgGetParam(self.0, kind, index, null_mut(), &mut len) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if !(minimum..=64 * 1024 * 1024).contains(&(len as usize)) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut words = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
        let mut written = len;
        // The buffer is pointer-aligned for Windows structs with interior pointers.
        if unsafe { CryptMsgGetParam(self.0, kind, index, words.as_mut_ptr().cast(), &mut written) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        if written != len {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(words)
    }

    fn signer_count(&self) -> io::Result<u32> {
        let data = self.param(CMSG_SIGNER_COUNT_PARAM, 0, size_of::<u32>())?;
        let count = unsafe { *data.as_ptr().cast::<u32>() };
        if !(1..=16).contains(&count) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(count)
    }

    fn store(&self) -> io::Result<Store> {
        // CERT_STORE_PROV_MSG reads certificates embedded in this message.
        let handle = unsafe { CertOpenStore(CERT_STORE_PROV_MSG, ENCODING, 0, 0, self.0.cast()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Store(handle))
    }

    fn signer(&self, store: &Store, index: u32) -> io::Result<Cert> {
        let id = self.param(CMSG_SIGNER_CERT_INFO_PARAM, index, size_of::<CERT_INFO>())?;
        // The indexed signer's issuer and serial select its message-store certificate.
        let cert = unsafe {
            CertFindCertificateInStore(
                store.0,
                ENCODING,
                0,
                CERT_FIND_SUBJECT_CERT,
                id.as_ptr().cast(),
                null(),
            )
        };
        if cert.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Cert(cert))
    }

    fn signature(&self, signer: &Cert, index: u32) -> io::Result<()> {
        let params = CMSG_CTRL_VERIFY_SIGNATURE_EX_PARA {
            cbSize: size_of::<CMSG_CTRL_VERIFY_SIGNATURE_EX_PARA>() as u32,
            hCryptProv: 0,
            dwSignerIndex: index,
            dwSignerType: CMSG_VERIFY_SIGNER_CERT,
            pvSigner: signer.0.cast_mut().cast(),
        };
        // Check the signature on the decoded content, using that indexed certificate.
        if unsafe {
            CryptMsgControl(
                self.0,
                0,
                CMSG_CTRL_VERIFY_SIGNATURE_EX,
                (&params as *const CMSG_CTRL_VERIFY_SIGNATURE_EX_PARA).cast(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

struct Store(HCERTSTORE);

impl Drop for Store {
    fn drop(&mut self) {
        unsafe { CertCloseStore(self.0, 0) };
    }
}

struct Cert(*const CERT_CONTEXT);

impl Drop for Cert {
    fn drop(&mut self) {
        unsafe { CertFreeCertificateContext(self.0) };
    }
}

struct Chain(*const CERT_CHAIN_CONTEXT);

impl Drop for Chain {
    fn drop(&mut self) {
        unsafe { CertFreeCertificateChain(self.0) };
    }
}

impl Chain {
    fn read(signer: &Cert, store: &Store) -> io::Result<Self> {
        let mut code_signing = c"1.3.6.1.5.5.7.3.3".as_ptr().cast_mut().cast();
        let params = CERT_CHAIN_PARA {
            cbSize: size_of::<CERT_CHAIN_PARA>() as u32,
            RequestedUsage: CERT_USAGE_MATCH {
                dwType: USAGE_MATCH_TYPE_AND,
                Usage: CTL_USAGE {
                    cUsageIdentifier: 1,
                    rgpszUsageIdentifier: &mut code_signing,
                },
            },
            ..Default::default()
        };
        let mut chain = null_mut();
        let flags = CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT
            | CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY
            | CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL;
        // Both chain construction and revocation checking use only cached URLs.
        if unsafe {
            CertGetCertificateChain(
                null_mut(),
                signer.0,
                null(),
                store.0,
                &params,
                flags,
                null(),
                &mut chain,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if chain.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self(chain))
    }

    fn policy(&self, kind: PCSTR) -> io::Result<u32> {
        let params = CERT_CHAIN_POLICY_PARA {
            cbSize: size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
            ..Default::default()
        };
        let mut result = CERT_CHAIN_POLICY_STATUS {
            cbSize: size_of::<CERT_CHAIN_POLICY_STATUS>() as u32,
            ..Default::default()
        };
        if unsafe { CertVerifyCertificateChainPolicy(kind, self.0, &params, &mut result) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(result.dwError)
    }

    fn root(&self) -> Option<&CERT_CONTEXT> {
        // A single simple chain makes its terminal certificate unambiguous.
        // All pointers belong to the held chain context until it drops.
        unsafe {
            let context = self.0.as_ref()?;
            if context.cChain != 1 {
                return None;
            }
            let chain = (*context.rgpChain.as_ref()?).as_ref()?;
            let last = chain.cElement.checked_sub(1)?;
            if chain.rgpElement.is_null() {
                return None;
            }
            (*chain.rgpElement.add(last as usize))
                .as_ref()?
                .pCertContext
                .as_ref()
        }
    }
}

fn report_bytes(
    label: &str,
    bytes: &[u8],
    hashes: &[(CatalogAlgorithm, Vec<u8>)],
    named: &AuthenticodeFacts,
) {
    if let Err(error) = report_ctl(label, bytes, hashes) {
        println!("catalog-bytes {label}: B CertCreateCTLContext/readout={error:?}");
    }
    let result = (|| {
        let message = Message::decode(bytes).inspect_err(|error| {
            println!("catalog-bytes {label}: B PKCS#7 decode={error:?}");
        })?;
        let store = message.store()?;
        let count = message.signer_count()?;
        println!("catalog-bytes {label}: B message signers={count}");
        for index in 0..count {
            if let Err(error) = report_signer(label, &message, &store, index, named) {
                println!("catalog-bytes {label}: B signer[{index}] readout={error:?}");
            }
        }
        Ok::<_, io::Error>(())
    })();
    if let Err(error) = result {
        println!("catalog-bytes {label}: B message/store={error:?}");
    }
}

fn report_signer(
    label: &str,
    message: &Message,
    store: &Store,
    index: u32,
    named: &AuthenticodeFacts,
) -> io::Result<()> {
    let signer = message.signer(store, index)?;
    let signature = message.signature(&signer, index);
    println!("catalog-bytes {label}: B signer[{index}] CryptMsgControl signature={signature:?}");
    let chain = Chain::read(&signer, store)?;
    let errors = unsafe { (*chain.0).TrustStatus.dwErrorStatus };
    let authenticode = chain.policy(CERT_CHAIN_POLICY_AUTHENTICODE);
    let microsoft = chain.policy(CERT_CHAIN_POLICY_MICROSOFT_ROOT);
    println!("catalog-bytes {label}: B signer[{index}] chain errors={errors:#010x}, Authenticode policy={authenticode:?}, Microsoft-root policy={microsoft:?}");
    let cert = unsafe { signer.0.as_ref() }.ok_or(io::ErrorKind::InvalidData)?;
    let cn = name(cert, c"2.5.4.3");
    let org = name(cert, c"2.5.4.10");
    let root = chain.root();
    let root_cn = root.and_then(|root| name(root, c"2.5.4.3"));
    let root_hash = root.and_then(root_thumbprint);
    let same = match (named, &cn, &org, root) {
        (AuthenticodeFacts::Signer(named), Some(cn), Some(org), Some(root))
            if !root.pbCertEncoded.is_null() && root.cbCertEncoded != 0 =>
        {
            let der = unsafe {
                std::slice::from_raw_parts(root.pbCertEncoded, root.cbCertEncoded as usize)
            };
            Some(*cn == named.common_name && *org == named.organization && der == named.root_der)
        }
        _ => None,
    };
    println!("catalog-bytes {label}: B signer[{index}] CN={cn:?}, O={org:?}, root CN={root_cn:?}, root SHA-256={root_hash:?}, same CN/O/root DER as name-based WinTrust={same:?}");
    Ok(())
}

fn root_thumbprint(cert: &CERT_CONTEXT) -> Option<String> {
    let mut hash = [0u8; 32];
    let mut len = hash.len() as u32;
    if unsafe {
        CertGetCertificateContextProperty(
            cert,
            CERT_SHA256_HASH_PROP_ID,
            hash.as_mut_ptr().cast(),
            &mut len,
        )
    } == 0
        || len as usize != hash.len()
    {
        return None;
    }
    Some(hex(&hash))
}

fn hex(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(result, "{byte:02X}").unwrap();
    }
    result
}

fn report_ctl(label: &str, bytes: &[u8], hashes: &[(CatalogAlgorithm, Vec<u8>)]) -> io::Result<()> {
    // Decode the certificate trust list from the same bytes as the signed message.
    let context = unsafe { CertCreateCTLContext(ENCODING, bytes.as_ptr(), bytes.len() as u32) };
    if context.is_null() {
        return Err(io::Error::last_os_error());
    }
    let context = CatalogContext(context);
    let info = unsafe { (*context.0).pCtlInfo.as_ref() }.ok_or(io::ErrorKind::InvalidData)?;
    let usage = info.SubjectUsage;
    if usage.cUsageIdentifier > 128 || info.cCTLEntry > 1024 * 1024 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // The decoded certificate trust list keeps both arrays alive for this read.
    let usages: Vec<_> =
        unsafe { native_slice(usage.rgpszUsageIdentifier, usage.cUsageIdentifier)? }
            .iter()
            .map(|&oid| oid_text(oid.cast()))
            .collect();
    let algorithm = oid_text(info.SubjectAlgorithm.pszObjId.cast());
    let entries = unsafe { native_slice(info.rgCTLEntry, info.cCTLEntry)? };
    let lengths: std::collections::BTreeSet<_> =
        entries.iter().map(|e| e.SubjectIdentifier.cbData).collect();
    let catalog_usage = usages
        .iter()
        .any(|oid| oid.as_deref() == Some("1.3.6.1.4.1.311.12.1.1"));
    println!("catalog-bytes {label}: B CTL usage={usages:?}, catalog-list usage={catalog_usage}, subject algorithm={algorithm:?}, subject count={}, byte lengths={lengths:?}", entries.len());
    for (algorithm, hash) in hashes {
        let exact = |bytes: &[u8]| {
            entries.iter().any(|entry| {
                let id = entry.SubjectIdentifier;
                id.cbData as usize == bytes.len()
                    && !id.pbData.is_null()
                    && unsafe { std::slice::from_raw_parts(id.pbData, bytes.len()) } == bytes
            })
        };
        // Report binary subject identifiers separately from catalog reference
        // tags, which some catalogs encode as terminated UTF-16 hex strings.
        let tag: Vec<u8> = hex(hash)
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        println!("catalog-bytes {label}: B CTL {algorithm:?} raw digest subject={}, UTF-16 tag subject={}, terminated UTF-16 tag subject={}", exact(hash), exact(&tag[..tag.len() - 2]), exact(&tag));
    }
    Ok(())
}

// The caller must retain the decoded Windows record which owns this array.
unsafe fn native_slice<'a, T>(pointer: *const T, count: u32) -> io::Result<&'a [T]> {
    if count == 0 {
        return Ok(&[]);
    }
    if pointer.is_null() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // The caller holds the decoded Windows record which owns this array.
    Ok(unsafe { std::slice::from_raw_parts(pointer, count as usize) })
}

fn oid_text(oid: *const std::ffi::c_char) -> Option<String> {
    if oid.is_null() {
        return None;
    }
    // Windows stores these object identifiers as NUL-terminated strings.
    Some(
        unsafe { CStr::from_ptr(oid) }
            .to_string_lossy()
            .into_owned(),
    )
}

pub(super) fn signature_byte(bytes: &[u8]) -> io::Result<usize> {
    let message = Message::decode(bytes)?;
    let info = message.param(CMSG_SIGNER_INFO_PARAM, 0, size_of::<CMSG_SIGNER_INFO>())?;
    // Select signer zero only to locate one test mutation. The measurement
    // reports every signer independently and trusts none of them.
    let signature = unsafe { (*info.as_ptr().cast::<CMSG_SIGNER_INFO>()).EncryptedHash };
    if signature.pbData.is_null() || !(1..=bytes.len()).contains(&(signature.cbData as usize)) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let signature =
        unsafe { std::slice::from_raw_parts(signature.pbData, signature.cbData as usize) };
    let mut appearances = bytes
        .windows(signature.len())
        .enumerate()
        .filter(|(_, candidate)| *candidate == signature);
    let (start, _) = appearances.next().ok_or(io::ErrorKind::NotFound)?;
    if appearances.next().is_some() {
        return Err(io::Error::other(
            "catalog signature occurs more than once in the encoded message",
        ));
    }
    // Flip a payload bit rather than a tag/length byte, so the signature check
    // sees a changed signature in an otherwise decodable message.
    Ok(start + signature.len() / 2)
}
