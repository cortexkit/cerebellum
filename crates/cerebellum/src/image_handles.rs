//! Screenshot handles a codemode program can hand to the model-call broker, and their bytes.
//!
//! A program's result is too small to carry a screenshot, so every screenshot
//! this module returns also gets a short handle. The program passes the handle
//! to the model call, and the broker asks this module (`image.resolve`) for the
//! bytes. Nothing here reaches the disk, the journal or a call record: the
//! bytes a reply carried live in memory, keyed by their handle, and they go
//! when the handle expires or the conversation that captured them ends.
//!
//! A handle is minted only for a capture whose route carries a scope stamp,
//! because the resolver authorizes a fetch by scope and an unstamped capture
//! belongs to no scope anyone could name. A capture on an unstamped route
//! omits the field, and the resolve call then refuses with `image_unavailable`.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::broker_scopes::Requested;
use crate::grant_enforcement::reply_release::{current_page_proof, PageProof};
use crate::private_content::ReplyPlane;
use crate::scope_watch::{ScopeKey, ScopeRevocation};

/// How long a handle resolves after its capture. Resolving never extends it.
pub(crate) const LIFETIME: Duration = Duration::from_secs(15 * 60);
/// The most handles one scope may hold at once.
pub(crate) const PER_SCOPE_LIMIT: usize = 8;
/// The most screenshot bytes all handles together may hold.
pub(crate) const TOTAL_BYTES_LIMIT: usize = 64 * 1024 * 1024;
/// The largest image, in encoded bytes, that a handle is minted for: 4 MiB
/// minus a 64 KiB allowance for the reply's head JSON, the frame header and
/// base64 growth. A resolve sends the image as raw bytes, so what has to fit
/// the daemon's per-frame cap is the head plus the image, not an encoding of
/// it.
///
/// This is the same number the model-call broker's `MAX_REFERENCE_IMAGE_BYTES` holds; this
/// module may not depend on the broker's crate, so the value is restated here and
/// a test pins both the arithmetic and the published number.
pub use cerebellum_core::reply_notes::IMAGE_HANDLE_MAX_BYTES;

/// How the body of a successful resolve is laid out: a big-endian length of the
/// head JSON, then the head JSON, then the image's own bytes.
///
/// The field names are the model runner's image-handle vocabulary, kept here in one
/// place so a rename is one edit.
pub(crate) const HEAD_CONTENT_TYPE: &str = "content_type";
pub(crate) const HEAD_SHA256: &str = "sha256";
pub(crate) const HEAD_LENGTH: &str = "length";

/// A resolve reply: the frame's body and whether it is a binary frame.
pub struct Resolved {
    pub body: Vec<u8>,
    pub binary: bool,
}

pub(crate) struct LiveImage {
    pub(crate) resolved: Resolved,
    pub(crate) website: Option<Arc<PageProof>>,
    pub(crate) agent_id: Option<String>,
}

/// The body of a successful resolve: `u32` head length, the head JSON, then
/// the image's own encoded bytes.
fn binary_body(content_type: &str, sha256: &str, bytes: &[u8]) -> Vec<u8> {
    let head = json!({
        HEAD_CONTENT_TYPE: content_type,
        HEAD_SHA256: sha256,
        HEAD_LENGTH: bytes.len(),
    });
    let head = serde_json::to_vec(&head).expect("a resolve head serializes");
    let mut body = Vec::with_capacity(4 + head.len() + bytes.len());
    body.extend_from_slice(&(head.len() as u32).to_be_bytes());
    body.extend_from_slice(&head);
    body.extend_from_slice(bytes);
    body
}

/// The largest body a resolve frame can carry before its 21-byte frame header
/// puts the delivered frame over the daemon's 4 MiB cap.
pub const MAX_RESOLVE_BODY_BYTES: usize = 4 * 1024 * 1024 - 21;

/// The wire operation the broker calls.
pub(crate) const RESOLVE: &str = "image.resolve";
/// The mime types a handle may hold. The resolver's reply names one, and these
/// are the encodings this module's pictures have.
const MIME_TYPES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];
/// The refusal outcome for every handle that does not resolve. One word for
/// unknown, expired and other-scope handles, so a reply never says which.
pub(crate) const UNAVAILABLE: &str = "image_unavailable";

