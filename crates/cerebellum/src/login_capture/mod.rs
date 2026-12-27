//! Fresh-login capture for `browser.capture_login`.
//!
//! A consumer (today only insula) needs one raw session cookie per provider.
//! Copying the person's live session would give it two holders, and some sites
//! sign one copy out. So this operation launches a THROWAWAY browser profile,
//! hands the window to the person to log in, and after the login is verified
//! reads the request `Cookie:` header for the one URL the holder will fetch.
//!
//! This is the only path in the module that holds a cookie VALUE. The value
//! goes to exactly one place: the vault. Once the person grants the consent
//! card, the capture deposits the header in claustrum with
//! `credential.deposit_cookie` (see [`vault`]), and the vault decides who may
//! read it. The deposit names the card the person tapped, the answer's
//! `elicitation_id`, as its `consent_ref`; an approval without one is refused
//! before the browser is launched. Nothing is written to disk by this module and no command is handed
//! back for anyone to run.
//!
//! The value never reaches the wire reply, the consent question, the journal,
//! or a panic message: [`CookieHeader`] has no `Display`, no `Serialize`, and
//! a `Debug` that prints only its length. It is moved into the request bytes
//! ([`vault_wire::deposit_request`]) and wiped there the moment those bytes
//! exist; the request bytes are wiped when the deposit ends. The reply carries
//! the vault's id, outcome and record version, and the journal the id, the
//! outcome or refusal code, and the header's length.
//!
//! The throwaway profile lives under the per-user temporary directory, is
//! proven excluded from backups before the browser starts (the profile holds
//! the session too), and is deleted before the deposit is made, so the login
//! exists in one place only once it is stored.
//!
//! Everything that touches the host sits behind a seam ([`BackupExclusion`],
//! [`CaptureFs`], [`CaptureLauncher`], [`vault::CookieVault`]), so the
//! decisions below are exercised on any platform without a browser or a
//! daemon.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod addresses;
mod cleanup;
mod drive;
#[cfg(unix)]
mod host_fs;
mod launch_refusal;
mod navigate;
mod profile_directory;
mod scratch;
pub use drive::CaptureDriveError;
use drive::Trouble;
#[cfg(unix)]
pub(crate) use host_fs::remove_everything_in;
pub use launch_refusal::CaptureLaunchRefusal;
pub use navigate::{CaptureNavigateError, NetError};
use profile_directory::ProfileDirectoryProblem;
use scratch::{capture_cleanup_remedy, ResidueCause, RETAINED_SCRATCH_REMEDY};

use cerebellum_core::identity::AcceptedBindFacts;
use serde_json::{json, Map, Value};

use crate::cingulate_client::desk::{Ending, NoCard};
use crate::computer_grants::{ComputerGrants, LoginAnswer, LoginConsent, LoginConsentRequest};

pub mod secret_use;
pub mod vault;
pub mod vault_wire;

/// The principal the journal records a captured login for.
///
/// The vault decides who may read a deposited cookie (its `browser-session`
/// category), and this module sends no holder with the deposit. The journal's
/// holder is fixed rather than a request parameter, so callers cannot choose
/// whom the recorded capture is for.
pub const HOLDER: &str = "reserved:insula";
/// The directory under the per-user temporary directory that holds the
/// throwaway profile.
pub const CAPTURE_ROOT_NAME: &str = "ck-cerebellum-capture";
/// Every `tmutil` call on the capture path gets this long before it is killed
/// and reported as timed out. A healthy call answers in milliseconds; the bound
/// exists because a subprocess's latency is not ours to promise.
pub const TOOL_DEADLINE: Duration = Duration::from_secs(10);

/// How often a capture waiting on the person checks whether it was cancelled.
const CANCEL_CHECK_INTERVAL: Duration = Duration::from_millis(250);

/// The shortest gap between the end of one session verification and the start
/// of the next, whatever changed in between.
///
/// The login heuristic (a credential field came and went, the origin gained
/// cookie names, the page is back on the origin) can hold between the steps of
/// a multi-step sign-in, so a capture verifies before it reads anything: it
/// loads `fetch_url` in a background tab and checks the site served it as a
/// signed-in page. Each verification is a full page load the site sees, and a
/// page whose cookies churn changes the heuristic's inputs on every 2 s poll.
/// Five seconds keeps that to at most one load per two to three polls, while a
/// person who has just finished signing in waits at most about five seconds
/// longer for the capture.
pub const VERIFICATION_MIN_SPACING: Duration = Duration::from_secs(5);

/// How long a capture waits before verifying again when nothing the heuristic
/// reads (the origin's cookie NAMES and the page URL) has changed since the
/// last failed verification.
///
/// A sign-in can finish without changing either: the last step often rewrites
/// an existing session cookie in place, and the capture deliberately never
/// reads cookie values. Fifteen seconds still re-checks such a session within a
/// few polls, and bounds the loads over a ten-minute handoff to about forty.
pub const VERIFICATION_RETRY_INTERVAL: Duration = Duration::from_secs(15);

/// How long one verification load may take, from opening its background tab to
/// reading where it ended. The tab is closed on a separate short bound after
/// this, so a page that never finishes loading cannot keep it open.
pub const VERIFICATION_DEADLINE: Duration = Duration::from_secs(10);

/// The reply `reason` when a handoff ended after the login heuristic held at
/// least once but no verification ever showed a working session. It lets a
/// caller tell "nobody signed in" from "signed in, but the session the browser
/// holds does not load `fetch_url`".
pub const LOGIN_NOT_VERIFIED: &str = "login_not_verified";

const ALLOW_DECISION: &str = "allow";
const DENY_DECISION: &str = "deny";
const MAX_ACCOUNT_BYTES: usize = 128;

/// Every outcome the reply may carry. Declared once so the reply schema and
/// the code that builds replies cannot disagree about the vocabulary.
pub const OUTCOMES: [&str; 22] = [
    "capture_pending",
    "session_invalid",
    "handoff_interrupted",
    "captured",
    "consent_pending",
    "no_login_observed",
    "expired",
    "cancelled",
    "capture_url_outside_domain",
    "capture_unsupported_on_platform",
    "capture_in_progress",
    "capture_residue_present",
    "capture_location_not_excluded",
    "capture_no_cookies_for_url",
    "capture_header_unusable",
    "capture_consent_not_given",
    "consent_unavailable",
    "capture_browser_unavailable",
    "capture_launch_failed",
    "capture_not_stored",
    "capture_profile_not_deleted",
    "internal_failure",
];

/// The closed reply schema. Undeclared properties are violations at the
/// module's own reply boundary, so a field that could carry cookie material
/// cannot be added to a reply without also being declared here.
pub fn reply_schema() -> Value {
    let string = || json!({"type": "string"});
    json!({
        "type": "object",
        "properties": {
            "outcome": {"type": "string", "enum": OUTCOMES},
            "credential_id": string(),
            "vault_outcome": {"type": "string", "enum": ["created", "replaced"]},
            "record_version": {"type": "integer"},
            "origin": string(),
            "expires_in_ms": {"type": "integer"},
            "message": string(),
            // Only on `consent_pending`: the consent card still open.
            "ask_id": string(),
            // Only on the residue, placement and profile-deletion refusals:
            // the capture directory or profile directory they are about.
            "path": string(),
            "url": string(),
            "tool": string(),
            "reason": string(),
            "stage": string(),
            "detail": {
                "type":"object", "properties":{"reason":string(),"remedy":string()},
                "required":["reason","remedy"], "additionalProperties":false
            },
            "remedy": string(),
        },
        "required": ["outcome"],
        "additionalProperties": false,
    })
}

/// The request schema, for the management operation and its flat facade.
pub fn request_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "credential_domain": {"type": "string"},
            "account": {"type": "string", "minLength": 1},
            "fetch_url": {"type": "string"},
            "login_url": {"type": "string"},
        },
        "required": ["credential_domain", "account", "fetch_url", "login_url"],
        "additionalProperties": false,
    })
}

// ---------------------------------------------------------------------------
// The request
// ---------------------------------------------------------------------------

/// A validated `browser.capture_login` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureRequest {
    pub credential_domain: String,
    pub account: String,
    pub fetch_url: String,
    pub login_url: String,
}

/// A malformed request, answered as `invalid_request` before anything else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidCaptureRequest {
    pub field: String,
    pub reason: &'static str,
    /// What to give instead, where the reason alone doesn't say it.
    pub remedy: Option<String>,
}

const FIELDS: [&str; 4] = ["credential_domain", "account", "fetch_url", "login_url"];

/// Parse the closed parameter object.
///
/// The account is required and non-empty because the vault id is always
/// `cookie:<domain>:<account>`: insula reads a bare `cookie:<domain>` as a
/// fallback behind its own Chrome reader, and only the account-suffixed id
/// takes that reader out of the path. It is also limited to a small character
/// set, because it becomes part of that id, and an id the vault refuses as
/// `invalid_id` would only be found after the person had signed in.
pub fn parse_request(params: &Map<String, Value>) -> Result<CaptureRequest, InvalidCaptureRequest> {
    if let Some(field) = params
        .keys()
        .filter(|field| !FIELDS.contains(&field.as_str()))
        .min()
    {
        return Err(InvalidCaptureRequest {
            field: field.clone(),
            reason: "unknown_field",
            remedy: None,
        });
    }
    let mut values = Vec::with_capacity(FIELDS.len());
    for field in FIELDS {
        let value = params.get(field).ok_or_else(|| InvalidCaptureRequest {
            field: field.to_string(),
            reason: "missing_field",
            remedy: None,
        })?;
        let text = value.as_str().ok_or_else(|| InvalidCaptureRequest {
            field: field.to_string(),
            reason: "wrong_type",
            remedy: None,
        })?;
        values.push(text.to_string());
    }
    let [credential_domain, account, fetch_url, login_url]: [String; 4] =
        values.try_into().map_err(|_| InvalidCaptureRequest {
            field: "params".to_string(),
            reason: "wrong_type",
            remedy: None,
        })?;
    if !valid_domain(&credential_domain) {
        return Err(InvalidCaptureRequest {
            field: "credential_domain".to_string(),
            reason: "unsupported_value",
            remedy: None,
        });
    }
    if crate::public_suffix::registrable_domain(&credential_domain).is_none() {
        return Err(InvalidCaptureRequest {
            field: "credential_domain".to_string(),
            reason: "unsupported_value",
            remedy: Some(format!(
                "Many separate sites end in {credential_domain}, so name the one you mean, for example name.{credential_domain}."
            )),
        });
    }
    if !valid_account(&account) {
        return Err(InvalidCaptureRequest {
            field: "account".to_string(),
            reason: "unsupported_value",
            remedy: None,
        });
    }
    Ok(CaptureRequest {
        credential_domain,
        account,
        fetch_url,
        login_url,
    })
}

impl CaptureRequest {
    /// Every request parameter, in one string compared exactly. A consent
    /// answer that arrives after its call returned is used only by a retry
    /// that matches it, so an approval for one account, site or URL never
    /// admits a capture of another.
    pub fn consent_parameters(&self) -> String {
        json!([
            self.credential_domain,
            self.account,
            self.fetch_url,
            self.login_url
        ])
        .to_string()
    }

    /// The vault id the capture is deposited under.
    pub fn credential_id(&self) -> String {
        format!("cookie:{}:{}", self.credential_domain, self.account)
    }

    /// The account label when it is an email address, which the deposit
    /// passes on as `email`; `None` for any other label, which the deposit
    /// then omits. A label is read as an email address when it has exactly
    /// one `@`, something before it, and a dotted domain after it.
    pub fn account_email(&self) -> Option<&str> {
        let (local, domain) = self.account.split_once('@')?;
        let email = !local.is_empty()
            && !domain.contains('@')
            && domain.split('.').count() >= 2
            && domain.split('.').all(|label| !label.is_empty());
        email.then_some(self.account.as_str())
    }

    /// The origin of the login page, which is where the login observation is
    /// keyed. Not the fetch URL's origin: the two can sit on different
    /// subdomains (factory.ai logs in at app. and fetches from api.).
    fn login_origin(&self) -> Option<String> {
        host_within_domain(&self.login_url, &self.credential_domain)
            .and_then(|host| crate::classification::canonical_origin(&format!("https://{host}")))
    }
}

fn valid_domain(domain: &str) -> bool {
    domain.len() <= 253 && domain.split('.').count() >= 2 && domain.split('.').all(valid_label)
}

fn valid_account(account: &str) -> bool {
    !account.is_empty()
        && account.len() <= MAX_ACCOUNT_BYTES
        && account.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'@' | b'+')
        })
}

