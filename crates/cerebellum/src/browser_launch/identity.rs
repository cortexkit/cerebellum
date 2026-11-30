use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Guarantee established for the executable selected by launch policy.
///
/// A code-signing claim is an authenticated assertion by the signer, while an
/// image digest establishes only byte equality with a previously pinned image.
/// Keeping those guarantees as distinct variants prevents a digest from being
/// presented to a refusal caller as though it carried signing authenticity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "claim_kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExecutableIdentityClaim {
    CodeSigned {
        signing_identifier: String,
        unique_code_hash: String,
    },
    ImageDigest {
        sha256: String,
    },
    #[cfg(all(windows, feature = "windows-browser-release"))]
    WindowsImage {
        publisher: String,
        image_sha256: [u8; 32],
        volume_serial_number: u64,
        file_id: [u8; 16],
    },
}

impl ExecutableIdentityClaim {
    pub const fn claim_kind(&self) -> &'static str {
        match self {
            Self::CodeSigned { .. } => "code_signed",
            Self::ImageDigest { .. } => "image_digest",
            #[cfg(all(windows, feature = "windows-browser-release"))]
            Self::WindowsImage { .. } => "windows_image",
        }
    }

    /// Whether this observed claim satisfies the configured identity.
    ///
    /// Lives on the claim rather than at the verifier, so that each kind states
    /// its own comparison and a kind added later must state one too. A match
    /// written at a call site needs a catch-all, a catch-all answers `false`,
    /// and `false` here means MISMATCH -- so an unhandled kind would be
    /// reported as "the identity differed" when nothing compared it.
    ///
    /// Comparing a digest is not the same as producing one: Linux reads mapped
    /// images and attests the first image whose digest matches the configured
    /// identity. The configured digest must name the final binary: pinning a
    /// wrapper's digest attests and releases that wrapper before it can exec
    /// the real browser outside this barrier.
    pub fn matches_configured(&self, expected: &str) -> bool {
        match self {
            Self::CodeSigned {
                signing_identifier, ..
            } => expected == signing_identifier || expected == self.display_identity(),
            Self::ImageDigest { sha256 } => {
                expected == sha256 || expected == self.display_identity()
            }
            #[cfg(all(windows, feature = "windows-browser-release"))]
            Self::WindowsImage { publisher, .. } => expected == publisher,
        }
    }

    /// Render the platform identity for human-readable logs.
    pub fn display_identity(&self) -> String {
        match self {
            Self::CodeSigned {
                signing_identifier,
                unique_code_hash,
            } => format!("identifier={signing_identifier};cdhash={unique_code_hash}"),
            Self::ImageDigest { sha256 } => format!("sha256={sha256}"),
            #[cfg(all(windows, feature = "windows-browser-release"))]
            Self::WindowsImage { publisher, .. } => publisher.clone(),
        }
    }
}

/// What was verified about the executable FILE before any process was created.
///
/// Deliberately not the same type as [`ExecutableIdentityClaim`], because the
/// two answer different questions: a file on disk versus the image mapped into
/// a running process. One macOS file can carry several signed architecture
/// slices, each with its own code hash, and the kernel decides which slice a
/// new process executes -- arm64e is reserved for platform binaries, and some
/// chips run a further subtype of it. Predicting that choice here would be a
/// copy of kernel policy that drifts without anyone noticing, so the pre-spawn
/// read collects EVERY slice of the file and the after-exec check asks only
/// whether the image that actually ran is one of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "claim_kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum VerifiedExecutableIdentity {
    /// Every signed slice of a code-signed file, read before spawn.
    ///
    /// The serialized tag stays `code_signed` and the hash field accepts the
    /// single `unique_code_hash` string earlier records wrote, so a launch
    /// journal written before this module read slices still decodes; such a
    /// record simply verified one slice.
    #[serde(rename = "code_signed")]
    CodeSignedFile {
        signing_identifier: String,
        #[serde(
            alias = "unique_code_hash",
            deserialize_with = "deserialize_slice_code_hashes"
        )]
        slice_code_hashes: BTreeSet<String>,
    },
    /// Byte equality with a previously pinned image. A digest names one file's
    /// exact bytes, so there is no per-slice question to ask.
    ImageDigest { sha256: String },
    #[cfg(all(windows, feature = "windows-browser-release"))]
    WindowsImage(WindowsVerifiedExecutable),
}