/// A handle: `ih` followed by 32 lowercase hex characters of 16 random bytes.
pub(crate) fn new_handle() -> String {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).expect("image handle entropy unavailable");
    format!(
        "ih{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

/// Whether `value` has the exact shape `new_handle` mints. Checked before any
/// lookup, so a malformed handle costs the same single map probe an unknown
/// well-formed one does.
fn is_handle(value: &str) -> bool {
    value.len() == 34
        && value.starts_with("ih")
        && value[2..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A handle's bytes: decoded from the base64 the reply carried, wiped on drop.
struct Entry {
    website: Option<Arc<PageProof>>,
    bytes: Zeroizing<Vec<u8>>,
    mime: &'static str,
    sha256: String,
    scope: ScopeKey,
    agent_id: Option<String>,
    borrowed_head: Option<ScopeKey>,
    conversation_key: String,
    expires_ms: u64,
}

/// Where a capture was made: the scope that may resolve it, the conversation
/// whose end drops it, and the wall-clock moment its 15 minutes start.
pub(crate) struct Capture {
    website: Option<Arc<PageProof>>,
    pub(crate) scope: ScopeKey,
    agent_id: Option<String>,
    pub(crate) borrowed_head: Option<ScopeKey>,
    pub(crate) conversation_key: String,
    pub(crate) now_ms: u64,
}

pub(crate) fn mint_reply(
    planes: &crate::Planes,
    facts: &crate::AcceptedBindFacts,
    plane: ReplyPlane,
    reply: &mut Value,
) {
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    crate::computer_capability::picture_slot::record_picture_mint(None);
    if reply.get("image").is_none() {
        return;
    }
    let Some(scope) = facts.scope.as_ref() else {
        return;
    };
    let borrowed_head = if let Some(head) = facts.codemode_head.as_deref() {
        let Some(stamp) = head.scope.as_ref() else {
            return;
        };
        Some(ScopeKey::from_stamp(stamp))
    } else {
        None
    };
    // The dispatcher knows which browser captured the image. Never infer
    // this from reply fields, or issue a Your Chrome handle without proof.
    let website = match plane {
        ReplyPlane::PersonBrowser => {
            let Some(proof) = current_page_proof() else {
                return;
            };
            Some(Arc::new(proof))
        }
        ReplyPlane::DesktopApp | ReplyPlane::OwnBrowser => None,
        ReplyPlane::OwnBrowserReplay => return,
    };
    let capture = Capture {
        website,
        scope: ScopeKey::from_stamp(scope),
        agent_id: scope.attributes.agent_id.clone(),
        borrowed_head,
        conversation_key: facts.identity.conversation_key.clone(),
        now_ms: crate::wall_clock_ms(),
    };
    if let Some(handle) = planes.image_handles.mint(reply, &capture) {
        #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
        if let Some(image_id) = reply["image"]["image_id"].as_str() {
            crate::computer_capability::picture_slot::record_picture_mint(Some((
                image_id, &handle,
            )));
        }
        reply["image_handle"] = json!(handle);
    }
}

/// Mint through the production path for wire fixtures. Reuse the bind's stamp
/// when it names the capture scope, so a fixture cannot lose the real epoch.
#[cfg(any(test, module_fixtures))]
pub fn mint_image_handle_for_test(
    planes: &crate::Planes,
    facts: &crate::AcceptedBindFacts,
    scope_ref: &str,
    mut reply: Value,
) -> Value {
    let fixture_facts;
    let facts = if facts
        .scope
        .as_ref()
        .is_some_and(|stamp| stamp.scope_ref == scope_ref)
    {
        facts
    } else {
        fixture_facts = facts.clone().with_scope(Some(
            subc_protocol::scope::ScopeStamp::new(
                subc_protocol::Principal::Reserved {
                    module_id: "prefrontal".to_owned(),
                },
                scope_ref,
                1,
                subc_protocol::scope::ScopeKind::Head,
            )
            .with_owner_authorized(true),
        ));
        &fixture_facts
    };
    mint_reply(planes, facts, ReplyPlane::OwnBrowser, &mut reply);
    reply
}

#[derive(Default)]
struct Handles {
    entries: HashMap<String, Entry>,
    /// Handles in capture order, oldest first.
    order: VecDeque<String>,
    /// Handles held per scope.
    per_scope: HashMap<ScopeKey, usize>,
    /// Screenshot bytes held by every handle together.
    bytes: usize,
}

impl Handles {
    fn remove(&mut self, handle: &str) -> Option<Entry> {
        let entry = self.entries.remove(handle)?;
        if let Some(index) = self.order.iter().position(|held| held == handle) {
            self.order.remove(index);
        }
        let held = self.per_scope.get_mut(&entry.scope)?;
        *held = held.saturating_sub(1);
        if *held == 0 {
            self.per_scope.remove(&entry.scope);
        }
        self.bytes = self.bytes.saturating_sub(entry.bytes.len());
        Some(entry)
    }

    fn expire(&mut self, now_ms: u64) {
        let expired: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.expires_ms <= now_ms)
            .map(|(handle, _)| handle.clone())
            .collect();
        for handle in expired {
            self.remove(&handle);
        }
    }

    /// Drops every handle of `conversation`, oldest first.
    fn end_conversation(&mut self, conversation: &str) {
        let ending: Vec<String> = self
            .order
            .iter()
            .filter(|handle| {
                self.entries
                    .get(*handle)
                    .is_some_and(|entry| entry.conversation_key == conversation)
            })
            .cloned()
            .collect();
        for handle in ending {
            self.remove(&handle);
        }
    }

    fn insert(&mut self, handle: String, entry: Entry) {
        let scope = entry.scope.clone();
        self.bytes += entry.bytes.len();
        *self.per_scope.entry(scope.clone()).or_default() += 1;
        self.order.push_back(handle.clone());
        self.entries.insert(handle, entry);
        // Oldest first, so a scope keeps its most recent screenshots.
        while self
            .per_scope
            .get(&scope)
            .is_some_and(|held| *held > PER_SCOPE_LIMIT)
        {
            let oldest = self.oldest_of(&scope);
            match oldest {
                Some(oldest) => {
                    self.remove(&oldest);
                }
                None => break,
            }
        }
        while self.bytes > TOTAL_BYTES_LIMIT {
            let oldest = self.order.front().cloned();
            match oldest {
                Some(oldest) => {
                    self.remove(&oldest);
                }
                None => break,
            }
        }
    }

    fn oldest_of(&self, scope: &ScopeKey) -> Option<String> {
        self.order
            .iter()
            .find(|handle| {
                self.entries
                    .get(*handle)
                    .is_some_and(|entry| &entry.scope == scope)
            })
            .cloned()
    }
}

/// What a reply's image field may carry a handle for.
struct Image<'a> {
    mime: &'static str,
    data_b64: &'a str,
}

/// The image field of a screenshot reply, when it carries usable bytes.
///
/// The two fields differ by capture path: a computer read_state puts its JPEG
/// under `reply.image`, and both browser planes put a WebP, PNG or JPEG in a
/// nested `image` object. A missing, non-string or empty field, or a mime this
/// module never produces, mints no handle rather than one that could not resolve.
fn reply_image(reply: &Value) -> Option<Image<'_>> {
    let image = reply.get("image")?.as_object()?;
    let mime = image.get("mime")?.as_str()?;
    let mime = MIME_TYPES.iter().find(|known| **known == mime)?;
    let data_b64 = image
        .get("data_b64")?
        .as_str()
        .filter(|data| !data.is_empty())?;
    Some(Image { mime, data_b64 })
}