/// The URL's host when it is an https URL whose host is the credential domain
/// or a subdomain of it, and `None` otherwise.
///
/// Matching is on whole labels: `cs-data.qwencloud.com` is under
/// `qwencloud.com`, while `evilqwencloud.com` and `qwencloud.com.evil.net` are
/// not. The consent names the domain, so nothing outside it may be captured.
/// Credentials, explicit ports and whitespace are refused rather than
/// interpreted.
pub fn host_within_domain(url: &str, domain: &str) -> Option<String> {
    if url
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains(['@', ':', '[', ']']) || !authority.is_ascii() {
        return None;
    }
    let host = authority.to_ascii_lowercase();
    let within = host == domain
        || host
            .strip_suffix(domain)
            .and_then(|prefix| prefix.strip_suffix('.'))
            .is_some_and(|subdomain| subdomain.split('.').all(valid_label));
    within.then_some(host)
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

// ---------------------------------------------------------------------------
// The captured value
// ---------------------------------------------------------------------------

/// One request `Cookie:` header value, `name=value; name=value`.
///
/// Deliberately has no `Clone`, `Display` or `Serialize`, and its `Debug`
/// prints only the length, so the value cannot reach a reply, a journal entry
/// or a panic message by formatting. The bytes are overwritten on drop.
pub struct CookieHeader(Vec<u8>);

/// Why a set of cookies could not become a header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieHeaderError {
    /// No cookie applies to the URL.
    Empty,
    /// A name or value carries a byte that would split or corrupt the header.
    Unusable,
}

impl CookieHeader {
    /// Build a request header from name/value pairs in the order given.
    ///
    /// Session cookies are included: this is a header for an HTTP client, not
    /// a profile that must survive a relaunch.
    pub fn from_pairs<'a>(
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, CookieHeaderError> {
        let mut header = Vec::new();
        for (name, value) in pairs {
            let unusable = |text: &str, forbid_separators: bool| {
                text.bytes().any(|byte| {
                    byte.is_ascii_control() || (forbid_separators && matches!(byte, b';' | b'='))
                })
            };
            if name.is_empty()
                || unusable(name, true)
                || unusable(value, false)
                || value.contains(';')
            {
                return Err(CookieHeaderError::Unusable);
            }
            if !header.is_empty() {
                header.extend_from_slice(b"; ");
            }
            header.extend_from_slice(name.as_bytes());
            header.push(b'=');
            header.extend_from_slice(value.as_bytes());
        }
        if header.is_empty() {
            return Err(CookieHeaderError::Empty);
        }
        Ok(Self(header))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for CookieHeader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "CookieHeader(<{} bytes withheld>)", self.0.len())
    }
}

impl Drop for CookieHeader {
    fn drop(&mut self) {
        vault_wire::wipe(&mut self.0);
    }
}

// ---------------------------------------------------------------------------
// Seams
// ---------------------------------------------------------------------------

/// Why a backup-exclusion tool call did not produce an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolError {
    /// The tool ran past [`TOOL_DEADLINE`] and was killed.
    TimedOut,
    /// The tool could not be started, exited unsuccessfully, or printed
    /// something this module does not recognise.
    Failed,
    /// This platform has no such tool.
    Unsupported,
}

impl ToolError {
    fn as_str(self) -> &'static str {
        match self {
            Self::TimedOut => "timed_out",
            Self::Failed => "failed",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Keeping the capture directory, where the throwaway profile and its session
/// live while the person signs in, out of Time Machine.
pub trait BackupExclusion: Send + Sync {
    /// The tool named in a refusal.
    fn tool_name(&self) -> &'static str;
    /// Mark the path excluded (sticky; no root needed).
    fn add_exclusion(&self, path: &Path) -> Result<(), ToolError>;
    /// Whether the path currently reads as excluded.
    fn is_excluded(&self, path: &Path) -> Result<bool, ToolError>;
}

/// One entry found in the capture directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResidueEntry {
    pub path: PathBuf,
    pub is_dir: bool,
}

/// What a file-system entry is, read without following a symbolic link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScratchKind {
    Directory,
    Symlink,
    File,
    Other,
}

/// The facts the checked cleanup reads about one entry before it may delete
/// it, read without following a symbolic link. The device and inode let it
/// tell whether the entry it checked is still the one at that path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScratchIdentity {
    pub kind: ScratchKind,
    /// Owned by the user this module runs as.
    pub owned_by_this_user: bool,
    /// No permission bits are set for the group or for other users.
    pub private: bool,
    pub device: u64,
    pub inode: u64,
}

impl ScratchIdentity {
    /// A real directory of this user's that nobody else may open: what
    /// this module creates for the capture root and for each profile.
    fn is_private_directory(&self) -> bool {
        self.kind == ScratchKind::Directory && self.owned_by_this_user && self.private
    }
}

/// What identifies a directory across restarts, read from a descriptor held
/// on it: its volume's UUID, its inode and its birth time. The device number
/// is not part of it, because macOS does not keep it stable across boots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StableIdentity {
    pub volume_uuid: [u8; 16],
    pub inode: u64,
    pub birth_seconds: i64,
    pub birth_nanoseconds: i64,
}

/// The capture root and one profile directory in it, as read from
/// descriptors held on both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfileIdentity {
    pub root: ScratchIdentity,
    pub directory: ScratchIdentity,
    /// `(root, directory)`, or `None` where the host cannot read them.
    pub stable: Option<(StableIdentity, StableIdentity)>,
}

/// Every file-system effect of a capture.
pub trait CaptureFs: Send + Sync {
    /// The launcher creates, pins and removes the profile through its registry.
    fn registry_manages_profile(&self) -> bool {
        false
    }

    /// Create the capture root as a private (0700) directory if absent; refuse
    /// a symlink or non-directory in its place.
    fn prepare_root(&self, root: &Path) -> io::Result<()>;
    /// Everything currently in the capture root. A missing root is empty.
    fn residue(&self, root: &Path) -> io::Result<Vec<ResidueEntry>>;
    /// Create one fresh private directory; fail if anything is already there.
    fn create_profile_dir(&self, path: &Path) -> io::Result<()>;
    /// Remove a file found as residue (a cookie file a build that still wrote
    /// one left behind).
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    fn remove_dir_all(&self, path: &Path) -> io::Result<()>;
    /// Read `path`'s identity without following a symbolic link. A file
    /// system that cannot answer keeps everything: the checked cleanup
    /// deletes nothing it could not identify.
    fn scratch_identity(&self, _path: &Path) -> io::Result<ScratchIdentity> {
        Err(io::ErrorKind::Unsupported.into())
    }
    /// At most `limit` entries of the capture root, in no particular order,
    /// without reading past them. A missing root is empty.
    fn scratch_entries(&self, root: &Path, limit: usize) -> io::Result<Vec<PathBuf>> {
        Ok(self
            .residue(root)?
            .into_iter()
            .take(limit)
            .map(|entry| entry.path)
            .collect())
    }
    /// Create the directory `name` in `root` exclusively and read both
    /// identities from descriptors held on them right after. Fails if
    /// anything is already there. A file system that cannot answer refuses,
    /// so no profile exists without a creation identity.
    fn create_profile(&self, _root: &Path, _name: &OsStr) -> io::Result<ProfileIdentity> {
        Err(io::ErrorKind::Unsupported.into())
    }
    /// Read the identities of `root` and of the directory `name` in it from
    /// descriptors held on them, without following a symbolic link.
    fn profile_identity(&self, _root: &Path, _name: &OsStr) -> io::Result<ProfileIdentity> {
        Err(io::ErrorKind::Unsupported.into())
    }
    /// Remove the directory `name` in `root` and everything in it, only while
    /// both still have the complete identities in `expected`, stable ones
    /// included; without a recorded stable identity nothing is removed. A
    /// mismatch fails with an error for which [`identity_changed`] is true.
    /// `NotFound` means only that the checked root holds nothing under
    /// `name`; anything that goes missing part way is another error. A
    /// failure part way may leave part of the tree removed.
    ///
    /// `gate` must pass immediately before the first thing the removal
    /// destroys, after the identity checks and after the listing that leads
    /// to that first removal; for an empty profile, right before the
    /// directory itself is unlinked. When it refuses, nothing has been
    /// removed and the call fails with an error for which
    /// [`profile_may_be_in_use`] is true.
    fn remove_profile(
        &self,
        _root: &Path,
        _name: &OsStr,
        _expected: &ProfileIdentity,
        _gate: &mut RemovalGate<'_>,
    ) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// The error [`CaptureFs::remove_profile`] gives when the root or the
/// directory is no longer the one expected.
#[derive(Debug)]
pub struct IdentityChanged;

impl std::fmt::Display for IdentityChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the directory is no longer the one that was checked")
    }
}

impl std::error::Error for IdentityChanged {}

/// The error for a root or directory that is no longer the one expected.
pub fn identity_changed_error() -> io::Error {
    io::Error::other(IdentityChanged)
}

/// Whether `error` reports a root or directory that is no longer the one
/// expected.
pub fn identity_changed(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<IdentityChanged>())
}

/// The last check a profile removal makes before it destroys anything: a
/// second, fresh proof that no browser uses the profile (or, for the call
/// that created it, the proof that its browser closed or never started).
/// The check runs at most once, the first time [`RemovalGate::pass`] is
/// called; every later call repeats its answer.
pub struct RemovalGate<'a> {
    state: GateState<'a>,
}

enum GateState<'a> {
    Unchecked(Box<dyn FnOnce() -> bool + 'a>),
    Passed,
    Refused,
}

impl<'a> RemovalGate<'a> {
    /// A gate that passes when `check` answers true.
    pub fn new(check: impl FnOnce() -> bool + 'a) -> Self {
        Self {
            state: GateState::Unchecked(Box::new(check)),
        }
    }

    /// Run the check if it has not run yet. An error for which
    /// [`profile_may_be_in_use`] is true when it refused.
    pub fn pass(&mut self) -> io::Result<()> {
        // Refused while the check runs, so a check that panics leaves a gate
        // that never passes.
        self.state = match std::mem::replace(&mut self.state, GateState::Refused) {
            GateState::Unchecked(check) => {
                if check() {
                    GateState::Passed
                } else {
                    GateState::Refused
                }
            }
            settled => settled,
        };
        match self.state {
            GateState::Passed => Ok(()),
            GateState::Unchecked(_) | GateState::Refused => Err(io::Error::other(MayBeInUse)),
        }
    }
}

/// The error a refused [`RemovalGate`] gives.
#[derive(Debug)]
struct MayBeInUse;

impl std::fmt::Display for MayBeInUse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the profile may still be in use, so nothing was removed")
    }
}

impl std::error::Error for MayBeInUse {}

/// Whether `error` reports a removal its [`RemovalGate`] refused, before
/// anything was removed.
pub fn profile_may_be_in_use(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<MayBeInUse>())
}

/// The launch profile uuid a stamped capture intent carries: this prefix and
/// a SHA-256 over the attempt, the directory's canonical path and both
/// stable identities read when the directory was created.
pub const CAPTURE_STAMP_PREFIX: &str = "ck-capture-profile-v1-";

/// The stamp for a capture profile directory. Every field has a fixed width
/// or a length in front of it, so no two inputs share an encoding.
pub fn capture_stamp(
    attempt: &str,
    directory: &Path,
    root: &StableIdentity,
    profile: &StableIdentity,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"ck-capture-profile-stamp\0v1\0");
    for field in [attempt.as_bytes(), directory.as_os_str().as_encoded_bytes()] {
        hasher.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_be_bytes());
        hasher.update(field);
    }
    for identity in [root, profile] {
        hasher.update(identity.volume_uuid);
        hasher.update(identity.inode.to_be_bytes());
        hasher.update(identity.birth_seconds.to_be_bytes());
        hasher.update(identity.birth_nanoseconds.to_be_bytes());
    }
    format!("{CAPTURE_STAMP_PREFIX}{:x}", hasher.finalize())
}

/// One leftover directory the journal is asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureCandidate {
    /// The canonical path the intent must name.
    pub directory: PathBuf,
    /// The stamp rederived from the directory as it is now; the intent's
    /// profile uuid must equal it.
    pub stamp: String,
}

/// Read-only evidence the checked cleanup needs about leftover capture
/// directories. An answer that is not positive keeps the directory.
pub trait ScratchEvidence: Send + Sync {
    /// The launch attempt ids, among `candidates` (keyed by `capture-<id>`),
    /// that a retained launch intent of this module names exactly: that
    /// attempt and holder, the capture disposition, the candidate's path and
    /// its stamp as the profile uuid. Reads memory only, never the disk or
    /// the process table; an unavailable journal names none.
    fn recorded_captures(
        &self,
        candidates: &BTreeMap<String, CaptureCandidate>,
    ) -> BTreeSet<String>;
    /// Whether any browser uses `directory`, read from the running processes
    /// and Chrome's own lock in it, as launch recovery reads them. `None`
    /// when the readings are unavailable.
    fn profile_use(&self, directory: &Path) -> Option<crate::launch_recovery::ProfileEvidence>;
}

