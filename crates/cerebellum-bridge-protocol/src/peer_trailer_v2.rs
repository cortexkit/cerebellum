//! `CKPEER02` peer trailers: a signed statement at the end of a program image
//! that names the key which signed it.
//!
//! The bridge and the native host check each other's trailer on every connection
//! (see [`crate::peer_trust`]), and the release signs both programs with it. The
//! older `CKPEER01` trailers didn't say who signed. They count as no trailer.
//!
//! ```text
//! Linux:   image || payload || signature (64) || payload_len (u32 LE) || "CKPEER02"
//! Windows: image || payload || signature (64) || payload_len (u32 LE) || "CKPEER02" [|| certificate table]
//! ```
//!
//! The payload is key ID, role, target and version, each with a one-byte length
//! in front, then the SHA-256 of the image.
//!
//! On Windows the trailer goes in *before* Authenticode signing, because Windows
//! treats a file with bytes after its certificate table as unsigned.
//! Authenticode then rewrites two header fields and adds its table after the
//! trailer. The digest therefore leaves those two fields out, and the signer pads
//! the image so that the trailer ends at a multiple of 8, where the table can
//! start without padding of its own.
//!
//! Another team implements the same bytes independently. Any change to the
//! layout, a check, the order of checks or a refusal reason needs a new magic or
//! an agreed change on both sides.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    fs::File,
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    ops::Range,
};

mod pe;

const MAGIC: &[u8; 8] = b"CKPEER02";
const LEGACY_MAGIC: &[u8; 8] = b"CKPEER01";
const DOMAIN: &[u8] = b"cortexkit-peer-check/v2\0";
const SIGNATURE_LEN: usize = 64;
const LENGTH_LEN: usize = 4;
/// Everything in the trailer except the payload.
const OVERHEAD: usize = SIGNATURE_LEN + LENGTH_LEN + MAGIC.len();
const DIGEST_LEN: usize = 32;
const MAX_FIELD_LEN: usize = 64;
/// Four length bytes, one-byte key ID, target and version, and the shortest
/// role, `host`.
const MIN_PAYLOAD_LEN: usize = 4 + 1 + 4 + 1 + 1 + DIGEST_LEN;
const MAX_PAYLOAD_LEN: usize = 4 * (1 + MAX_FIELD_LEN) + DIGEST_LEN;
const HASH_CHUNK_LEN: usize = 64 * 1024;
/// Certificate tables start at a multiple of this.
const TABLE_ALIGNMENT: u64 = 8;
const TABLE_SIZES: std::ops::RangeInclusive<u64> = 8..=1024 * 1024;

/// The targets whose images are PE files. Any other target, including other
/// Windows targets, uses the plain layout and digest.
const WINDOWS_TARGETS: [&str; 2] = ["x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc"];

/// What the signed program is. Its peer names the role it expects.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PeerRole {
    Cerebellum,
    Host,
    /// Stands in for Chrome in tests. Every build can read this role, but only
    /// test builds ever expect it.
    TestParent,
}

impl PeerRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cerebellum => "cerebellum",
            Self::Host => "host",
            Self::TestParent => "test-parent",
        }
    }
}

impl std::str::FromStr for PeerRole {
    type Err = io::Error;

    fn from_str(value: &str) -> io::Result<Self> {
        match value {
            "cerebellum" => Ok(Self::Cerebellum),
            "host" => Ok(Self::Host),
            "test-parent" => Ok(Self::TestParent),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown peer role",
            )),
        }
    }
}

/// A key ID that matches the fleet key list's grammar,
/// `[a-z0-9][a-z0-9._:-]{0,63}`.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct KeyId(String);