/// The in-memory handle store. One per module process, built by `Planes`.
///
/// Public so the wire fixtures under `tests/` can look at what the store holds
/// and resolve against it; production reaches it through `Planes`.
#[derive(Default)]
pub struct ImageHandles {
    state: Mutex<Handles>,
}

impl ImageHandles {
    /// Puts the bytes a reply is about to carry under a fresh handle, and
    /// returns that handle, or `None` when this reply mints none: no image,
    /// no scope stamp on the capturing route, or a reply the handle cannot
    /// describe.
    pub(crate) fn mint(&self, reply: &Value, capture: &Capture) -> Option<String> {
        let image = reply_image(reply)?;
        let decoded = cerebellum_core::serde_base64::decode(image.data_b64).ok()?;
        // A resolve has to fit one reply frame, and it carries these exact
        // bytes: an image over the limit gets no handle rather than a smaller
        // copy of itself, because a handle must resolve to what was returned.
        if decoded.is_empty() || decoded.len() > IMAGE_HANDLE_MAX_BYTES {
            return None;
        }
        let sha256 = Sha256::digest(&decoded)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let handle = new_handle();
        let entry = Entry {
            website: capture.website.clone(),
            bytes: Zeroizing::new(decoded),
            mime: image.mime,
            sha256,
            scope: capture.scope.clone(),
            agent_id: capture.agent_id.clone(),
            borrowed_head: capture.borrowed_head.clone(),
            conversation_key: capture.conversation_key.clone(),
            expires_ms: capture.now_ms.saturating_add(LIFETIME.as_millis() as u64),
        };
        self.lock().insert(handle.clone(), entry);
        // A codemode run's result carries no image bytes, so its screenshot
        // handle is the only copy of them; any other reply still has its own.
        Some(handle)
    }