/// Where a sign-in window is once it has been shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInWindow {
    InFront,
    /// The window is open, but Windows didn't let it come to the front. Its
    /// taskbar button flashes, so the person can still reach it.
    BehindOtherWindows,
}

/// What the caller is told about a sign-in window the person can't see yet.
pub(crate) const WINDOW_BEHIND_NOTICE: &str = "The sign-in window is open but behind other windows. Ask the person to click its flashing button in the taskbar.";

/// Where a verification load of `fetch_url` ended. Carries no cookie, header
/// or page text: only the URL the tab settled on, the HTTP status of the main
/// document it settled on, and whether that page asks for a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionProbe {
    pub final_url: String,
    /// `None` when no main-document response was seen, which never passes.
    pub status: Option<u16>,
    pub credential_field: bool,
}

/// Why a verification did not show a working session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationFailure {
    /// The load ended on another origin, as a site does when it sends an
    /// unauthenticated request to a separate sign-in host.
    OffOrigin,
    /// The load stayed on the origin but ended on a sign-in page.
    SignInPage,
    /// The main document's status was not 2xx, or none was seen.
    Status(Option<u16>),
    /// The browser could not carry out the load. Holds Chrome's network error
    /// when it named one.
    Unreadable(Option<NetError>),
    /// The heuristic held with no handoff time left to load anything.
    NotChecked,
}

impl VerificationFailure {
    /// Words for the reply's remedy. Never names the final URL: a sign-in
    /// redirect can carry tokens in its query.
    fn describe(&self) -> String {
        match self {
            Self::OffOrigin => "ended on another origin".to_string(),
            Self::SignInPage => "ended on a sign-in page".to_string(),
            Self::Status(Some(status)) => format!("answered HTTP {status}"),
            Self::Status(None) => "returned no page response".to_string(),
            Self::Unreadable(Some(error)) => format!("failed: {error}"),
            Self::Unreadable(None) => "could not be loaded".to_string(),
            Self::NotChecked => "was not checked before the handoff ended".to_string(),
        }
    }

    /// What the caller should do next. A network error says nothing about the
    /// sign-in, so it doesn't send the person back to finish one.
    fn remedy(&self, fetch_url: &str) -> String {
        match self {
            Self::Unreadable(Some(_)) => "Check that fetch_url is right and that its site can be reached. After that, capture again; the person has to sign in again".to_string(),
            _ => format!("Have the person finish signing in (every step, until {fetch_url} opens signed in), then capture again"),
        }
    }
}

/// Path segments that name a sign-in page. A load of `fetch_url` that ends on
/// one of these, on `fetch_url`'s own origin, was redirected to sign in.
const SIGN_IN_PATH_SEGMENTS: [&str; 6] =
    ["login", "log-in", "signin", "sign-in", "sign_in", "logon"];

fn has_sign_in_segment(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let path = rest
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .split_once('/')
        .map_or("", |(_, path)| path);
    path.split('/').any(|segment| {
        SIGN_IN_PATH_SEGMENTS
            .iter()
            .any(|sign_in| segment.eq_ignore_ascii_case(sign_in))
    })
}

/// Whether a verification load of `fetch_url` shows the session works the way
/// its holder will use it: the browser, with its own cookie jar, asked for
/// `fetch_url` and was served a 2xx page on `fetch_url`'s origin that is not a
/// sign-in page. All three are required; any one alone is what an expired
/// session also produces on some site.
pub fn session_verified(fetch_url: &str, probe: &SessionProbe) -> Result<(), VerificationFailure> {
    let expected = crate::browser_session::main_frame_origin(fetch_url);
    if expected == "null" || crate::browser_session::main_frame_origin(&probe.final_url) != expected
    {
        return Err(VerificationFailure::OffOrigin);
    }
    // A sign-in path only counts when `fetch_url` is not itself on one;
    // otherwise every load of it would read as a redirect to sign in.
    if probe.credential_field
        || (has_sign_in_segment(&probe.final_url) && !has_sign_in_segment(fetch_url))
    {
        return Err(VerificationFailure::SignInPage);
    }
    match probe.status {
        Some(200..=299) => Ok(()),
        status => Err(VerificationFailure::Status(status)),
    }
}

/// The throwaway browser a capture drives.
///
/// Separate from the route session's process trait on purpose: this is the
/// only browser surface that can read a cookie value, and keeping it off the
/// general trait means no route session can be asked for one.
pub trait CaptureBrowser: Send {
    /// Open the sign-in page. The error says why it wasn't opened.
    fn navigate(&mut self, url: &str, deadline_ms: u64) -> Result<(), CaptureNavigateError>;
    /// Show the window to the person, in front where the system allows it.
    fn present(&mut self, deadline_ms: u64) -> Result<SignInWindow, CaptureDriveError>;
    fn main_frame_url(&mut self, deadline_ms: u64) -> Result<String, CaptureDriveError>;
    fn has_credential_field(&mut self, deadline_ms: u64) -> Result<bool, CaptureDriveError>;
    /// Cookie NAMES for the login origin, for the login observation.
    fn cookie_names_for_origin(
        &mut self,
        origin: &str,
        deadline_ms: u64,
    ) -> Result<BTreeSet<String>, CaptureDriveError>;
    /// The request header Chrome would send to `url`, in the order CDP
    /// returns the cookies.
    fn cookie_request_header(
        &mut self,
        url: &str,
        deadline_ms: u64,
    ) -> Result<Result<CookieHeader, CookieHeaderError>, CaptureDriveError>;
    /// Load `url` in a separate background tab of this browser, with its own
    /// cookie jar, report where the load ended, and close the tab.
    ///
    /// The person's sign-in page is never touched and never loses focus, and
    /// no cookie value is read: the request is the browser's own, as the
    /// holder's will be. At most one such tab exists at a time.
    fn verify_session(
        &mut self,
        url: &str,
        deadline_ms: u64,
    ) -> Result<SessionProbe, CaptureDriveError>;
    /// Whether the browser still has a tab for the person. Chrome can go on
    /// running after its last window was closed: always on a Mac, and on Windows
    /// while something else keeps it.
    fn has_open_tab(&mut self, deadline_ms: u64) -> Result<bool, CaptureDriveError>;
    /// Whether the browser process is running, has gone (for instance because
    /// the person closed the window), or cannot be told. Only `Gone`, or a
    /// browser without any tab, ends the handoff.
    fn liveness(&mut self) -> crate::browser_launch::BrowserProcessLiveness;
    /// Terminate and reap the browser and close its launch record. Safe to
    /// call more than once.
    fn close(&mut self) -> Result<(), CaptureDriveError>;
}

/// Internal disposal decision; the refusal's stage is only for reporting.
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CaptureScratch {
    Dispose,
    Retain,
}

/// Launches a capture browser into a proven placement.
#[cfg_attr(
    all(windows, windows_agent_browser_reviewed),
    doc = r#"
On Windows a launcher must also implement the session preflight.

```compile_fail
# use cerebellum::login_capture::{CaptureBrowser, CaptureLaunchRefusal, CaptureLauncher, CapturePlacement};
# use cerebellum_core::identity::AcceptedBindFacts;
struct MissingPreflight;
impl CaptureLauncher for MissingPreflight {
    fn launch_capture(
        &self,
        _: &AcceptedBindFacts,
        _: &str,
        _: &CapturePlacement,
    ) -> Result<Box<dyn CaptureBrowser>, CaptureLaunchRefusal> {
        unreachable!()
    }
}
```
"#
)]
pub trait CaptureLauncher: Send + Sync {
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    fn preflight_capture(&self) -> Result<(), Value>;

    fn launch_capture(
        &self,
        accepted: &AcceptedBindFacts,
        launch_attempt_id: &str,
        placement: &CapturePlacement,
    ) -> Result<Box<dyn CaptureBrowser>, CaptureLaunchRefusal>;

    #[doc(hidden)]
    fn launch_capture_cancellable(
        &self,
        accepted: &AcceptedBindFacts,
        launch_attempt_id: &str,
        placement: &CapturePlacement,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<Box<dyn CaptureBrowser>, (CaptureLaunchRefusal, CaptureScratch)> {
        self.launch_capture(accepted, launch_attempt_id, placement)
            .map_err(|refusal| (refusal, CaptureScratch::Dispose))
    }

    #[doc(hidden)]
    fn scratch_on_unproven_cleanup(&self) -> CaptureScratch {
        CaptureScratch::Dispose
    }
}

/// Where one capture's throwaway profile lives, constructed only here and only
/// after the root was created and proven excluded from backups. The launcher's
/// `--user-data-dir` guard compares against exactly these two paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturePlacement {
    root: PathBuf,
    profile_directory: PathBuf,
    /// The profile uuid a launch records for this directory: the stamp over
    /// the identities read when it was created. In memory only; `None` where
    /// the launcher's registry owns the profile.
    creation_stamp: Option<String>,
}

impl CapturePlacement {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn profile_directory(&self) -> &Path {
        &self.profile_directory
    }

    /// See [`capture_stamp`]. Taken at creation, so a launch never records
    /// a fresh reading as the creation identity.
    pub fn creation_stamp(&self) -> Option<&str> {
        self.creation_stamp.as_deref()
    }
}

// ---------------------------------------------------------------------------
// Production seams
// ---------------------------------------------------------------------------

/// The capture root under the per-user temporary directory.
///
/// `$TMPDIR` on macOS is `/private/var/folders/…/T`: Time Machine excludes it
/// and Backblaze's mandatory rule excludes `/private/`. The module's own data
/// home is included in Time Machine, which is why the capture does not live
/// there. Canonicalized so the launcher's path guard compares real paths.
pub fn production_root() -> Option<PathBuf> {
    let temporary = std::env::temp_dir();
    let temporary = temporary.canonicalize().ok()?;
    Some(temporary.join(CAPTURE_ROOT_NAME))
}

/// `tmutil`, bounded by [`TOOL_DEADLINE`].
pub struct Tmutil {
    deadline: Duration,
}

impl Default for Tmutil {
    fn default() -> Self {
        Self {
            deadline: TOOL_DEADLINE,
        }
    }
}

impl Tmutil {
    #[cfg(target_os = "macos")]
    fn run(&self, arguments: &[&std::ffi::OsStr]) -> Result<String, ToolError> {
        run_bounded(Path::new("/usr/bin/tmutil"), arguments, self.deadline)
    }
}

impl BackupExclusion for Tmutil {
    fn tool_name(&self) -> &'static str {
        "tmutil"
    }

    #[cfg(target_os = "macos")]
    fn add_exclusion(&self, path: &Path) -> Result<(), ToolError> {
        self.run(&["addexclusion".as_ref(), path.as_os_str()])
            .map(|_| ())
    }

    #[cfg(not(target_os = "macos"))]
    fn add_exclusion(&self, _path: &Path) -> Result<(), ToolError> {
        let _ = self.deadline;
        Err(ToolError::Unsupported)
    }

    #[cfg(target_os = "macos")]
    fn is_excluded(&self, path: &Path) -> Result<bool, ToolError> {
        let output = self.run(&["isexcluded".as_ref(), path.as_os_str()])?;
        parse_isexcluded(&output)
    }

    #[cfg(not(target_os = "macos"))]
    fn is_excluded(&self, _path: &Path) -> Result<bool, ToolError> {
        Err(ToolError::Unsupported)
    }
}

/// Read `tmutil isexcluded` output. Anything but a clear `[Excluded]` or
/// `[Included]` is a failure, never an assumption of exclusion.
pub fn parse_isexcluded(output: &str) -> Result<bool, ToolError> {
    let first = output.trim_start();
    if first.starts_with("[Excluded]") {
        Ok(true)
    } else if first.starts_with("[Included]") {
        Ok(false)
    } else {
        Err(ToolError::Failed)
    }
}