impl KeyId {
    pub fn parse(value: &str) -> Option<Self> {
        let alphanumeric = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        let bytes = value.as_bytes();
        let valid = bytes.len() <= MAX_FIELD_LEN
            && bytes.first().is_some_and(alphanumeric)
            && bytes
                .iter()
                .all(|byte| alphanumeric(byte) || b"._:-".contains(byte));
        valid.then(|| Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a peer was refused. The reasons carry nothing from the file: its fields
/// are chosen by whoever wrote it, so they must not reach logs or messages.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    TrailerMissing,
    TrailerMalformed,
    LocalStateUnusable,
    UnknownKey,
    CompromisedKey,
    BadSignature,
    RoleOrTargetMismatch,
    ImageMismatch,
}

impl Refusal {
    /// The reason word shared with the other implementation of this format.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TrailerMissing => "trailer_missing",
            Self::TrailerMalformed => "trailer_malformed",
            Self::LocalStateUnusable => "local_state_unusable",
            Self::UnknownKey => "unknown_key",
            Self::CompromisedKey => "compromised_key",
            Self::BadSignature => "bad_signature",
            Self::RoleOrTargetMismatch => "role_or_target_mismatch",
            Self::ImageMismatch => "image_mismatch",
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for Refusal {}

/// The only refusals a key lookup can give.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LookupRefusal {
    /// The local key list couldn't be loaded or verified.
    LocalStateUnusable,
    UnknownKey,
    CompromisedKey,
}

impl From<LookupRefusal> for Refusal {
    fn from(refusal: LookupRefusal) -> Self {
        match refusal {
            LookupRefusal::LocalStateUnusable => Self::LocalStateUnusable,
            LookupRefusal::UnknownKey => Self::UnknownKey,
            LookupRefusal::CompromisedKey => Self::CompromisedKey,
        }
    }
}

/// The peer must not be used in either case. A failed read is kept apart from
/// the refusals because it says nothing about the image.
#[derive(Debug)]
pub enum VerifyError {
    Refused(Refusal),
    Read(io::Error),
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => refusal.fmt(f),
            Self::Read(_) => f.write_str("could not read the peer image"),
        }
    }
}

impl std::error::Error for VerifyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Refused(_) => None,
            Self::Read(error) => Some(error),
        }
    }
}

/// The peer checks around the trailer report I/O errors. This conversion keeps
/// the fixed refusal word, or the fixed text for a failed read, as the message.
impl From<VerifyError> for io::Error {
    fn from(error: VerifyError) -> Self {
        let kind = match &error {
            VerifyError::Refused(_) => io::ErrorKind::InvalidData,
            VerifyError::Read(error) => error.kind(),
        };
        Self::new(kind, error)
    }
}

