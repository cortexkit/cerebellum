//! Read one held catalog's signed subjects and message signer without building a chain.

use super::{CatalogAdmin, CatalogAlgorithm, LockedImageFile};
use std::ffi::{c_void, CStr};
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::fs::FileExt;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Security::Cryptography::{
    CertCloseStore, CertCreateCTLContext, CertFindCertificateInStore, CertFreeCTLContext,
    CertFreeCertificateContext, CertOpenStore, CryptMsgControl, CryptMsgGetParam, CERT_CONTEXT,
    CERT_FIND_SUBJECT_CERT, CERT_INFO, CERT_STORE_PROV_MSG, CMSG_CTRL_VERIFY_SIGNATURE_EX,
    CMSG_CTRL_VERIFY_SIGNATURE_EX_PARA, CMSG_SIGNED, CMSG_SIGNER_CERT_INFO_PARAM,
    CMSG_SIGNER_COUNT_PARAM, CMSG_TYPE_PARAM, CMSG_VERIFY_SIGNER_CERT, CTL_CONTEXT, CTL_INFO,
    HCERTSTORE, PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
};

const ENCODING: u32 = X509_ASN_ENCODING | PKCS_7_ASN_ENCODING;
const MAX_CATALOG_BYTES: usize = 64 * 1024 * 1024;
const CATALOG_LIST: &CStr = c"1.3.6.1.4.1.311.12.1.1";
const CATALOG_LIST_MEMBER: &CStr = c"1.3.6.1.4.1.311.12.1.2";
const CATALOG_LIST_MEMBER2: &CStr = c"1.3.6.1.4.1.311.12.1.3";

pub(super) struct CatalogProof {
    pub(super) admin: CatalogAdmin,
    pub(super) digest: Vec<u8>,
    pub(super) leaf_der: Vec<u8>,
}

pub(super) fn read_catalog(file: &File) -> io::Result<Vec<u8>> {
    let length = file.metadata()?.len();
    read_once(
        length,
        |buffer, offset| file.seek_read(buffer, offset),
        || Ok(file.metadata()?.len()),
    )
}

fn read_once(
    length: u64,
    mut read: impl FnMut(&mut [u8], u64) -> io::Result<usize>,
    length_after: impl FnOnce() -> io::Result<u64>,
) -> io::Result<Vec<u8>> {
    if !(1..=MAX_CATALOG_BYTES as u64).contains(&length) {
        return Err(invalid("catalog byte count out of range"));
    }
    let mut bytes = vec![0; length as usize];
    let mut offset = 0;
    while offset < bytes.len() {
        let count = read(&mut bytes[offset..], offset as u64)?;
        if count == 0 {
            break;
        }
        offset += count;
    }
    let after = length_after()?;
    if offset as u64 != length || after != length {
        return Err(invalid("catalog byte count changed or read was short"));
    }
    Ok(bytes)
}

pub(super) fn prove(bytes: &[u8], member: &LockedImageFile) -> io::Result<CatalogProof> {
    let ctl = Ctl::decode(bytes)?;
    let algorithm = ctl.catalog_algorithm()?;
    let admin = CatalogAdmin::open(algorithm)?;
    let digest = admin.hash(member, algorithm)?;
    if !ctl.has_subject(&digest)? {
        return Err(invalid("catalog CTL does not list the held member digest"));
    }
    let leaf_der = ctl.message()?.verified_single_leaf()?;
    Ok(CatalogProof {
        admin,
        digest,
        leaf_der,
    })
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

struct Ctl(*mut CTL_CONTEXT);

impl Drop for Ctl {
    fn drop(&mut self) {
        // The context owns the decoded trust list and message.
        unsafe { CertFreeCTLContext(self.0) };
    }
}

impl Ctl {
    fn decode(bytes: &[u8]) -> io::Result<Self> {
        let length =
            u32::try_from(bytes.len()).map_err(|_| invalid("catalog byte count out of range"))?;
        // Decode the exact byte buffer held by the caller; no file or store is opened.
        let context = unsafe { CertCreateCTLContext(ENCODING, bytes.as_ptr(), length) };
        if context.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(context))
    }

    fn info(&self) -> io::Result<&CTL_INFO> {
        // The context owns this pointer for the lifetime of the borrow.
        unsafe { (*self.0).pCtlInfo.as_ref() }.ok_or_else(|| invalid("catalog CTL data is absent"))
    }

    fn catalog_algorithm(&self) -> io::Result<CatalogAlgorithm> {
        let info = self.info()?;
        let usage = info.SubjectUsage;
        // The decoded CTL owns its usage array and NUL-terminated identifiers.
        let usages =
            unsafe { decoded_array(usage.rgpszUsageIdentifier, usage.cUsageIdentifier, 128)? };
        if !usages
            .iter()
            .any(|&oid| unsafe { decoded_oid(oid.cast()) } == Some(CATALOG_LIST))
        {
            return Err(invalid("catalog CTL lacks catalog-list usage"));
        }
        algorithm_for(unsafe { decoded_oid(info.SubjectAlgorithm.pszObjId.cast()) })
    }

    fn has_subject(&self, digest: &[u8]) -> io::Result<bool> {
        let info = self.info()?;
        // Both the entry array and subject bytes belong to the decoded CTL.
        let entries = unsafe { decoded_array(info.rgCTLEntry, info.cCTLEntry, 1024 * 1024)? };
        for entry in entries {
            let id = entry.SubjectIdentifier;
            if id.cbData as usize == digest.len()
                && unsafe { decoded_array(id.pbData, id.cbData, 32)? } == digest
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn message(&self) -> io::Result<Message<'_>> {
        // hCryptMsg is the decoded message containing this exact trust list;
        // borrowing it does not take over its cleanup from CertFreeCTLContext.
        let handle = unsafe { (*self.0).hCryptMsg };
        if handle.is_null() {
            return Err(invalid("catalog CTL has no signed message"));
        }
        Ok(Message {
            handle,
            _context: self,
        })
    }
}

fn algorithm_for(oid: Option<&CStr>) -> io::Result<CatalogAlgorithm> {
    match oid {
        Some(oid) if oid == CATALOG_LIST_MEMBER2 => Ok(CatalogAlgorithm::Sha256),
        Some(oid) if oid == CATALOG_LIST_MEMBER => Ok(CatalogAlgorithm::Sha1),
        _ => Err(invalid("unsupported catalog subject algorithm")),
    }
}

// The caller retains the Windows context owning the array for the borrow.
unsafe fn decoded_array<'a, T>(ptr: *const T, count: u32, limit: u32) -> io::Result<&'a [T]> {
    if count == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() || count > limit {
        return Err(invalid("invalid array in decoded catalog"));
    }
    Ok(unsafe { std::slice::from_raw_parts(ptr, count as usize) })
}

// Non-null identifiers are NUL-terminated within the retained CTL context.
unsafe fn decoded_oid<'a>(oid: *const std::ffi::c_char) -> Option<&'a CStr> {
    (!oid.is_null()).then(|| unsafe { CStr::from_ptr(oid) })
}

struct Message<'a> {
    handle: *mut c_void,
    _context: &'a Ctl,
}