/// Run a tool with a deadline, killing it on expiry.
///
/// On expiry the child is killed and, if it does not die promptly, abandoned
/// rather than waited on, for the reason `browser_executable_identity` gives:
/// a tool blocked in the kernel does not answer a signal either, and waiting
/// for it would bring back the hang the deadline exists to remove.
pub fn run_bounded(
    program: &Path,
    arguments: &[&std::ffi::OsStr],
    deadline: Duration,
) -> Result<String, ToolError> {
    const POLL: Duration = Duration::from_millis(10);
    let started = Instant::now();
    let mut command = std::process::Command::new(program);
    crate::launch_nonce::without_launch_nonce(&mut command)
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    let child = cerebellum_windows::spawn::spawn_command(&mut command);
    #[cfg(not(windows))]
    let child = command.spawn();
    let mut child = child.map_err(|_| ToolError::Failed)?;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if !before_deadline(started, Instant::now(), deadline) => {
                let _ = child.kill();
                std::thread::sleep(POLL);
                let _ = child.try_wait();
                return Err(ToolError::TimedOut);
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(_) => return Err(ToolError::Failed),
        }
    }
    let output = child.wait_with_output().map_err(|_| ToolError::Failed)?;
    if !output.status.success() {
        return Err(ToolError::Failed);
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The child is still inside its allowed tool window only while the measured
/// duration from `started` is strictly less than `deadline`.
fn before_deadline(started: Instant, now: Instant, deadline: Duration) -> bool {
    now.saturating_duration_since(started) < deadline
}

/// The real file system, with the permissions the design requires.
#[derive(Debug, Default)]
pub struct HostFs;

impl CaptureFs for HostFs {
    fn prepare_root(&self, root: &Path) -> io::Result<()> {
        match std::fs::symlink_metadata(root) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "the capture root is not a directory",
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => create_private_dir(root)?,
            Err(error) => return Err(error),
        }
        set_private_dir_permissions(root)
    }

    fn residue(&self, root: &Path) -> io::Result<Vec<ResidueEntry>> {
        let entries = match std::fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut residue = Vec::new();
        for entry in entries {
            let entry = entry?;
            let metadata = std::fs::symlink_metadata(entry.path())?;
            residue.push(ResidueEntry {
                path: entry.path(),
                is_dir: metadata.file_type().is_dir(),
            });
        }
        residue.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(residue)
    }

    fn create_profile_dir(&self, path: &Path) -> io::Result<()> {
        create_private_dir(path)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_dir_all(path)
    }

    #[cfg(unix)]
    fn scratch_identity(&self, path: &Path) -> io::Result<ScratchIdentity> {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::symlink_metadata(path)?;
        let file_type = metadata.file_type();
        let kind = if file_type.is_symlink() {
            ScratchKind::Symlink
        } else if file_type.is_dir() {
            ScratchKind::Directory
        } else if file_type.is_file() {
            ScratchKind::File
        } else {
            ScratchKind::Other
        };
        Ok(ScratchIdentity {
            kind,
            owned_by_this_user: metadata.uid() == rustix::process::geteuid().as_raw(),
            private: metadata.mode() & 0o077 == 0,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    fn scratch_entries(&self, root: &Path, limit: usize) -> io::Result<Vec<PathBuf>> {
        match std::fs::read_dir(root) {
            Ok(entries) => {
                first_entries(entries.map(|entry| entry.map(|entry| entry.path())), limit)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    #[cfg(unix)]
    fn create_profile(&self, root: &Path, name: &OsStr) -> io::Result<ProfileIdentity> {
        host_fs::create_profile(root, name)
    }

    #[cfg(unix)]
    fn profile_identity(&self, root: &Path, name: &OsStr) -> io::Result<ProfileIdentity> {
        host_fs::profile_identity(root, name)
    }

    #[cfg(unix)]
    fn remove_profile(
        &self,
        root: &Path,
        name: &OsStr,
        expected: &ProfileIdentity,
        gate: &mut RemovalGate<'_>,
    ) -> io::Result<()> {
        host_fs::remove_profile(root, name, expected, gate)
    }
}

/// The first `limit` items of a directory walk, pulling no further. Any
/// entry that could not be read fails the whole walk.
fn first_entries(
    entries: impl Iterator<Item = io::Result<PathBuf>>,
    limit: usize,
) -> io::Result<Vec<PathBuf>> {
    entries.take(limit).collect()
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    cerebellum_core::private_fs::create_dir(path)
}

#[cfg(unix)]
fn set_private_dir_permissions(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn set_private_dir_permissions(_path: &Path) -> io::Result<()> {
    Ok(())
}

// ---------------------------------------------------------------------------
// The capture module
// ---------------------------------------------------------------------------

/// Host facts and seams a capture runs against.
#[cfg_attr(test, derive(Clone))]
pub struct CaptureEnv {
    /// Whether this platform's placement proof exists. macOS only today.
    pub platform_supported: bool,
    /// The capture root, or `None` when the temporary directory is unusable.
    pub root: Option<PathBuf>,
    pub exclusion: Arc<dyn BackupExclusion>,
    pub fs: Arc<dyn CaptureFs>,
    /// The same handoff bound `browser.present` uses.
    pub handoff_duration: Duration,
    /// The same poll interval `browser.present` uses.
    pub poll_interval: Duration,
    /// Deadline for each single browser operation.
    pub drive_deadline_ms: u64,
    /// See [`VERIFICATION_MIN_SPACING`].
    pub verification_min_spacing: Duration,
    /// See [`VERIFICATION_RETRY_INTERVAL`].
    pub verification_retry_interval: Duration,
    /// See [`VERIFICATION_DEADLINE`].
    pub verification_deadline: Duration,
    /// See [`vault::DEPOSIT_DEADLINE`].
    pub deposit_deadline: Duration,
    /// The wait before each retry of a transient vault refusal; its length is
    /// the number of retries. See [`vault::RETRY_BACKOFF`].
    pub deposit_backoff: Vec<Duration>,
}

impl CaptureEnv {
    /// The host this module runs on.
    pub fn production(drive_deadline_ms: u64) -> Self {
        Self::production_with_root(drive_deadline_ms, production_root())
    }

    pub(crate) fn production_with_root(drive_deadline_ms: u64, root: Option<PathBuf>) -> Self {
        Self {
            platform_supported: cfg!(target_os = "macos"),
            root,
            exclusion: Arc::new(Tmutil::default()),
            fs: Arc::new(HostFs),
            handoff_duration: Duration::from_millis(crate::browser_session::HANDOFF_DURATION_MS),
            poll_interval: Duration::from_millis(crate::browser_session::HANDOFF_POLL_INTERVAL_MS),
            drive_deadline_ms,
            verification_min_spacing: VERIFICATION_MIN_SPACING,
            verification_retry_interval: VERIFICATION_RETRY_INTERVAL,
            verification_deadline: VERIFICATION_DEADLINE,
            deposit_deadline: vault::DEPOSIT_DEADLINE,
            deposit_backoff: vault::RETRY_BACKOFF.to_vec(),
        }
    }
}

/// Module-owned capture state: one capture at a time, and the deletion
/// failures the residue refusal reports.
pub struct CaptureModule {
    env: CaptureEnv,
    browser_off: bool,
    launcher: Mutex<Option<Arc<dyn CaptureLauncher>>>,
    vault: Mutex<Option<Arc<dyn vault::CookieVault>>>,
    in_progress: Arc<Mutex<bool>>,
    /// Paths whose deletion failed, with the error kind. The residue refusal
    /// names the path from disk; this adds why the module could not remove it.
    failed_deletions: Mutex<BTreeMap<PathBuf, ResidueCause>>,
    /// What the checked cleanup reads about leftover capture directories.
    /// Set at startup from the launch service, whether or not a launcher is
    /// published; until then nothing left over can be proved removable.
    scratch_evidence: Mutex<Option<Arc<dyn ScratchEvidence>>>,
    /// Profile directories this process created, with their identity right
    /// after creation. Ownership evidence only for the call that created
    /// one, to dispose of it (a capture that stopped before its launch intent
    /// was written has no other); to any cleanup it is only a veto.
    created_profiles: Arc<Mutex<BTreeMap<PathBuf, ProfileIdentity>>>,
    #[cfg(test)]
    detached: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    detached_settlement: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    /// Told each time the capture slot is released.
    #[cfg(any(test, target_os = "macos"))]
    slot_released: Arc<tokio::sync::Notify>,
}

/// Everything a capture call needs from the route that made it.
pub struct CaptureCall<'a, Cancelled> {
    pub accepted: &'a AcceptedBindFacts,
    /// The module's computer grants, which hold the login card: a call
    /// joins a card already open for the same capture, takes a late approval
    /// once, or raises the card with Cingulate and waits a bounded time in the
    /// call (see [`ComputerGrants::require_login`]).
    pub grants: &'a Arc<ComputerGrants>,
    /// This call's need for consent, with the live agent call the card is
    /// raised under.
    pub consent: LoginConsentRequest,
    /// Whether the caller cancelled the request, its route went away, or the
    /// module began draining.
    pub cancelled: Cancelled,
}

struct DepositGate(bool);

impl cerebellum_computer::dispatch::MutationGate for DepositGate {
    fn begin_mutation(&self) -> bool {
        !self.stopped()
    }

    fn stopped(&self) -> bool {
        self.0
    }
}

/// A finished capture and its reply.
#[derive(Debug)]
pub struct CaptureOutcome {
    pub reply: Value,
    pub(crate) deposit_unknown: bool,
}

impl crate::browser::activity::ReplyOutcome for CaptureOutcome {
    fn outcome(&self) -> cerebellum_core::activity::Code {
        self.reply.outcome()
    }
}

/// The window is ready, but observation waits until the caller has durably
/// recorded who must receive its settlement. A failed write aborts the capture.
pub(crate) struct CaptureHandoff {
    pub origin: String,
    pub expires_in_ms: u64,
    pub window: SignInWindow,
    pub proceed: tokio::sync::oneshot::Sender<bool>,
}

enum HandoffFailure {
    /// The sign-in page wasn't opened. `host` is the page's host alone.
    Navigate {
        error: CaptureNavigateError,
        host: String,
    },
    Present(Trouble),
    Stage(&'static str),
}

impl HandoffFailure {
    fn refusal(&self) -> Value {
        match self {
            Self::Navigate { error, host } => error.refusal(host),
            Self::Present(trouble) => drive::present_refusal(*trouble),
            Self::Stage(stage) => json!({"stage": stage, "remedy": "retry the capture"}),
        }
    }
}

enum HandoffEnd {
    /// The heuristic held and a verification load showed the session works.
    LoginVerified,
    /// `unverified` carries the last verification's failure when the login
    /// heuristic held at least once but no verification passed, and is `None`
    /// when the heuristic never held.
    Expired {
        unverified: Option<VerificationFailure>,
    },
    Exited {
        unverified: Option<VerificationFailure>,
    },
    Cancelled,
}

/// The one capture slot. Clones share it, and it is released only when the
/// last clone is dropped. Every blocking task a capture starts (its cleanup,
/// placement proof, launch and browser work, the close among it) holds a
/// clone until that task has ended, so a caller that is dropped while one
/// runs cannot free the slot for another capture early.
#[derive(Clone)]
struct InProgress {
    _hold: Arc<SlotHold>,
}

struct SlotHold {
    busy: Arc<Mutex<bool>>,
    #[cfg(any(test, target_os = "macos"))]
    released: Arc<tokio::sync::Notify>,
}

impl Drop for SlotHold {
    fn drop(&mut self) {
        *self
            .busy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
        #[cfg(any(test, target_os = "macos"))]
        self.released.notify_waiters();
        // Capture tests can also look for a release that already happened.
        #[cfg(test)]
        self.released.notify_one();
    }
}

impl CaptureModule {
    pub fn new(env: CaptureEnv) -> Self {
        Self {
            env,
            browser_off: false,
            launcher: Mutex::new(None),
            vault: Mutex::new(None),
            in_progress: Arc::new(Mutex::new(false)),
            failed_deletions: Mutex::new(BTreeMap::new()),
            scratch_evidence: Mutex::new(None),
            created_profiles: Arc::new(Mutex::new(BTreeMap::new())),
            #[cfg(test)]
            detached: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            detached_settlement: Mutex::new(None),
            #[cfg(any(test, target_os = "macos"))]
            slot_released: Arc::new(tokio::sync::Notify::new()),
        }
    }

    pub(crate) fn with_browser_off(mut self, off: bool) -> Self {
        self.browser_off = off;
        self
    }

    #[cfg(test)]
    pub(crate) fn note_detached(&self) {
        self.detached
            .store(true, std::sync::atomic::Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn is_detached(&self) -> bool {
        self.detached.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Resolves after the capture slot is next released (or at once if it
    /// was released since the last wait).
    #[cfg(test)]
    #[cfg_attr(
        not(unix),
        expect(dead_code, reason = "the tests that wait on it are Unix-only")
    )]
    pub(crate) async fn slot_released(&self) {
        self.slot_released.notified().await;
    }

    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn in_progress(&self) -> bool {
        *self
            .in_progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn capture_ended(&self) -> tokio::sync::futures::Notified<'_> {
        self.slot_released.notified()
    }

    #[cfg(test)]
    pub(crate) fn expect_detached_settlement(&self) -> tokio::sync::oneshot::Receiver<()> {
        let (send, receive) = tokio::sync::oneshot::channel();
        assert!(self
            .detached_settlement
            .lock()
            .unwrap()
            .replace(send)
            .is_none());
        receive
    }

    #[cfg(test)]
    pub(crate) fn note_detached_settlement(&self) {
        if let Some(send) = self.detached_settlement.lock().unwrap().take() {
            let _ = send.send(());
        }
    }

    #[cfg(test)]
    pub(crate) fn hold_slot_for_test(&self) -> impl FnOnce() + use<> {
        let slot = self.try_begin().expect("capture slot should be free");
        move || drop(slot)
    }

    /// Publish what the checked cleanup reads about leftover capture
    /// directories: the launch journal's capture intents, and the process and
    /// lock readings launch recovery uses.
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "linux", test)),
        expect(
            dead_code,
            reason = "only the macOS and Linux launch service publishes this evidence"
        )
    )]
    pub(crate) fn set_scratch_evidence(&self, evidence: Arc<dyn ScratchEvidence>) {
        *self
            .scratch_evidence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(evidence);
    }

    /// Remember a profile directory this process just created, with the
    /// identities read from held descriptors right after, as ownership
    /// evidence for the creating call's own disposal and as a veto in any
    /// cleanup.
    fn remember_created(&self, directory: &Path, created: ProfileIdentity) {
        self.created_profiles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(directory.to_path_buf(), created);
    }

    /// Everything one checked cleanup run needs, owned, so it can run on the
    /// blocking pool.
    fn cleanup_inputs(&self) -> cleanup::Inputs {
        cleanup::Inputs {
            fs: Arc::clone(&self.env.fs),
            evidence: self
                .scratch_evidence
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            created: Arc::clone(&self.created_profiles),
        }
    }

    /// Publish the launcher. Set after startup recovery, so a capture never
    /// races the reaping of an orphan from an earlier module process.
    pub fn set_launcher(&self, launcher: Arc<dyn CaptureLauncher>) {
        *self
            .launcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(launcher);
    }

    fn launcher(&self) -> Option<Arc<dyn CaptureLauncher>> {
        self.launcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Publish the vault captures deposit into. Set at module startup, once
    /// the daemon's connection file is known; that is after this module is
    /// constructed, so it cannot be a constructor argument.
    pub fn set_vault(&self, vault: Arc<dyn vault::CookieVault>) {
        *self
            .vault
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(vault);
    }

    fn vault(&self) -> Option<Arc<dyn vault::CookieVault>> {
        self.vault
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn try_begin(&self) -> Option<InProgress> {
        let mut busy = self
            .in_progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *busy {
            return None;
        }
        *busy = true;
        Some(InProgress {
            _hold: Arc::new(SlotHold {
                busy: Arc::clone(&self.in_progress),
                #[cfg(any(test, target_os = "macos"))]
                released: Arc::clone(&self.slot_released),
            }),
        })
    }

    /// Clean the capture root once at module startup.
    ///
    /// This is the checked cleanup each new sign-in also runs (see
    /// [`cleanup`]): it deletes only a profile directory the launch journal
    /// records this module making, when no browser uses it, and keeps
    /// everything else for the next capture to refuse on. It takes the
    /// capture slot first; a capture already holding it runs the same
    /// cleanup itself, so this one then leaves the directory alone. Blocking:
    /// it reads the process table.
    ///
    /// Where captures cannot run (`platform_supported` false) nothing can
    /// have made a profile, so nothing there is read or deleted.
    pub fn sweep_at_startup(&self) {
        if self.env.fs.registry_manages_profile() || !self.env.platform_supported {
            // A registry-managed directory may still be held by a different
            // supervisor; only coordinated journal recovery can dispose of it.
            return;
        }
        let Some(root) = self.env.root.clone() else {
            return;
        };
        let Some(_slot) = self.try_begin() else {
            return;
        };
        cleanup::checked_cleanup(&self.cleanup_inputs(), &root);
    }

    /// Run one capture to its end. The throwaway profile is deleted before
    /// the login is deposited and before this returns, so the session exists
    /// in one place, the vault, by the time a caller hears back.
    ///
    /// A late approval this call took (an answer the person gave after an
    /// earlier capture call had stopped waiting) can be used only once, so
    /// Cingulate is told what became of it before this returns.
    pub async fn run<Cancelled>(
        &self,
        request: &CaptureRequest,
        call: CaptureCall<'_, Cancelled>,
    ) -> CaptureOutcome
    where
        Cancelled: Fn() -> bool,
    {
        self.run_notifying(request, call, None, None).await
    }

    pub(crate) async fn run_notifying<Cancelled>(
        &self,
        request: &CaptureRequest,
        call: CaptureCall<'_, Cancelled>,
        handoff: Option<tokio::sync::oneshot::Sender<CaptureHandoff>>,
        begin_deposit: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    ) -> CaptureOutcome
    where
        Cancelled: Fn() -> bool,
    {
        let carrier = Arc::clone(&call.consent.carrier);
        let mut taken = None;
        let outcome = self
            .run_consented(request, call, &mut taken, handoff, begin_deposit)
            .await;
        if let Some(answer) = taken {
            crate::computer_grants::report_login_execution(
                &carrier,
                &answer,
                &outcome.reply,
                "captured",
            )
            .await;
        }
        outcome
    }

    /// The capture itself. `taken` is set once the call has taken a late
    /// approval, whatever happens after.
    async fn run_consented<Cancelled>(
        &self,
        request: &CaptureRequest,
        call: CaptureCall<'_, Cancelled>,
        taken: &mut Option<LoginAnswer>,
        handoff: Option<tokio::sync::oneshot::Sender<CaptureHandoff>>,
        begin_deposit: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    ) -> CaptureOutcome
    where
        Cancelled: Fn() -> bool,
    {
        let record = Record::new(request);
        crate::browser::activity::at(&request.login_url);
        for url in [&request.login_url, &request.fetch_url] {
            if host_within_domain(url, &request.credential_domain).is_none() {
                return record.refused(
                    "capture_url_outside_domain",
                    json!({
                        "url": url,
                        "remedy": format!(
                            "use https URLs on {} or one of its subdomains; the consent names only that domain",
                            request.credential_domain
                        ),
                    }),
                );
            }
        }
        let Some(origin) = request.login_origin() else {
            return record.refused(
                "capture_url_outside_domain",
                json!({"url": request.login_url, "remedy": "use a canonical https login URL"}),
            );
        };
        if !self.env.platform_supported {
            return record.refused(
                "capture_unsupported_on_platform",
                json!({"remedy": "run the capture on macOS, the only platform whose backup exclusion this module can prove"}),
            );
        }
        // Only a live call from an admitted agent session can raise the card.
        if let Err(not_live) = call.consent.carrier.live() {
            let why = NoCard::of_not_live(not_live);
            return record.refused(
                "consent_unavailable",
                json!({"detail":{"reason":why.reason(), "remedy":why.remedy()}}),
            );
        }
        let Some(launcher) = self.launcher() else {
            let remedy = if self.browser_off {
                crate::browser_choice::launch::OFF_MESSAGE
            } else {
                "configure a supported browser executable for this module"
            };
            return record.refused("capture_browser_unavailable", json!({"remedy": remedy}));
        };
        #[cfg(all(windows, windows_agent_browser_reviewed))]
        if let Err(refusal) = launcher.preflight_capture() {
            return record.refused("capture_launch_failed", refusal);
        }
        // With no vault to deposit into, the capture is refused before the
        // person is asked to sign in: the login could not be stored after.
        let Some(vault) = self.vault() else {
            return record.refused(
                "capture_not_stored",
                json!({
                    "credential_id": request.credential_id(),
                    "reason": VAULT_UNREACHABLE,
                    "remedy": "this module has no route to the vault, so nothing was captured; it needs a daemon connection",
                }),
            );
        };
        let Some(root) = self.env.root.clone() else {
            return record.refused(
                "capture_location_not_excluded",
                json!({"reason": "temporary_directory_unresolved", "remedy": "run the module with a usable per-user temporary directory"}),
            );
        };
        let Some(custody) = self.try_begin() else {
            return record.refused(
                "capture_in_progress",
                json!({"remedy": "wait for the running capture to finish, then retry"}),
            );
        };
        // The capture slot is held from here until this call returns, and
        // each blocking task below holds it too until that task has ended,
        // even if this call is dropped meanwhile.
        if self.env.fs.registry_manages_profile() {
            if let Some(refusal) = self.residue_refusal(&root) {
                return record.refused("capture_residue_present", refusal);
            }
        } else {
            // Inside the capture slot and before any browser starts, so the
            // only browsers the evidence can find are ones this capture did
            // not start. The process table read blocks, so it runs on the
            // blocking pool.
            let (inputs, cleanup_root, slot) =
                (self.cleanup_inputs(), root.clone(), custody.clone());
            let cleaned = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                cleanup::checked_cleanup(&inputs, &cleanup_root)
            })
            .await;
            let refusal = match cleaned {
                Ok(report) => report.refusal(),
                // A cleanup that did not finish proved nothing.
                Err(_) => {
                    return record.refused(
                        "capture_residue_present",
                        json!({
                            "path": root.display().to_string(),
                            "remedy": cleanup::PREVIOUS_SIGN_IN_MAY_BE_OPEN,
                        }),
                    )
                }
            };
            if let Some(refusal) = refusal {
                return record.refused("capture_residue_present", refusal);
            }
        }
        if (call.cancelled)() {
            return record.ended("cancelled", None);
        }
        let question = consent_question(request);
        let consent_desk = call.consent.carrier.desk();
        // The consent wait owns detaching or withdrawing the card. A polling
        // cancellation must signal that wait and keep it alive until cleanup
        // finishes, even when Cingulate's detach reply is not ready yet.
        let answer = {
            let mut consent = call.consent;
            let cancel = consent
                .cancel
                .get_or_insert_with(crate::CancelHandle::pending)
                .clone();
            let asked = call.grants.require_login(consent, move || question.clone());
            tokio::pin!(asked);
            let check = self.env.poll_interval.min(CANCEL_CHECK_INTERVAL);
            loop {
                tokio::select! {
                    biased;
                    answer = &mut asked => break Some(answer),
                    () = tokio::time::sleep(check) => {
                        if (call.cancelled)() {
                            cancel.cancel();
                            let _ = (&mut asked).await;
                            break None;
                        }
                    }
                }
            }
        };
        let Some(answer) = answer else {
            return record.ended("cancelled", None);
        };
        let answer = match answer {
            LoginConsent::Ended(answer) => {
                if let Ending::NoCard(why) = answer.ending {
                    return record.refused(
                        "consent_unavailable",
                        json!({"detail":{"reason":why.reason(), "remedy":why.remedy()}}),
                    );
                }
                if answer.ending == Ending::Withdrawn {
                    // The consent wait watches the same cancel handle as the
                    // polling loop above, so a cancelled call can end either
                    // way, depending on which notices first. Both are the
                    // caller's cancellation, not a withdrawn question, and
                    // must give the same result.
                    if (call.cancelled)() {
                        return record.ended("cancelled", None);
                    }
                    return record.refused("capture_consent_not_given", json!({"reason":"question_withdrawn", "remedy":"The question to the person was taken back before they answered, so nothing was done. Call again to ask once more."}));
                }
                if answer.taken_approval {
                    *taken = Some(answer.clone());
                }
                answer
            }
            // Nothing was launched: the capture runs only on a call made
            // while the person is at hand, so a later approval is kept for
            // the retry rather than acted on.
            LoginConsent::Pending { ask_id } => {
                return record.refused(
                    "consent_pending",
                    json!({
                        "ask_id": ask_id,
                        "remedy": crate::computer_grants::LOGIN_CONSENT_PENDING_REMEDY,
                    }),
                )
            }
        };
        if (call.cancelled)() {
            return record.ended("cancelled", None);
        }
        if let Some(reason) = consent_refusal(&answer.ending) {
            return record.refused(
                "capture_consent_not_given",
                json!({"reason": reason, "remedy": consent_refusal_remedy(reason)}),
            );
        }
        // The deposit's `consent_ref` is the Cingulate id of the card the
        // person approved, so the vault's audit row names a consent Cingulate
        // recorded. An id that cannot be a `consent_ref` is refused here,
        // before the person is asked to sign in for nothing. This module's own
        // id for the rendered card is never used instead: it is never sent,
        // so nothing could trace a reference built from it.
        let Some(consent_ref) = answered_elicitation_id(&answer) else {
            return record.refused(
                "capture_not_stored",
                json!({
                    "credential_id": request.credential_id(),
                    "reason": CONSENT_NOT_LINKABLE,
                    "remedy": "nothing was captured: the person approved, but the approved card's id cannot serve as the vault's consent reference, so the approval cannot be linked to the stored login. Retry; if it happens again, the module needs attention.",
                }),
            );
        };

        // Placement: proven on every capture, because a person can change
        // Time Machine settings between two of them.
        let registry_manages_profile = self.env.fs.registry_manages_profile();
        if registry_manages_profile {
            let fs = Arc::clone(&self.env.fs);
            let checked_root = root.clone();
            let prepared =
                tokio::task::spawn_blocking(move || fs.prepare_root(&checked_root)).await;
            let problem = match prepared {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(ProfileDirectoryProblem::from(&error)),
                Err(_) => Some(ProfileDirectoryProblem::Unusable),
            };
            if let Some(problem) = problem {
                return record.refused("capture_launch_failed", problem.refusal());
            }
        } else {
            let tool = self.env.exclusion.tool_name();
            let not_excluded = |reason: &str| {
                // A tool that did not answer says nothing about the exclusion, so
                // the caller is not sent to fix one that may already be in place.
                let remedy = match reason {
                "timed_out" => format!("{tool} did not answer in time; nothing was captured. Retry; if it keeps happening, check {tool} on this computer"),
                _ => format!("make {tool} report {} as excluded, then retry", root.display()),
            };
                json!({
                    "tool": tool,
                    "path": root.display().to_string(),
                    "reason": reason,
                    "remedy": remedy,
                })
            };
            // Each step below can run `tmutil` for seconds, so the sequence runs
            // on the blocking pool rather than holding an async worker.
            let (fs, exclusion, probe_root, slot) = (
                Arc::clone(&self.env.fs),
                Arc::clone(&self.env.exclusion),
                root.clone(),
                custody.clone(),
            );
            let proved = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                prove_excluded(fs.as_ref(), exclusion.as_ref(), &probe_root)
            })
            .await;
            match proved {
                Ok(Ok(())) => {}
                Ok(Err(reason)) => {
                    return record.refused("capture_location_not_excluded", not_excluded(reason))
                }
                // A check that did not finish proved nothing.
                Err(_) => {
                    return record.refused(
                        "capture_location_not_excluded",
                        not_excluded(ToolError::Failed.as_str()),
                    )
                }
            }
        }
        if (call.cancelled)() {
            return record.ended("cancelled", None);
        }

        let capture_id = new_capture_id();
        let attempt = format!("capture-{capture_id}");
        let profile_parent = if registry_manages_profile {
            root.join("profiles")
        } else {
            root.clone()
        };
        let profile_name = format!("profile-{capture_id}");
        let mut placement = CapturePlacement {
            root: root.clone(),
            profile_directory: profile_parent.join(&profile_name),
            creation_stamp: None,
        };
        if !registry_manages_profile {
            let created = match self.env.fs.create_profile(&root, OsStr::new(&profile_name)) {
                Ok(created) => created,
                Err(error) => {
                    let problem = ProfileDirectoryProblem::from(&error);
                    return record.refused("capture_launch_failed", problem.refusal());
                }
            };
            self.remember_created(&placement.profile_directory, created);
            // The stamp comes from the identities read when the directory was
            // created, never from a later reading. Without them nothing could
            // vouch for the directory after a restart, so the capture stops.
            let Some((stable_root, stable_directory)) = created.stable else {
                self.dispose(&custody, None, &placement, CaptureScratch::Dispose)
                    .await;
                let problem = ProfileDirectoryProblem::Unusable;
                return record.refused("capture_launch_failed", problem.refusal());
            };
            placement.creation_stamp = Some(capture_stamp(
                &attempt,
                &placement.profile_directory,
                &stable_root,
                &stable_directory,
            ));
        }
        let accepted = call.accepted.clone();
        let launch_placement = placement.clone();
        if consent_desk.begin_execution(&consent_ref).is_err() {
            self.dispose(&custody, None, &placement, CaptureScratch::Dispose)
                .await;
            return record.refused("consent_unavailable", json!({"reason":"grant_store_unavailable", "remedy":"The consent registry could not be saved; retry when storage is available."}));
        }
        let invocation = crate::grant_enforcement::current_invocation();
        let effect = crate::browser::activity::EffectContext::capture(&call.accepted.identity)
            .taken_back_by_the_call();
        let slot = custody.clone();
        let launched = tokio::task::spawn_blocking(move || {
            // The Windows session can change while the person answers the card.
            #[cfg(all(windows, windows_agent_browser_reviewed))]
            let preflight = launcher
                .preflight_capture()
                .map_err(|refusal| (refusal, CaptureScratch::Dispose));
            #[cfg(not(all(windows, windows_agent_browser_reviewed)))]
            let preflight = Ok(());
            let launched = preflight.and_then(|()| {
                let admission = effect.admit().map_err(|_| {
                    (
                        json!({"stage":"launch_task","remedy":"retry the capture"}),
                        CaptureScratch::Dispose,
                    )
                })?;
                effect
                    .perform(admission, || {
                        launcher.launch_capture_cancellable(
                            &accepted,
                            &attempt,
                            &launch_placement,
                            &|| {
                                invocation
                                    .as_ref()
                                    .is_some_and(|guard| guard.check().is_err())
                            },
                        )
                    })
                    .map_err(|(refusal, scratch)| (refusal.reply(), scratch))
            });
            // Returned behind the result, so a result nobody awaits any more
            // (a started browser among it) is dropped before the slot is.
            (launched, slot)
        })
        .await
        .map(|(launched, _slot)| launched)
        // The launch task failed, so whether it started a browser is
        // unknown: nothing proves the profile unused.
        .unwrap_or_else(|_| {
            Err((
                json!({"stage": "launch_task", "remedy": "retry the capture"}),
                CaptureScratch::Retain,
            ))
        });
        let browser = match launched {
            Ok(browser) => browser,
            Err((mut refusal, scratch)) => {
                let disposal = self.dispose(&custody, None, &placement, scratch).await;
                if disposal.retained {
                    refusal["remedy"] = json!(RETAINED_SCRATCH_REMEDY);
                }
                return record.refused("capture_launch_failed", refusal);
            }
        };
        // From here a browser was started. Its handle is lost only if a
        // blocking task failed, and then nothing proves it gone.
        let dispose = |browser| self.dispose(&custody, browser, &placement, CaptureScratch::Retain);
        // A caller can cancel after the launcher has already returned a ready
        // browser. Close it before showing anything to the person.
        if (call.cancelled)() {
            return record.after_capture_cancellation(dispose(Some(browser)).await);
        }

        let (browser, end) = self
            .hand_off(
                &custody,
                browser,
                request,
                &origin,
                &call.cancelled,
                handoff,
                crate::browser::activity::EffectContext::capture(&call.accepted.identity)
                    .taken_back_by_the_call(),
            )
            .await;
        let end = match end {
            Ok(end) => end,
            Err(error) => {
                dispose(browser).await;
                return record.refused("capture_launch_failed", error.refusal());
            }
        };
        let outcome_word = match end {
            HandoffEnd::LoginVerified => None,
            HandoffEnd::Expired { unverified } => Some(("expired", unverified)),
            HandoffEnd::Exited { unverified } => Some(("no_login_observed", unverified)),
            HandoffEnd::Cancelled => Some(("cancelled", None)),
        };
        if let Some((word, unverified)) = outcome_word {
            let disposal = dispose(browser).await;
            if word == "cancelled" {
                return record.after_capture_cancellation(disposal);
            }
            return match unverified {
                None if word == "no_login_observed" => {
                    record.ended(word, Some(drive::CLOSED_WITHOUT_SIGN_IN))
                }
                None => record.ended(word, None),
                Some(failure) => record.ended_unverified(word, &request.fetch_url, failure),
            };
        }

        let Some(browser) = browser else {
            dispose(None).await;
            return record.refused(
                "capture_launch_failed",
                json!({"stage": "handoff_poll", "remedy": "retry the capture"}),
            );
        };
        // Login verified: read the header the holder's own request would send.
        let fetch_url = request.fetch_url.clone();
        let deadline_ms = self.env.drive_deadline_ms;
        let (browser, header) = on_browser(&custody, browser, move |browser| {
            drive::read_cookies(browser, &fetch_url, deadline_ms)
        })
        .await;
        let header = match header.unwrap_or(Err(Trouble::ToolFailed)) {
            Ok(Ok(header)) => header,
            Ok(Err(CookieHeaderError::Empty)) => {
                dispose(browser).await;
                return record.refused(
                    "capture_no_cookies_for_url",
                    json!({"url": request.fetch_url, "remedy": "check fetch_url is the URL the holder requests after login, then capture again"}),
                );
            }
            Ok(Err(CookieHeaderError::Unusable)) => {
                dispose(browser).await;
                return record.refused(
                    "capture_header_unusable",
                    json!({"url": request.fetch_url, "remedy": "this site's cookies cannot be carried as one request header"}),
                );
            }
            Err(trouble) => {
                dispose(browser).await;
                return record
                    .refused("capture_launch_failed", drive::cookie_read_refusal(trouble));
            }
        };
        if (call.cancelled)() {
            drop(header);
            return record.after_capture_cancellation(dispose(browser).await);
        }

        // The header moves into the request bytes and is wiped there as soon
        // as they exist; from here the request is the only copy of the cookie.
        let credential_id = request.credential_id();
        let deposit_request = vault_wire::deposit_request(
            &credential_id,
            header,
            &consent_ref,
            request.account_email(),
        );
        // The profile goes before the deposit: once the login is stored, no
        // second copy of the session may exist. Ordinary request cancellation
        // from here changes nothing; exact scope end is checked at the deposit
        // boundary below, and the deposit has its own deadline.
        let disposal = dispose(browser).await;
        let deposit_request = match deposit_request {
            Ok(deposit_request) => deposit_request,
            // Checked against the vault's cookie rules before anything is
            // sent, so an oversize or odd header gets its own answer rather
            // than the vault's generic `invalid_payload`.
            Err(vault_wire::RequestBuildError::CookieNotStorable) => {
                return record.not_stored(COOKIE_NOT_STORABLE,
                    Some(format!(
                        "this site's cookie header cannot be stored in the vault, which takes 1 to {} bytes with no control characters other than tab; nothing was stored.",
                        vault_wire::MAX_COOKIE_BYTES
                    )),
                )
            }
            Err(_) => return record.not_stored(REQUEST_UNBUILDABLE, None),
        };
        if !disposal.deleted {
            // A copy of the session survives in the profile, and a deposit
            // cannot be withdrawn, so nothing is stored.
            drop(deposit_request);
            return record.refused(
                "capture_profile_not_deleted",
                json!({
                    "path": placement.profile_directory.display().to_string(),
                    "remedy": if disposal.retained { RETAINED_SCRATCH_REMEDY.to_owned() } else { capture_cleanup_remedy(registry_manages_profile, || format!("remove {}, then capture again", placement.profile_directory.display())) },
                }),
            );
        }

        // The original call was answered with capture_pending before the person signed in.
        // The capture must still be live, and its held call must still allow the deposit.
        let end = vault::deposit(
            || {
                cerebellum_computer::dispatch::may_act(
                    &DepositGate((call.cancelled)()),
                    || begin_deposit.as_ref().is_none_or(|begin| begin()),
                    &call.accepted.identity.witness,
                )
            },
            vault.as_ref(),
            deposit_request,
            &credential_id,
            self.env.deposit_deadline,
            &self.env.deposit_backoff,
        )
        .await;
        if matches!(end, vault::DepositEnd::Cancelled) {
            return record.ended("cancelled", None);
        }
        record.deposited(end, self.env.deposit_deadline)
    }

    /// Hand the window to the person and observe it until their session works.
    /// The handover notification lets a keyed caller detach this observation
    /// from the request after durably recording its settlement obligation.
    ///
    /// Each poll first applies the login heuristic `browser.present` uses (a
    /// credential field came and went, the origin gained cookie names, the
    /// page is back on the origin). That heuristic also holds between the
    /// steps of a multi-step sign-in, so it only nominates a moment: the
    /// handoff ends as a login only when a verification load of `fetch_url`
    /// then passes [`session_verified`]. A failed verification keeps the
    /// handoff open for the person to finish; see [`VerificationRecord::due`]
    /// for when it is tried again.
    #[allow(clippy::too_many_arguments)]
    async fn hand_off<Cancelled: Fn() -> bool>(
        &self,
        slot: &InProgress,
        browser: Box<dyn CaptureBrowser>,
        request: &CaptureRequest,
        origin: &str,
        cancelled: &Cancelled,
        handoff: Option<tokio::sync::oneshot::Sender<CaptureHandoff>>,
        effect: crate::browser::activity::EffectContext,
    ) -> (
        Option<Box<dyn CaptureBrowser>>,
        Result<HandoffEnd, HandoffFailure>,
    ) {
        let deadline_ms = self.env.drive_deadline_ms;
        let login_url = request.login_url.clone();
        let navigation = effect.clone();
        let (browser, navigated) = on_browser(slot, browser, move |browser| {
            navigation.admit().ok().map(|admission| {
                navigation.perform(admission, || {
                    navigate::open_sign_in_page(browser, &login_url, deadline_ms)
                })
            })
        })
        .await;
        let (Some(browser), Some(navigated)) = (browser, navigated) else {
            return (None, Err(HandoffFailure::Stage(navigate::STAGE)));
        };
        let Some(navigated) = navigated else {
            return (Some(browser), Ok(HandoffEnd::Cancelled));
        };
        if let Err(error) = navigated {
            let host = origin.trim_start_matches("https://").to_owned();
            return (Some(browser), Err(HandoffFailure::Navigate { error, host }));
        }
        // Navigation can outlast a Cancel; the window is not shown for a
        // call that was cancelled meanwhile.
        if cancelled() {
            return (Some(browser), Ok(HandoffEnd::Cancelled));
        }
        let opening_origin = origin.to_string();
        let (browser, opened) = on_browser(slot, browser, move |browser| {
            let Ok(admission) = effect.admit() else {
                return Ok(None);
            };
            let (window, names) = effect
                .perform(admission, || browser.present(deadline_ms))
                .and_then(|window| {
                    let names = browser.cookie_names_for_origin(&opening_origin, deadline_ms)?;
                    Ok((window, names))
                })
                .map_err(|error| Trouble::of(browser, &error, deadline_ms))?;
            // Preserve the credential step even if sign-in finishes before the
            // first poll after the window is handed to the person.
            let credential_field = browser.has_credential_field(deadline_ms).unwrap_or(false);
            Ok::<_, Trouble>(Some((window, names, credential_field)))
        })
        .await;
        let (window, opening_cookie_names, mut saw_credential_field) = match opened {
            Some(Ok(Some(baseline))) => baseline,
            Some(Ok(None)) => return (browser, Ok(HandoffEnd::Cancelled)),
            Some(Err(trouble)) => return (browser, Err(HandoffFailure::Present(trouble))),
            None => return (browser, Err(HandoffFailure::Stage("present"))),
        };
        let Some(mut browser) = browser else {
            return (None, Err(HandoffFailure::Stage("present")));
        };

        // The window is shown, but the caller has not been told it was
        // handed over: a Cancel that came in meanwhile still ends the capture.
        if cancelled() {
            return (Some(browser), Ok(HandoffEnd::Cancelled));
        }
        if let Some(handoff) = handoff {
            let (proceed, saved) = tokio::sync::oneshot::channel();
            let ready = CaptureHandoff {
                origin: origin.to_owned(),
                expires_in_ms: self.env.handoff_duration.as_millis() as u64,
                window,
                proceed,
            };
            if handoff.send(ready).is_err() || saved.await != Ok(true) {
                return (Some(browser), Ok(HandoffEnd::Cancelled));
            }
        }

        let guard = crate::call_context::ROUTE_GUARD.try_with(Arc::clone).ok();
        let _parked = guard.as_ref().map(|guard| guard.park_on_consent());
        // The runtime's clock, so tests can run a full-length handoff in
        // paused time; in production it is the same monotonic clock.
        let started = tokio::time::Instant::now();
        let mut verification = VerificationRecord::default();
        loop {
            if cancelled() {
                return (Some(browser), Ok(HandoffEnd::Cancelled));
            }
            if started.elapsed() >= self.env.handoff_duration {
                return (
                    Some(browser),
                    Ok(HandoffEnd::Expired {
                        unverified: verification.last_failure(),
                    }),
                );
            }
            // Neither the wait nor the reads below run past the handoff's
            // end, so the person's window is held no longer than promised.
            tokio::time::sleep(
                self.env
                    .poll_interval
                    .min(self.env.handoff_duration.saturating_sub(started.elapsed())),
            )
            .await;
            let left = self.env.handoff_duration.saturating_sub(started.elapsed());
            if left.is_zero() {
                // The deadline check at the top of the loop ends it.
                continue;
            }
            let poll_origin = origin.to_string();
            let saw = saw_credential_field;
            let opening = opening_cookie_names.clone();
            let (returned, polled) = on_browser(slot, browser, move |browser| {
                let end = Instant::now() + left;
                // A liveness reading that failed is not evidence the person
                // closed the window, so the handoff stays open on it and the
                // login observation below still runs.
                if browser.liveness() == crate::browser_launch::BrowserProcessLiveness::Gone {
                    return Poll::Exited;
                }
                let still_open = Poll::Open {
                    saw_credential_field: saw,
                };
                let Some(cap) = read_cap(deadline_ms, end) else {
                    return still_open;
                };
                // The person closed the window, so nobody can sign in any more.
                if browser.has_open_tab(cap) == Ok(false) {
                    return Poll::Exited;
                }
                // Read failures leave the handoff open, as they do for
                // `browser.present`: a page mid-navigation fails a read.
                let Some(cap) = read_cap(deadline_ms, end) else {
                    return still_open;
                };
                let Ok(current) = browser.cookie_names_for_origin(&poll_origin, cap) else {
                    return still_open;
                };
                let Some(cap) = read_cap(deadline_ms, end) else {
                    return still_open;
                };
                let Ok(url) = browser.main_frame_url(cap) else {
                    return still_open;
                };
                let Some(cap) = read_cap(deadline_ms, end) else {
                    return still_open;
                };
                let Ok(has_credential_field) = browser.has_credential_field(cap) else {
                    return still_open;
                };
                if crate::browser_session::handoff_login_observed(
                    saw,
                    has_credential_field,
                    &opening,
                    &current,
                    &url,
                    &poll_origin,
                ) {
                    Poll::HeuristicHeld(HeuristicInputs {
                        cookie_names: current,
                        url,
                    })
                } else {
                    Poll::Open {
                        saw_credential_field: saw || has_credential_field,
                    }
                }
            })
            .await;
            let Some(returned) = returned else {
                return (None, Err(HandoffFailure::Stage("handoff_poll")));
            };
            browser = returned;
            let inputs = match polled {
                Some(Poll::HeuristicHeld(inputs)) => inputs,
                Some(Poll::Exited) => {
                    return (
                        Some(browser),
                        Ok(HandoffEnd::Exited {
                            unverified: verification.last_failure(),
                        }),
                    )
                }
                Some(Poll::Open {
                    saw_credential_field: saw,
                }) => {
                    saw_credential_field = saw;
                    continue;
                }
                None => return (Some(browser), Err(HandoffFailure::Stage("handoff_poll"))),
            };
            if !verification.due(
                &inputs,
                Instant::now(),
                self.env.verification_min_spacing,
                self.env.verification_retry_interval,
            ) {
                continue;
            }
            // The handoff deadline bounds the verification too, so a load
            // started just before it cannot hold the person's window open past
            // the time the caller was promised.
            let budget = self
                .env
                .verification_deadline
                .min(self.env.handoff_duration.saturating_sub(started.elapsed()));
            let budget_ms = u64::try_from(budget.as_millis()).unwrap_or(u64::MAX);
            if budget_ms == 0 {
                // The deadline check at the top of the loop ends the handoff
                // next. A failure an earlier verification found says more
                // than "no time was left", so it is kept when there is one.
                if verification.last_failure().is_none() {
                    verification.failed(inputs, VerificationFailure::NotChecked, Instant::now());
                }
                continue;
            }
            let fetch_url = request.fetch_url.clone();
            let (returned, probed) = on_browser(slot, browser, move |browser| {
                browser.verify_session(&fetch_url, budget_ms)
            })
            .await;
            let Some(returned) = returned else {
                return (None, Err(HandoffFailure::Stage("session_verification")));
            };
            browser = returned;
            let verdict = match probed {
                Some(Ok(probe)) => session_verified(&request.fetch_url, &probe),
                Some(Err(CaptureDriveError::PageFailed(error))) => {
                    Err(VerificationFailure::Unreadable(error))
                }
                Some(Err(_)) | None => Err(VerificationFailure::Unreadable(None)),
            };
            match verdict {
                Ok(()) => return (Some(browser), Ok(HandoffEnd::LoginVerified)),
                // Not the end of the handoff: the person may still be part way
                // through a multi-step sign-in.
                Err(failure) => verification.failed(inputs, failure, Instant::now()),
            }
        }
    }
}

enum Poll {
    Open { saw_credential_field: bool },
    HeuristicHeld(HeuristicInputs),
    Exited,
}

/// What the login heuristic read on a poll where it held. Names and a URL
/// only, never a cookie value.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeuristicInputs {
    cookie_names: BTreeSet<String>,
    url: String,
}

/// One handoff's record of its failed verifications, used to decide when the
/// next verification may start. Verifications run one at a time on the
/// handoff's own task, so a second can never start while one is in flight.
#[derive(Default)]
struct VerificationRecord {
    /// What the heuristic read before the last failed verification, when that
    /// verification finished, and why it failed.
    last: Option<(HeuristicInputs, Instant, VerificationFailure)>,
}

impl VerificationRecord {
    /// Whether a poll on which the heuristic held should verify. The first
    /// such poll always does. After a failure the next waits at least
    /// `min_spacing`, and then goes ahead if the heuristic's inputs changed,
    /// or once `retry_interval` has passed if they did not.
    fn due(
        &self,
        inputs: &HeuristicInputs,
        now: Instant,
        min_spacing: Duration,
        retry_interval: Duration,
    ) -> bool {
        let Some((previous, finished, _)) = &self.last else {
            return true;
        };
        let since = now.saturating_duration_since(*finished);
        since >= retry_interval || (since >= min_spacing && previous != inputs)
    }

    fn failed(&mut self, inputs: HeuristicInputs, failure: VerificationFailure, at: Instant) {
        self.last = Some((inputs, at, failure));
    }

    /// The last failure, when the heuristic held but no verification passed.
    fn last_failure(&self) -> Option<VerificationFailure> {
        self.last.as_ref().map(|(_, _, failure)| failure.clone())
    }
}

/// Prepare the capture root and prove the backup tool excludes it, or name
/// why it could not be proved. Blocking: each step may run a subprocess.
///
/// The root is read first, and an exclusion is added only when it is not
/// already excluded. The per-user temporary directory is excluded by Time
/// Machine's own rules, and `tmutil addexclusion` was measured at about 11 s
/// on this machine while `isexcluded` answers in under 1.5 s, so adding
/// unconditionally made every capture outrun its deadline on an exclusion
/// that was already in place.
fn prove_excluded(
    fs: &dyn CaptureFs,
    exclusion: &dyn BackupExclusion,
    root: &Path,
) -> Result<(), &'static str> {
    if fs.prepare_root(root).is_err() {
        return Err("capture_directory_unusable");
    }
    if exclusion.is_excluded(root).map_err(ToolError::as_str)? {
        return Ok(());
    }
    exclusion.add_exclusion(root).map_err(ToolError::as_str)?;
    match exclusion.is_excluded(root).map_err(ToolError::as_str)? {
        true => Ok(()),
        false => Err("included"),
    }
}

/// The deadline for one read of a handoff poll: its own cap, cut to what is
/// left before `end`. `None` once nothing is left, so no read starts that
/// could only run past the handoff's end.
fn read_cap(deadline_ms: u64, end: Instant) -> Option<u64> {
    let left = end.saturating_duration_since(Instant::now());
    let left_ms = u64::try_from(left.as_millis()).unwrap_or(u64::MAX);
    (left_ms > 0).then_some(deadline_ms.min(left_ms))
}

/// Run blocking browser work off the async runtime, handing the browser back.
///
/// `None` for the browser means the blocking task itself failed (it
/// panicked); the browser is then gone, and its launch record is left for
/// crash recovery, which terminates it by exact generation.
///
/// The work holds the capture slot until it has ended and its browser has
/// been handed back or dropped, even if the caller is dropped meanwhile.
async fn on_browser<T, F>(
    slot: &InProgress,
    browser: Box<dyn CaptureBrowser>,
    work: F,
) -> (Option<Box<dyn CaptureBrowser>>, Option<T>)
where
    T: Send + 'static,
    F: FnOnce(&mut dyn CaptureBrowser) -> T + Send + 'static,
{
    let held = HeldBrowser {
        browser,
        _slot: slot.clone(),
    };
    // The closure uses `held` only through its by-value method, so it
    // captures the whole struct, never its fields one by one.
    match tokio::task::spawn_blocking(move || held.run(work)).await {
        Ok((result, held)) => (Some(held.browser), Some(result)),
        Err(_) => (None, None),
    }
}

/// A browser together with the capture slot its work holds. Fields drop in
/// declaration order, so on every exit where this is dropped whole (a task
/// dropped before it ran, work that panicked, a result nobody awaits) the
/// browser, whose drop may close it, goes before the slot is released.
struct HeldBrowser {
    browser: Box<dyn CaptureBrowser>,
    _slot: InProgress,
}

impl HeldBrowser {
    /// Run `work` on the browser and hand back its result with the whole
    /// struct; if `work` panics, the struct is dropped whole as it unwinds.
    fn run<T>(mut self, work: impl FnOnce(&mut dyn CaptureBrowser) -> T) -> (T, Self) {
        let result = work(self.browser.as_mut());
        (result, self)
    }
}

fn new_capture_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!(
        "{nanos:x}-{:x}-{:x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// The `capture_not_stored` reason when an approval carries no usable id of
/// the card the person approved, so the deposit could not name its consent.
pub const CONSENT_NOT_LINKABLE: &str = "consent_not_linkable";

/// The Cingulate id of the card the person approved, when it can be a
/// `consent_ref`: printable ASCII with no whitespace, 1 to
/// [`vault_wire::MAX_CONSENT_REF_BYTES`] bytes. Anything else counts as absent
/// rather than being trimmed or truncated into an id Cingulate never issued.
fn answered_elicitation_id(answer: &LoginAnswer) -> Option<String> {
    if !matches!(answer.ending, Ending::Granted { .. }) {
        return None;
    }
    let id = answer.elicitation_id.as_deref()?;
    let usable = !id.is_empty()
        && id.len() <= vault_wire::MAX_CONSENT_REF_BYTES
        && id.bytes().all(|byte| byte.is_ascii_graphic());
    usable.then(|| id.to_string())
}

/// How loudly the capture's consent card notifies. High because `run` holds
/// the `browser.capture_login` call open on the answer for up to
/// `computer_grants::CONSENT_PARK_LIMIT`: the agent is blocked until the
/// person decides or that wait ends.
const CAPTURE_CONSENT_URGENCY: crate::consent_card::Urgency = crate::consent_card::Urgency::High;

/// Built before a browser exists so no captured cookie can enter the question.
pub fn consent_question(request: &CaptureRequest) -> Value {
    use crate::consent_card::*;
    let site = &request.credential_domain;
    const BROWSER_FACT: &str =
        "Sign in in a new, empty browser window; your own browser is not touched";
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    let browser_fact = format!("{BROWSER_FACT}. On Windows, the temporary sign-in folder isn't excluded from backup programs other than Windows' own, for the few minutes it exists.");
    #[cfg(not(all(windows, windows_agent_browser_reviewed)))]
    let browser_fact = BROWSER_FACT;
    let mut facts = vec![Fact::new("Account", &request.account)];
    if let Some(host) = addresses::sign_in_host(request) {
        facts.push(Fact::new("Sign-in page", host));
    }
    if let Some(page) = addresses::opened_page(request) {
        facts.push(Fact::new("Opened after sign-in", page));
    }
    facts.extend([
        Fact::new("Browser", browser_fact),
        Fact::new("Storage", "Your CortexKit login store."),
        Fact::new(
            "Other browsers",
            "Some sites allow one sign-in at a time; signing in here may sign you out of this site in your other browsers.",
        ),
    ]);
    ConsentCard {
        title: "Save a login".into(),
        prompt: format!("Save your {site} login in the Credential Vault?"),
        target: Target {
            kind: TargetKind::Site,
            label: site.clone(),
        },
        facts,
        grants: vec![ConsentOption::grant(ALLOW_DECISION, "Allow")],
        decline: ConsentOption::decline(DENY_DECISION, "Don't allow"),
        expires_in: crate::consent_card::LOGIN_CARD_LIFETIME,
        material_damage: true,
        late_execution: LateExecution::Execute,
        urgency: CAPTURE_CONSENT_URGENCY,
        // The two parts of the vault id the captured login is stored under
        // (see `CaptureRequest::credential_id`).
        scope: Scope::new()
            .with("credential_domain", request.credential_domain.as_str())
            .with("account", request.account.as_str()),
    }
    .render()
}

/// `None` only for an affirmative answer. Every other ending -- a refusal,
/// silence, a card nobody was shown, one that never left, or a choice the
/// card did not offer -- is a refusal, named so the caller can tell them
/// apart.
fn consent_refusal(ending: &Ending) -> Option<&'static str> {
    match ending {
        Ending::Granted { choice_id } if choice_id == ALLOW_DECISION => None,
        Ending::Declined { choice_id } if choice_id == DENY_DECISION => Some("deny"),
        Ending::Granted { .. } | Ending::Declined { .. } => Some("unrecognized_answer"),
        Ending::NoAnswer => Some("no_answer"),
        Ending::NotPutToAnyone => Some("not_put_to_anyone"),
        Ending::DeliveryFailed => Some("undeliverable"),
        Ending::Withdrawn => Some("question_withdrawn"),
        Ending::NoCard(why) => Some(why.reason().unwrap_or("undeliverable")),
    }
}

/// What a caller should do after each refusal [`consent_refusal`] names.
///
/// One remedy for all of them would be wrong for most: telling a caller to ask
/// again after a question nobody was shown sends it round a loop it cannot
/// leave, because the next question reaches nobody either.
fn consent_refusal_remedy(reason: &str) -> &'static str {
    match reason {
        "deny" => "nothing was captured; the person declined. Ask again only if they now want this login held.",
        "no_answer" => "nothing was captured; the answer is unavailable or was lost. Ask again.",
        "not_put_to_anyone" => "nothing was captured; the question reached nobody, so asking again will not help until a person can be reached through the caller's consent route.",
        "undeliverable" => "nothing was captured; the question could not be sent. Retry once; if it fails again, the module needs attention.",
        _ => "nothing was captured; the answer was not one this question offered. Ask again.",
    }
}