impl From<Refusal> for VerifyError {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<io::Error> for VerifyError {
    fn from(error: io::Error) -> Self {
        Self::Read(error)
    }
}

/// Check the trailer and the image it covers, and return the signer's key ID.
/// The caller must record that ID with the connection, so that it can close the
/// connection if the key is later listed as compromised.
///
/// `image` must be the handle that the caller already opened and identified as
/// the peer's program. Reads block; the deadline is the caller's.
///
/// `lookup` gets the key ID once the trailer is well formed, at most once and
/// before any signature check. It should reload the local key list each time. The
/// image is hashed last, so only a peer with a valid signature for this role and
/// target can make the caller read a large file.
pub fn verify(
    image: &mut (impl Read + Seek),
    role: PeerRole,
    target: &str,
    lookup: impl FnOnce(&KeyId) -> Result<VerifyingKey, LookupRefusal>,
) -> Result<KeyId, VerifyError> {
    let file_len = image.seek(SeekFrom::End(0))?;
    let bounds = Bounds::find(image, file_len, target)?;
    let (payload_at, payload_len) = locate_payload(image, &bounds)?;

    let mut payload = [0; MAX_PAYLOAD_LEN];
    let payload = &mut payload[..payload_len];
    image.seek(SeekFrom::Start(payload_at))?;
    image.read_exact(payload)?;
    let mut signature = [0; SIGNATURE_LEN];
    image.read_exact(&mut signature)?;
    let fields = Payload::decode(payload).ok_or(Refusal::TrailerMalformed)?;

    let key = lookup(&fields.key_id).map_err(Refusal::from)?;
    key.verify_strict(&signed_message(payload), &Signature::from_bytes(&signature))
        .map_err(|_| Refusal::BadSignature)?;
    if fields.role != role || fields.target != target {
        return Err(Refusal::RoleOrTargetMismatch.into());
    }
    if digest_image(image, payload_at, &bounds.left_out)? != fields.digest {
        return Err(Refusal::ImageMismatch.into());
    }
    Ok(fields.key_id)
}

/// Where a trailer may lie, and which image bytes its digest leaves out.
struct Bounds {
    windows: bool,
    headers_end: u64,
    trailer_end: u64,
    /// In file order, and all before `headers_end`.
    left_out: [Range<u64>; 2],
}

impl Bounds {
    /// The expected target decides whether the file is read as PE. Letting the
    /// file's own content decide would let its author choose the digest rule.
    fn find(
        image: &mut (impl Read + Seek),
        file_len: u64,
        target: &str,
    ) -> Result<Self, VerifyError> {
        if !WINDOWS_TARGETS.contains(&target) {
            return Ok(Self {
                windows: false,
                headers_end: 0,
                trailer_end: file_len,
                left_out: [0..0, 0..0],
            });
        }
        let headers = pe::read_headers(image, file_len)?.ok_or(Refusal::TrailerMalformed)?;
        let trailer_end = match headers.certificate_table {
            None => file_len,
            Some(table) => {
                // The peer signature doesn't cover what follows the trailer, so
                // nothing but one table of limited size may be there.
                if !table.offset.is_multiple_of(TABLE_ALIGNMENT)
                    || !TABLE_SIZES.contains(&table.size)
                    || table.offset + table.size != file_len
                {
                    return Err(Refusal::TrailerMalformed.into());
                }
                table.offset
            }
        };
        Ok(Self {
            windows: true,
            headers_end: headers.end,
            trailer_end,
            left_out: headers.rewritten_by_signing,
        })
    }
}

/// Read the footer and return the payload's position and checked length.
fn locate_payload(
    image: &mut (impl Read + Seek),
    bounds: &Bounds,
) -> Result<(u64, usize), VerifyError> {
    let end = bounds.trailer_end;
    let magic_at = end
        .checked_sub(MAGIC.len() as u64)
        .ok_or(Refusal::TrailerMissing)?;
    if &read_at::<{ MAGIC.len() }>(image, magic_at)? != MAGIC {
        return Err(Refusal::TrailerMissing.into());
    }
    // Checked only now because CKPEER01 images were never padded: an older
    // Windows peer must be reported as having no CKPEER02 trailer, not a damaged
    // one.
    if bounds.windows && !end.is_multiple_of(TABLE_ALIGNMENT) {
        return Err(Refusal::TrailerMalformed.into());
    }
    let length_at = magic_at
        .checked_sub(LENGTH_LEN as u64)
        .ok_or(Refusal::TrailerMalformed)?;
    let payload_len = u32::from_le_bytes(read_at(image, length_at)?) as usize;
    if !(MIN_PAYLOAD_LEN..=MAX_PAYLOAD_LEN).contains(&payload_len) {
        return Err(Refusal::TrailerMalformed.into());
    }
    // The fields that the digest leaves out lie inside the headers, so a payload
    // that starts after the headers can't contain them.
    let payload_at = end
        .checked_sub((payload_len + OVERHEAD) as u64)
        .filter(|start| *start >= bounds.headers_end)
        .ok_or(Refusal::TrailerMalformed)?;
    Ok((payload_at, payload_len))
}

struct Payload<'a> {
    key_id: KeyId,
    role: PeerRole,
    target: &'a str,
    version: &'a str,
    digest: [u8; DIGEST_LEN],
}

impl<'a> Payload<'a> {
    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(MAX_PAYLOAD_LEN);
        for field in [
            self.key_id.as_str(),
            self.role.as_str(),
            self.target,
            self.version,
        ] {
            bytes.push(field.len() as u8);
            bytes.extend_from_slice(field.as_bytes());
        }
        bytes.extend_from_slice(&self.digest);
        bytes
    }

    /// `None` for any payload the signer couldn't have produced.
    fn decode(mut bytes: &'a [u8]) -> Option<Self> {
        Some(Self {
            key_id: KeyId::parse(take_field(&mut bytes)?)?,
            role: take_field(&mut bytes)?.parse().ok()?,
            target: take_field(&mut bytes)?,
            version: take_field(&mut bytes)?,
            digest: bytes.try_into().ok()?,
        })
    }
}