impl Message<'_> {
    fn get(&self, kind: u32, into: *mut c_void, len: &mut u32) -> io::Result<()> {
        // The signed message is retained. The caller supplies either a zero
        // length probe or a buffer with the stated writable capacity.
        if unsafe { CryptMsgGetParam(self.handle, kind, 0, into, len) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn u32(&self, kind: u32) -> io::Result<u32> {
        let mut data = 0u32;
        let mut len = size_of::<u32>() as u32;
        self.get(kind, (&mut data as *mut u32).cast(), &mut len)?;
        if len as usize != size_of::<u32>() {
            return Err(invalid("invalid scalar in signed catalog message"));
        }
        Ok(data)
    }

    fn signer_id(&self) -> io::Result<Vec<usize>> {
        let mut len = 0;
        self.get(CMSG_SIGNER_CERT_INFO_PARAM, null_mut(), &mut len)?;
        if !(size_of::<CERT_INFO>()..=MAX_CATALOG_BYTES).contains(&(len as usize)) {
            return Err(invalid("invalid signer identifier size in catalog message"));
        }
        let mut data = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
        let mut written = len;
        self.get(
            CMSG_SIGNER_CERT_INFO_PARAM,
            data.as_mut_ptr().cast(),
            &mut written,
        )?;
        if written != len {
            return Err(invalid("catalog signer identifier size changed"));
        }
        Ok(data)
    }

    fn verified_single_leaf(&self) -> io::Result<Vec<u8>> {
        if self.u32(CMSG_TYPE_PARAM)? != CMSG_SIGNED {
            return Err(invalid("catalog message is not signed PKCS#7"));
        }
        require_single_signer(self.u32(CMSG_SIGNER_COUNT_PARAM)?)?;
        let id = self.signer_id()?;
        // This store contains certificates from the decoded message, not the
        // machine trust store. It is used only to locate the signature's key.
        let store =
            unsafe { CertOpenStore(CERT_STORE_PROV_MSG, ENCODING, 0, 0, self.handle.cast()) };
        if store.is_null() {
            return Err(io::Error::last_os_error());
        }
        let store = Store(store);
        let signer = unsafe {
            CertFindCertificateInStore(
                store.0,
                ENCODING,
                0,
                CERT_FIND_SUBJECT_CERT,
                id.as_ptr().cast(),
                null(),
            )
        };
        if signer.is_null() {
            return Err(io::Error::last_os_error());
        }
        let signer = Certificate(signer);
        let params = CMSG_CTRL_VERIFY_SIGNATURE_EX_PARA {
            cbSize: size_of::<CMSG_CTRL_VERIFY_SIGNATURE_EX_PARA>() as u32,
            hCryptProv: 0,
            dwSignerIndex: 0,
            dwSignerType: CMSG_VERIFY_SIGNER_CERT,
            pvSigner: signer.0.cast_mut().cast(),
        };
        // This message has exactly one signer. Check the signature with its
        // certificate; trust and timestamp validation are not done here.
        let ok = unsafe {
            CryptMsgControl(
                self.handle,
                0,
                CMSG_CTRL_VERIFY_SIGNATURE_EX,
                (&params as *const CMSG_CTRL_VERIFY_SIGNATURE_EX_PARA).cast(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let cert = unsafe { &*signer.0 };
        Ok(super::certificate_der(cert)
            .ok_or_else(|| invalid("catalog signer certificate bytes are absent"))?
            .to_vec())
    }
}

fn require_single_signer(count: u32) -> io::Result<()> {
    if count != 1 {
        return Err(invalid("catalog message does not have exactly one signer"));
    }
    Ok(())
}

struct Store(HCERTSTORE);

impl Drop for Store {
    fn drop(&mut self) {
        unsafe { CertCloseStore(self.0, 0) };
    }
}

struct Certificate(*const CERT_CONTEXT);

impl Drop for Certificate {
    fn drop(&mut self) {
        unsafe { CertFreeCertificateContext(self.0) };
    }
}

#[cfg(test)]
mod tests;