/// The `capture_not_stored` reason when no route to the vault could be opened:
/// the module has none configured, or the daemon could not be connected to.
pub const VAULT_UNREACHABLE: &str = "vault_unreachable";
/// The reason when the daemon refused to open the route to the vault.
pub const VAULT_ROUTE_REFUSED: &str = "vault_route_refused";
/// The reason when the route failed after the request was sent.
pub const VAULT_CALL_FAILED: &str = "vault_call_failed";
/// The reason when the deposit did not finish inside its deadline.
pub const VAULT_DEADLINE_EXCEEDED: &str = "vault_deadline_exceeded";
/// The reason when the vault answered outside its contract.
pub const VAULT_REPLY_MALFORMED: &str = "vault_reply_malformed";
/// The reason when the deposit request could not be built from the capture.
pub const REQUEST_UNBUILDABLE: &str = "request_unbuildable";
/// The reason when the captured header breaks the vault's cookie rules (see
/// [`vault_wire::cookie_storable`]), so no deposit was attempted.
pub const COOKIE_NOT_STORABLE: &str = "cookie_not_storable";

const INTERNAL_FAULT: &str = "an internal fault in this module's deposit; nothing was stored and capturing again will not help. Report it.";

/// What the caller should do after a vault refusal, chosen by class first:
/// a transient refusal clears by itself whatever its code, and new codes may
/// join either class.
fn vault_refusal_remedy(refusal: &vault_wire::VaultRefusal, credential_id: &str) -> String {
    if refusal.is_transient() {
        return "the vault was busy and kept refusing through every retry; nothing was stored. Capture again shortly.".to_string();
    }
    match refusal.code.as_str() {
        "not_found" => "the vault doesn't know yet that Browser and Computer Use may save logins; nothing was stored. That can last half a minute after CortexKit starts. Capture again then. If it's refused again, tell the person.".to_string(),
        "not_permitted" => format!("an operator-managed vault record already holds {credential_id}; nothing was stored. Capture under another account label, or have the operator retire that record."),
        code if code.starts_with("invalid_") => INTERNAL_FAULT.to_string(),
        _ => "the vault refused the deposit; nothing was stored.".to_string(),
    }
}