#[cfg(all(windows, feature = "windows-browser-release"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowsVerifiedExecutable {
    pub canonical_image_path: PathBuf,
    pub publisher: String,
    pub root_certificate_sha256: [u8; 32],
    pub image_sha256: [u8; 32],
    pub volume_serial_number: u64,
    pub file_id: [u8; 16],
    pub revocation_checked: bool,
    pub token_elevated: bool,
    pub skipped_candidates: Vec<crate::windows_launch::discovery::SkippedCandidate>,
    /// A null reading means the access checks could not reach a conclusion.
    pub install_writable_by_user: Option<bool>,
    /// A machine-wide Chrome this user can't change was present under Program
    /// Files, and the launch used a different file. Written only when true,
    /// so records without it keep the encoding they had before this field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub machine_install_bypassed: bool,
}

/// Accept either the set this module writes or the single hash older records
/// carry, so one stored shape does not have to be migrated to be readable.
fn deserialize_slice_code_hashes<'de, D>(deserializer: D) -> Result<BTreeSet<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrSeveral {
        One(String),
        Several(BTreeSet<String>),
    }

    Ok(match OneOrSeveral::deserialize(deserializer)? {
        OneOrSeveral::One(hash) => BTreeSet::from([hash]),
        OneOrSeveral::Several(hashes) => hashes,
    })
}

impl VerifiedExecutableIdentity {
    pub const fn claim_kind(&self) -> &'static str {
        match self {
            Self::CodeSignedFile { .. } => "code_signed",
            Self::ImageDigest { .. } => "image_digest",
            #[cfg(all(windows, feature = "windows-browser-release"))]
            Self::WindowsImage(_) => "windows_image",
        }
    }

    /// Whether the image a process actually executed is one of the slices this
    /// file was verified to carry before spawn.
    ///
    /// Membership in the set read from THIS file, not signer equality: a file
    /// swapped between the pre-spawn read and exec is signed by whoever
    /// swapped it, and its code hashes are outside the set even when it keeps
    /// the same signing identifier. Both halves are required, so neither an
    /// unrelated program that happens to share a code hash nor a differently
    /// signed image with a familiar identifier is admitted.
    ///
    /// The kind pairs are written out rather than ending in a catch-all,
    /// because a catch-all answers `false`, `false` here means "the identity
    /// differed", and a kind added later would be reported as a mismatch when
    /// the truth is that nothing compared it.
    pub fn admits(&self, executed: &ExecutableIdentityClaim) -> bool {
        match (self, executed) {
            (
                Self::CodeSignedFile {
                    signing_identifier,
                    slice_code_hashes,
                },
                ExecutableIdentityClaim::CodeSigned {
                    signing_identifier: executed_identifier,
                    unique_code_hash,
                },
            ) => {
                signing_identifier == executed_identifier
                    && slice_code_hashes.contains(unique_code_hash)
            }
            (
                Self::ImageDigest { sha256 },
                ExecutableIdentityClaim::ImageDigest {
                    sha256: executed_sha256,
                },
            ) => sha256 == executed_sha256,
            (Self::CodeSignedFile { .. }, ExecutableIdentityClaim::ImageDigest { .. })
            | (Self::ImageDigest { .. }, ExecutableIdentityClaim::CodeSigned { .. }) => false,
            #[cfg(all(windows, feature = "windows-browser-release"))]
            (
                Self::WindowsImage(verified),
                ExecutableIdentityClaim::WindowsImage {
                    publisher,
                    image_sha256,
                    volume_serial_number,
                    file_id,
                },
            ) => {
                verified.publisher == *publisher
                    && verified.image_sha256 == *image_sha256
                    && verified.volume_serial_number == *volume_serial_number
                    && verified.file_id == *file_id
            }
            #[cfg(all(windows, feature = "windows-browser-release"))]
            (
                Self::WindowsImage(_),
                ExecutableIdentityClaim::CodeSigned { .. }
                | ExecutableIdentityClaim::ImageDigest { .. },
            )
            | (
                Self::CodeSignedFile { .. } | Self::ImageDigest { .. },
                ExecutableIdentityClaim::WindowsImage { .. },
            ) => false,
        }
    }

    /// Whether this verified file satisfies the configured identity.
    ///
    /// Configuration pins a signer or a digest, never a slice: which slices a
    /// signed file carries is a property of the build, and an operator who had
    /// to list them would be re-pinning the browser on every universal update.
    pub fn matches_configured(&self, expected: &str) -> bool {
        match self {
            Self::CodeSignedFile {
                signing_identifier, ..
            } => expected == signing_identifier || expected == self.display_identity(),
            Self::ImageDigest { sha256 } => {
                expected == sha256 || expected == self.display_identity()
            }
            #[cfg(all(windows, feature = "windows-browser-release"))]
            Self::WindowsImage(verified) => expected == verified.publisher,
        }
    }

    /// Render the verified file identity for human-readable logs and refusals.
    pub fn display_identity(&self) -> String {
        match self {
            Self::CodeSignedFile {
                signing_identifier,
                slice_code_hashes,
            } => format!(
                "identifier={signing_identifier};cdhashes={{{}}}",
                slice_code_hashes
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            Self::ImageDigest { sha256 } => format!("sha256={sha256}"),
            #[cfg(all(windows, feature = "windows-browser-release"))]
            Self::WindowsImage(verified) => verified.publisher.clone(),
        }
    }
}