fn take_field<'a>(bytes: &mut &'a [u8]) -> Option<&'a str> {
    let (&len, rest) = bytes.split_first()?;
    let (field, rest) = rest.split_at_checked(len.into())?;
    *bytes = rest;
    std::str::from_utf8(field)
        .ok()
        .filter(|field| valid_text(field))
}

/// 1 to 64 printable ASCII characters, space included.
fn valid_text(text: &str) -> bool {
    (1..=MAX_FIELD_LEN).contains(&text.len()) && text.bytes().all(|b| matches!(b, b' '..=b'~'))
}

fn signed_message(payload: &[u8]) -> Vec<u8> {
    [DOMAIN, payload].concat()
}

/// Hash the bytes from the start of the file up to `end`, skipping `left_out`.
fn digest_image(
    image: &mut (impl Read + Seek),
    end: u64,
    left_out: &[Range<u64>; 2],
) -> io::Result<[u8; DIGEST_LEN]> {
    let [first, second] = left_out;
    let mut hasher = Sha256::new();
    let mut chunk = [0; HASH_CHUNK_LEN];
    for span in [0..first.start, first.end..second.start, second.end..end] {
        image.seek(SeekFrom::Start(span.start))?;
        let mut remaining = span.end - span.start;
        while remaining != 0 {
            let len = remaining.min(HASH_CHUNK_LEN as u64) as usize;
            image.read_exact(&mut chunk[..len])?;
            hasher.update(&chunk[..len]);
            remaining -= len as u64;
        }
    }
    Ok(hasher.finalize().into())
}

fn read_at<const N: usize>(image: &mut (impl Read + Seek), offset: u64) -> io::Result<[u8; N]> {
    let mut block = [0; N];
    image.seek(SeekFrom::Start(offset))?;
    image.read_exact(&mut block)?;
    Ok(block)
}

/// Lets [`append`] take its bytes back when signing fails.
pub trait Truncate {
    fn truncate(&mut self, len: u64) -> io::Result<()>;
}

impl Truncate for File {
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.set_len(len)
    }
}

impl Truncate for Cursor<Vec<u8>> {
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        let len = usize::try_from(len).map_err(|_| io::ErrorKind::InvalidInput)?;
        self.get_mut().truncate(len);
        Ok(())
    }
}

/// Why an image wasn't signed. The image has its original bytes again, except
/// after [`SignError::NotRestored`].
#[derive(Debug)]
pub enum SignError {
    /// A key ID, target or version that the verifier would call malformed.
    InvalidField,
    /// The image ends in a `CKPEER01` or `CKPEER02` magic, even if the rest of
    /// that trailer is damaged.
    AlreadySigned,
    /// The target is a Windows one, but the image isn't a usable PE32+ file.
    NotPe32Plus,
    /// Authenticode ran before the peer trailer was added.
    HasCertificateTable,
    /// The section table or the data of a section doesn't fit in the file, so
    /// Windows could load the trailer as a part of the program.
    SectionPastEnd,
    /// The verifier refused the finished image.
    SelfCheck(Refusal),
    Io(io::Error),
    /// Signing failed, and so did removing the bytes it had already written.
    /// Discard the image.
    NotRestored(io::Error),
}

impl fmt::Display for SignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField => f.write_str("invalid key ID, target or version"),
            Self::AlreadySigned => f.write_str("image already ends in peer trailer magic"),
            Self::NotPe32Plus => f.write_str("image for a Windows target isn't a valid PE32+ file"),
            Self::HasCertificateTable => {
                f.write_str("image already has a certificate table; add the peer trailer first")
            }
            Self::SectionPastEnd => {
                f.write_str("a section of the image reaches past the end of the file")
            }
            Self::SelfCheck(refusal) => write!(f, "the signed image doesn't verify: {refusal}"),
            Self::Io(_) => f.write_str("could not read or write the image"),
            Self::NotRestored(_) => {
                f.write_str("signing failed and the image could not be restored; discard it")
            }
        }
    }
}