/// The journal record an attempt accumulates.
struct Record {
    credential_id: String,
}

impl Record {
    fn new(request: &CaptureRequest) -> Self {
        Self {
            credential_id: request.credential_id(),
        }
    }

    fn refused(self, code: &'static str, mut detail: Value) -> CaptureOutcome {
        // Several refusals share one code. The step that failed is a fixed word of
        // ours, and without it the log can't tell them apart.
        if let Some(stage) = detail["stage"].as_str() {
            use cerebellum_core::activity::{Code, Detail};
            crate::browser::activity::detail(Detail::Cause(Code::new(stage)));
        }
        if let Some(object) = detail.as_object_mut() {
            object.insert("outcome".into(), Value::String(code.to_string()));
        }
        CaptureOutcome {
            reply: detail,
            deposit_unknown: false,
        }
    }

    fn deposited(self, end: vault::DepositEnd, deadline: Duration) -> CaptureOutcome {
        let deposit_unknown = matches!(
            &end,
            vault::DepositEnd::CallFailed { .. }
                | vault::DepositEnd::DeadlineExceeded { sent: true }
        );
        let seconds = deadline.as_secs_f64();
        let (reason, remedy): (String, String) = match end {
            vault::DepositEnd::Cancelled => return self.ended("cancelled", None),
            vault::DepositEnd::Stored(deposited) => {
                let vault_outcome = deposited.outcome.as_str();
                let reply = json!({
                    "outcome": "captured",
                    "credential_id": self.credential_id,
                    "vault_outcome": vault_outcome,
                    "record_version": deposited.record_version,
                });
                return CaptureOutcome {
                    reply,
                    deposit_unknown: false,
                };
            }
            vault::DepositEnd::Refused(refusal) => {
                let remedy = vault_refusal_remedy(&refusal, &self.credential_id);
                (refusal.code, remedy)
            }
            vault::DepositEnd::Unreachable => (
                VAULT_UNREACHABLE.to_string(),
                "the daemon could not be reached to open a route to the vault; nothing was stored. Capture again once the daemon is running.".to_string(),
            ),
            vault::DepositEnd::RouteRefused { code } => (
                VAULT_ROUTE_REFUSED.to_string(),
                format!(
                    "the daemon refused to open a route to the vault ({}); nothing was stored. Check that claustrum is registered and that this module may reach it, then capture again.",
                    code.as_deref().unwrap_or("no code given")
                ),
            ),
            vault::DepositEnd::CallFailed { code } => (
                VAULT_CALL_FAILED.to_string(),
                format!(
                    "the route to the vault failed after the deposit was sent ({}), so the login may or may not be stored. Capturing again replaces it under the same id.",
                    code.as_deref().unwrap_or("connection closed")
                ),
            ),
            vault::DepositEnd::DeadlineExceeded { sent: true } => (
                VAULT_DEADLINE_EXCEEDED.to_string(),
                format!("the vault did not answer within {seconds} s, so the login may or may not be stored. Capturing again replaces it under the same id."),
            ),
            vault::DepositEnd::DeadlineExceeded { sent: false } => (
                VAULT_DEADLINE_EXCEEDED.to_string(),
                format!("the vault could not be reached within {seconds} s; nothing was stored. Capture again shortly."),
            ),
            vault::DepositEnd::RequestRejected => {
                (vault_wire::INVALID_PARAMS.to_string(), INTERNAL_FAULT.to_string())
            }
            vault::DepositEnd::Malformed => {
                (VAULT_REPLY_MALFORMED.to_string(), INTERNAL_FAULT.to_string())
            }
        };
        let mut outcome = self.not_stored(&reason, Some(remedy));
        outcome.deposit_unknown = deposit_unknown;
        outcome
    }