    /// Compare the stored identities first, without releasing any bytes. A
    /// run may name a head capture, never the reverse. Only the supervisor
    /// can confirm that this really is the run's head.
    pub(crate) async fn resolve_live(
        &self,
        handle: &str,
        request: &Requested,
        scopes: &ScopeRevocation,
        deadline: Option<tokio::time::Instant>,
    ) -> Option<LiveImage> {
        let (source, head, website) =
            self.read_entry(handle, crate::wall_clock_ms(), |entry| {
                let own = request.scope.is_exactly(&entry.scope);
                let in_scope = match &entry.borrowed_head {
                    Some(held) => {
                        own && request.parent.as_ref().is_some_and(|p| p.is_exactly(held))
                    }
                    None => {
                        own || request
                            .parent
                            .as_ref()
                            .is_some_and(|p| p.is_exactly(&entry.scope))
                    }
                };
                in_scope.then(|| {
                    (
                        entry.scope.clone(),
                        entry.borrowed_head.clone(),
                        entry.website.clone(),
                    )
                })
            })??;
        let verified = request.verify(scopes, deadline).await.ok()?;
        // The permission can end during the supervisor round trip. Check it
        // afterwards, outside both the session and image locks.
        if website.as_ref().is_some_and(|proof| !proof.is_live()) {
            return None;
        }
        verified
            .read(|| {
                self.read_entry(handle, crate::wall_clock_ms(), |entry| {
                    // Exact owner spelling: `ScopeKey`'s own equality reads the
                    // retired `prefrontal-core` as `prefrontal`.
                    let same_head = match (&entry.borrowed_head, &head) {
                        (Some(held), Some(described)) => held.is_exactly(described),
                        (None, None) => true,
                        _ => false,
                    };
                    let same_permission = match (&entry.website, &website) {
                        (Some(current), Some(checked)) => Arc::ptr_eq(current, checked),
                        (None, None) => true,
                        _ => false,
                    };
                    // A global automation has no Fonso. It can fetch only its
                    // own capture, and only while it still has no Fonso. The
                    // verifier requires a shared nonempty ID for parent access.
                    (entry.scope.is_exactly(&source)
                        && same_head
                        && same_permission
                        && entry.agent_id.as_deref() == verified.agent_id()
                        && verified.agent_id() != Some(""))
                    .then(|| resolved(entry))
                })
                .flatten()
            })
            .flatten()
            .map(|resolved| LiveImage {
                resolved,
                website,
                agent_id: verified.agent_id().map(str::to_owned),
            })
    }

    /// Inspect retained fixture bytes without claiming live daemon authority.
    #[doc(hidden)]
    #[cfg(any(test, module_fixtures))]
    pub fn resolve_for_test(&self, handle: &str, refs: &[&str], now_ms: u64) -> Option<Resolved> {
        self.read_entry(handle, now_ms, |entry| {
            refs.contains(&entry.scope.scope_ref.as_str())
                .then(|| resolved(entry))
        })?
    }

    fn read_entry<T>(
        &self,
        handle: &str,
        now_ms: u64,
        read: impl FnOnce(&Entry) -> T,
    ) -> Option<T> {
        if !is_handle(handle) {
            return None;
        }
        let mut state = self.lock();
        state.expire(now_ms);
        state.entries.get(handle).map(read)
    }

    /// Drops every handle captured under `conversation`. Called when the
    /// conversation's last route closes.
    pub(crate) fn end_conversation(&self, conversation: &str) {
        self.lock().end_conversation(conversation);
    }

    pub(crate) fn holds_for_any(&self, conversations: &BTreeSet<String>, now_ms: u64) -> bool {
        if conversations.is_empty() {
            return false;
        }
        let mut state = self.lock();
        state.expire(now_ms);
        state
            .entries
            .values()
            .any(|entry| conversations.contains(&entry.conversation_key))
    }

    /// How many handles the store holds.
    pub fn held(&self) -> usize {
        self.lock().entries.len()
    }

    fn lock(&self) -> MutexGuard<'_, Handles> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn resolved(entry: &Entry) -> Resolved {
    Resolved {
        body: binary_body(entry.mime, &entry.sha256, &entry.bytes),
        binary: true,
    }
}

#[cfg(test)]
mod tests;