impl std::error::Error for SignError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SelfCheck(refusal) => Some(refusal),
            Self::Io(error) | Self::NotRestored(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for SignError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Add a trailer to a finished image and check the result with [`verify`].
///
/// Run this after every step that changes the image, except Authenticode, which
/// must come after it. The handle must be readable and writable. The caller is
/// responsible for `key_id` naming `key` in the fleet key list and for that key
/// being active; the file alone can't show either.
pub fn append(
    image: &mut (impl Read + Write + Seek + Truncate),
    key: &SigningKey,
    key_id: &str,
    role: PeerRole,
    target: &str,
    version: &str,
) -> Result<(), SignError> {
    let key_id = KeyId::parse(key_id).ok_or(SignError::InvalidField)?;
    if !valid_text(target) || !valid_text(version) {
        return Err(SignError::InvalidField);
    }
    let image_len = image.seek(SeekFrom::End(0))?;
    if ends_in_trailer_magic(image, image_len)? {
        return Err(SignError::AlreadySigned);
    }
    let mut left_out = [0..0, 0..0];
    let mut padding = 0;
    if WINDOWS_TARGETS.contains(&target) {
        let headers = pe::read_headers(image, image_len)?.ok_or(SignError::NotPe32Plus)?;
        if let Some(table) = headers.certificate_table {
            let signed = table.offset <= image_len && ends_in_trailer_magic(image, table.offset)?;
            return Err(if signed {
                SignError::AlreadySigned
            } else {
                SignError::HasCertificateTable
            });
        }
        if !headers.sections_fit(image, image_len)? {
            return Err(SignError::SectionPastEnd);
        }
        left_out = headers.rewritten_by_signing;
        let fields_len = 4 + key_id.0.len() + role.as_str().len() + target.len() + version.len();
        let unpadded_end = image_len + (fields_len + DIGEST_LEN + OVERHEAD) as u64;
        padding = (unpadded_end.next_multiple_of(TABLE_ALIGNMENT) - unpadded_end) as usize;
    }

    let payload = Payload {
        key_id,
        role,
        target,
        version,
        digest: [0; DIGEST_LEN],
    };
    let result = write_and_check(image, key, payload, image_len, padding, &left_out);
    if result.is_err() {
        image.truncate(image_len).map_err(SignError::NotRestored)?;
    }
    result
}

fn write_and_check(
    image: &mut (impl Read + Write + Seek),
    key: &SigningKey,
    mut payload: Payload<'_>,
    image_len: u64,
    padding: usize,
    left_out: &[Range<u64>; 2],
) -> Result<(), SignError> {
    image.seek(SeekFrom::Start(image_len))?;
    image.write_all(&[0; TABLE_ALIGNMENT as usize][..padding])?;
    let payload_at = image_len + padding as u64;
    payload.digest = digest_image(image, payload_at, left_out)?;

    let mut trailer = payload.encode();
    let payload_len = trailer.len() as u32;
    let signature = key.sign(&signed_message(&trailer));
    trailer.extend_from_slice(&signature.to_bytes());
    trailer.extend_from_slice(&payload_len.to_le_bytes());
    trailer.extend_from_slice(MAGIC);
    image.seek(SeekFrom::Start(payload_at))?;
    image.write_all(&trailer)?;
    image.flush()?;

    verify(image, payload.role, payload.target, |key_id| {
        if *key_id == payload.key_id {
            Ok(key.verifying_key())
        } else {
            Err(LookupRefusal::UnknownKey)
        }
    })
    .map(|_| ())
    .map_err(|error| match error {
        VerifyError::Refused(refusal) => SignError::SelfCheck(refusal),
        VerifyError::Read(error) => SignError::Io(error),
    })
}

/// Whether the file ends in the magic of either trailer format, even if the rest
/// of that trailer is damaged.
pub fn has_trailer_marker(image: &mut (impl Read + Seek)) -> io::Result<bool> {
    let end = image.seek(SeekFrom::End(0))?;
    ends_in_trailer_magic(image, end)
}

fn ends_in_trailer_magic(image: &mut (impl Read + Seek), end: u64) -> io::Result<bool> {
    let Some(magic_at) = end.checked_sub(MAGIC.len() as u64) else {
        return Ok(false);
    };
    let magic = read_at(image, magic_at)?;
    Ok(&magic == MAGIC || &magic == LEGACY_MAGIC)
}