    /// The login was captured but is not in the vault, and nothing else holds
    /// it: the header and the request were wiped and the profile is gone.
    fn not_stored(self, reason: &str, remedy: Option<String>) -> CaptureOutcome {
        let reply = json!({
            "outcome": "capture_not_stored",
            "credential_id": self.credential_id,
            "reason": reason,
            "remedy": remedy.unwrap_or_else(|| INTERNAL_FAULT.to_string()),
        });
        CaptureOutcome {
            reply,
            deposit_unknown: false,
        }
    }

    /// A handoff that ended after the login heuristic held but no verification
    /// showed a working session. The reply includes the last verification result.
    fn ended_unverified(
        self,
        outcome: &'static str,
        fetch_url: &str,
        failure: VerificationFailure,
    ) -> CaptureOutcome {
        let mut ended = self.ended(
            outcome,
            Some(&format!(
                "the sign-in looked finished, but loading {fetch_url} with the browser's session {}; nothing was captured. {}",
                failure.describe(),
                failure.remedy(fetch_url)
            )),
        );
        if let Some(object) = ended.reply.as_object_mut() {
            object.insert(
                "reason".into(),
                Value::String(LOGIN_NOT_VERIFIED.to_string()),
            );
        }
        ended
    }

    fn ended(self, outcome: &'static str, remedy: Option<&str>) -> CaptureOutcome {
        let mut reply = json!({"outcome": outcome});
        if let (Some(remedy), Some(object)) = (remedy, reply.as_object_mut()) {
            object.insert("remedy".into(), Value::String(remedy.to_string()));
        }
        CaptureOutcome {
            reply,
            deposit_unknown: false,
        }
    }
}

#[cfg(test)]
pub mod test_support;

#[cfg(test)]
mod tests;

#[cfg(all(test, windows, windows_agent_browser_reviewed))]
pub(crate) use tests::real_browser_tests;
#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
pub(crate) use tests::run_approved_for_launch_test;