/// One executable image observed during an identity walk.
///
/// The path is diagnostic context for a human reading a refusal; it is never
/// part of identity and must not participate in any comparison.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutableIdentityRecord {
    pub claim: ExecutableIdentityClaim,
    pub path: Option<PathBuf>,
}

impl PartialEq for ExecutableIdentityRecord {
    fn eq(&self, other: &Self) -> bool {
        self.claim == other.claim
    }
}

impl Eq for ExecutableIdentityRecord {}

/// Completeness of an executable identity walk, independent of vector length.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "completeness", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExecutableIdentityChain {
    /// The walk ended at an image matching the configured identity.
    WalkedToMatch { hops: Vec<ExecutableIdentityRecord> },
    /// The walk stopped at its hop bound before finding a matching image.
    StoppedAtHopLimit { hops: Vec<ExecutableIdentityRecord> },
    /// No walk was performed; the platform supplied one post-exec attestation.
    NoWalkPerformed {
        attestation: ExecutableIdentityRecord,
    },
}

impl ExecutableIdentityChain {
    pub(super) fn matched_claim(&self) -> Option<&ExecutableIdentityClaim> {
        match self {
            Self::WalkedToMatch { hops } => hops.last().map(|hop| &hop.claim),
            Self::StoppedAtHopLimit { .. } => None,
            Self::NoWalkPerformed { attestation } => Some(&attestation.claim),
        }
    }
}

/// Executable identity checks completed before returning a successful browser launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutableIdentityCheckpoints {
    /// The configured executable's identity matched before spawning, and the
    /// image mapped into the new process matched again before it could run.
    BeforeSpawnAndAfterExec,
    /// The executable image could not be identified before spawning, so only
    /// the image mapped into the new process established identity before it ran.
    AfterExecOnly,
}

/// Whether launch preparation established executable identity before spawning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreSpawnIdentityVerification {
    Established,
    Unavailable,
}

impl PreSpawnIdentityVerification {
    pub(super) fn completed_by_after_exec(self) -> ExecutableIdentityCheckpoints {
        match self {
            Self::Established => ExecutableIdentityCheckpoints::BeforeSpawnAndAfterExec,
            Self::Unavailable => ExecutableIdentityCheckpoints::AfterExecOnly,
        }
    }
}
