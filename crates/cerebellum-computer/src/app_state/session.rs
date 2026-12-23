//! Element ids that stay attached to the same element across reads, and the
//! diff between one read and the next.
//!
//! A session is one conversation reading one process generation of one
//! application. Its map pairs each retained element with a small number;
//! a later read finds the same element again by token equality, never by
//! position or title, so the id keeps naming it while it lives.
//!
//! An id is a two-letter run tag followed by a number, such as `kq389`: short,
//! because a caller reads and types hundreds of them. Every session draws its
//! numbers from one counter, so a number names one element of one application
//! of one conversation, and an action given only the id knows which
//! application it is about. A number is issued once and never again: a new
//! process generation is a new session whose numbers continue the count, so
//! nothing it numbers can answer to an old id, and two conversations never
//! hold the same number.
//!
//! The counter restarts with the module process, so a number alone could, after
//! a restart and one new read, name a different element than the one it named
//! before: a caller pressing what it took for Send would press whatever the new
//! read numbered the same. The run tag prevents that. It is drawn at random
//! when the store is created, and an id carrying any other tag is refused as
//! being from before a restart, whatever its number. Two letters give 576
//! tags, so a restart draws its predecessor's tag once in 576 times; even
//! then an old id resolves only if the new run has issued its number.
//!
//! The map belongs to a conversation. Two conversations reading the same
//! application get separate sessions with disjoint ids, so neither can act on
//! or move the diff baseline of the other, and a conversation's sessions end
//! when it does.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::Mutex;

use super::image::ImageMapping;
use super::person::SeenMarks;
use super::render::{self, describe, is_session_ending_item, ObservedNode};
use super::source::{ElementHandle, RawAppState, RawElement};
use crate::platform::ProcessGrant;

mod bar_menus;
mod menu_press;
#[cfg(feature = "desk-probe")]
pub use menu_press::BesideDifference;
pub use menu_press::{menu_item_line, MenuPress, MenuPressRead};

/// The most elements one session numbers. Past it, new elements go
/// unnumbered and the reply says so; a live element is never evicted to make
/// room, so nothing the agent can see turns stale because the map filled.
///
/// Twice the read bound, so one complete read always fits and a view change
/// still finds room while the previous view's ids wait out their eviction.
/// Discord's tree measured about 2,260 elements, and at a cap below that its
/// last-read elements (the direct-message list among them) had no ids and
/// could not be pressed.
pub const MAX_SESSION_ELEMENTS: usize = 2 * super::source::READ_BOUND_ELEMENTS;

/// How many consecutive complete reads an element may be missing from before
/// its id is retired. More than one, so an element that flickers out for a
/// single read (a menu rebuilding, a list re-rendering) keeps its id.
pub const EVICT_AFTER_ABSENT_READS: u8 = 3;

/// The most images remembered per conversation for point mapping. An image
/// is only useful until the agent reads again, so a handful is plenty.
const MAX_IMAGES_PER_CONVERSATION: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct SessionKey {
    conversation_key: String,
    bundle_identity: String,
    pid: u32,
    process_generation: String,
}

impl SessionKey {
    fn new(conversation_key: &str, target: &ProcessGrant) -> Self {
        Self {
            conversation_key: conversation_key.to_string(),
            bundle_identity: target.bundle_identity.clone(),
            pid: target.pid,
            process_generation: target.process_generation_evidence.clone(),
        }
    }

    fn same_application(&self, other: &Self) -> bool {
        self.conversation_key == other.conversation_key
            && self.bundle_identity == other.bundle_identity
    }
}

#[derive(Debug)]
struct Entry {
    number: u64,
    handle: ElementHandle,
    signature: String,
    #[cfg(target_os = "linux")]
    atspi_text_digest: Option<[u8; 32]>,
    /// Whether the element was seen by the last read that could tell,
    /// which is what a diff compares against and what `resolve` requires.
    in_baseline: bool,
    absent_reads: u8,
    /// A session-ending menu item, or something beneath one: numbered so a
    /// press on it can be recognised and refused, never shown.
    refusing: bool,
    /// Menu ancestors let a deliberately collapsed menu preserve the identities
    /// of its unread descendants without claiming they disappeared.
    menu_ancestors: Vec<u64>,
    /// Keep the parent menu context so a scoped read still hides Apple-menu
    /// commands and knows when a selected menu is open.
    in_apple_menu: bool,
    is_apple_menu: bool,
    selected_menu: bool,
    /// The outermost menu, or menu title, that holds this element.
    menu_top: Option<u64>,
    /// What the element says apart from its menu being open (see
    /// [`menu_item_line`]); `None` outside a menu and a menu bar.
    menu_line: Option<String>,
    /// Where the element is in a menu bar; `None` for everything outside one.
    bar_place: Option<BarPlace>,
    /// The last read that saw the element showed its menu open.
    open_menu: bool,
    /// A press on an item of this element's menu closed the menu, perhaps
    /// after the baseline read. The next read then says how the closed menu
    /// looks, which is no change, unless it shows the menu open again.
    menu_closed: bool,
}

/// An element of a menu bar, the bar itself included.
#[derive(Debug, Clone, Copy)]
struct BarPlace {
    /// The element directly above it; `None` for the bar.
    above: Option<u64>,
}

impl Entry {
    fn is_menu_bar(&self) -> bool {
        self.bar_place.is_some_and(|place| place.above.is_none())
    }

    /// Whether this element's line in a new read is a change.
    fn differs_from(&self, element: &RawElement, signature: &str) -> bool {
        if self.menu_closed {
            menu_press::shows_open_menu(element)
        } else {
            self.signature != signature
        }
    }
}

#[derive(Debug)]
struct Session {
    entries: BTreeMap<u64, Entry>,
    by_hash: HashMap<u64, Vec<u64>>,
    /// Whether any read has set a baseline yet. A diff with none reports
    /// nothing rather than reporting everything as added.
    has_baseline: bool,
    /// The focused element and window the conversation was last shown, by a
    /// read or an action reply's diff, and when. An action compares them
    /// with the application now to learn whether the person used it since.
    seen: Option<SeenMarks>,
    latest: Option<SessionRead>,
    /// The elements of every menu that held a pressed item since the last
    /// [`AppStateSessions::latest_before_batch`].
    pressed_menus: HashSet<u64>,
    /// The menu bar as it was at that time.
    batch_menus: bar_menus::BarMenus,
    /// A pressed menu item has said something else since that time.
    pressed_item_changed: bool,
}

impl Session {
    fn find(&self, handle: &ElementHandle) -> Option<u64> {
        self.by_hash
            .get(&handle.identity_hash())?
            .iter()
            .copied()
            .find(|number| {
                self.entries
                    .get(number)
                    .is_some_and(|entry| entry.handle.same_element(handle.as_ref()))
            })
    }

    /// Number a new element with the conversation's next number, or `None`
    /// when the session is at its cap.
    fn insert(
        &mut self,
        next_number: &mut u64,
        handle: ElementHandle,
        signature: String,
        refusing: bool,
    ) -> Option<u64> {
        if self.entries.len() >= MAX_SESSION_ELEMENTS {
            return None;
        }
        *next_number += 1;
        let number = *next_number;
        self.by_hash
            .entry(handle.identity_hash())
            .or_default()
            .push(number);
        self.entries.insert(
            number,
            Entry {
                number,
                handle,
                signature,
                #[cfg(target_os = "linux")]
                atspi_text_digest: None,
                in_baseline: false,
                absent_reads: 0,
                refusing,
                menu_ancestors: Vec::new(),
                in_apple_menu: false,
                is_apple_menu: false,
                selected_menu: false,
                menu_top: None,
                menu_line: None,
                bar_place: None,
                open_menu: false,
                menu_closed: false,
            },
        );
        Some(number)
    }

    fn evict(&mut self, number: u64) {
        if let Some(entry) = self.entries.remove(&number) {
            let hash = entry.handle.identity_hash();
            if let Some(numbers) = self.by_hash.get_mut(&hash) {
                numbers.retain(|candidate| *candidate != entry.number);
                if numbers.is_empty() {
                    self.by_hash.remove(&hash);
                }
            }
        }
    }
}

/// What changed between the session's baseline and a new read. Only elements
/// a reply may show appear here: session-ending menu items never do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StateDiff {
    pub changed: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// One read, numbered by its session.
#[derive(Debug, Clone)]
pub struct SessionRead {
    pub roots: Vec<ObservedNode>,
    pub focused_element_id: Option<String>,
    pub unreadable_subtrees: usize,
    pub diff: StateDiff,
    pub replacement: bool,
    pub complete: bool,
}

impl SessionRead {
    /// Compare element lines by identity, independent of their parents, and
    /// without the elements in `except`.
    fn compared_with(mut self, before: &Self, except: &HashSet<String>) -> Self {
        let lines = |roots| {
            let mut lines = element_lines(roots);
            lines.retain(|id, _| !except.contains(id));
            lines
        };
        let old = lines(&before.roots);
        let new = lines(&self.roots);
        self.diff = StateDiff::default();
        for (id, signature) in &new {
            match old.get(id) {
                None => self.diff.added.push(id.clone()),
                Some(previous) if previous != signature => self.diff.changed.push(id.clone()),
                _ => {}
            }
        }
        if self.complete {
            self.diff.removed = old
                .keys()
                .filter(|id| !new.contains_key(*id))
                .cloned()
                .collect();
        }
        self.replacement = mostly_replaced(&before.roots, &self.roots, &self.diff);
        self
    }
}

fn element_lines(roots: &[ObservedNode]) -> BTreeMap<String, String> {
    let mut lines = BTreeMap::new();
    let mut stack: Vec<_> = roots.iter().collect();
    while let Some(node) = stack.pop() {
        if node.hazard {
            continue;
        }
        if let Some(id) = &node.element_id {
            let signature = if matches!(
                node.description.role.as_deref(),
                Some("AXMenu" | "AXMenuBarItem")
            ) {
                format!(
                    "{}\0{}\0{}",
                    node.description.signature(),
                    node.menu_open,
                    node.menu_child_count
                )
            } else {
                node.description.signature()
            };
            lines.insert(id.clone(), signature);
        }
        if node.menu_open
            || !matches!(
                node.description.role.as_deref(),
                Some("AXMenu" | "AXMenuBarItem")
            )
        {
            stack.extend(&node.children);
        }
    }
    lines
}

fn content_ids(roots: &[ObservedNode]) -> HashSet<&str> {
    let mut ids = HashSet::new();
    let mut stack: Vec<_> = roots.iter().collect();
    while let Some(node) = stack.pop() {
        let role = node.description.role.as_deref().unwrap_or("");
        if node.hazard
            || matches!(role, "AXMenuBar" | "AXMenu" | "AXMenuBarItem")
            || super::render::is_sidebar(node)
        {
            continue;
        }
        if let Some(id) = node.element_id.as_deref() {
            ids.insert(id);
        }
        stack.extend(&node.children);
    }
    ids
}

fn mostly_replaced(before: &[ObservedNode], after: &[ObservedNode], diff: &StateDiff) -> bool {
    let old = content_ids(before);
    let new = content_ids(after);
    let affected: HashSet<_> = diff
        .added
        .iter()
        .chain(&diff.changed)
        .chain(&diff.removed)
        .map(String::as_str)
        .filter(|id| old.contains(id) || new.contains(id))
        .collect();
    let population = old.union(&new).count();
    population > 0 && affected.len() * 2 > population
}

/// Where an element id leads.
#[derive(Debug, Clone)]
pub enum ElementResolution {
    /// A live element of this conversation's session, with the application
    /// whose grant an action on it must hold.
    Live {
        handle: ElementHandle,
        bundle_identity: String,
        pid: u32,
        process_generation: String,
    },
    /// A session-ending menu item: never pressable.
    Refusing,
    /// Unknown, evicted, gone from the last complete read, from a process
    /// generation that has ended, or issued to another conversation. The
    /// remedy for all of them is the same: read the state again.
    Stale,
    /// Issued by an earlier run of the module: its run tag is not this run's.
    /// Its number may well exist now, naming some other element, so it is
    /// refused before the number is looked at.
    PreviousRun,
}

/// The possible results of giving a session id to an element found by a hit
/// test rather than by a read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Adoption {
    /// The element's id in the session.
    Numbered(String),
    /// A session-ending menu item the session already knows: never pressable.
    Refusing,
    /// The session is at its element cap; the element goes unnumbered.
    Full,
    /// The conversation has not read this process generation.
    NoSession,
}

/// An image the conversation was given, and how its pixels map to the screen.
#[derive(Debug, Clone, PartialEq)]
pub struct RegisteredImage {
    pub bundle_identity: String,
    pub pid: u32,
    pub process_generation: String,
    pub width_px: u32,
    pub height_px: u32,
    pub mapping: ImageMapping,
}

/// An image held for a conversation, with the window it was captured from.
#[derive(Debug)]
struct HeldImage {
    conversation_key: String,
    image: RegisteredImage,
    /// The window-server number of the captured window. `None` for an image
    /// registered without one, which no coordinate action may act on: its
    /// pixels cannot be tied to the window they show.
    window_number: Option<u32>,
    window_frame: Option<[f64; 4]>,
}

#[derive(Debug, Default)]
struct StoreState {
    next_image: u64,
    sessions: BTreeMap<SessionKey, Session>,
    /// The last element number issued, by any session.
    last_number: u64,
    /// Which session issued each live number.
    owners: HashMap<u64, SessionKey>,
    images: HashMap<String, HeldImage>,
}

impl StoreState {
    /// Drop a session and forget which numbers it issued.
    fn remove_session(&mut self, key: &SessionKey) {
        if let Some(session) = self.sessions.remove(key) {
            for number in session.entries.keys() {
                self.owners.remove(number);
            }
        }
    }
}

/// Every conversation's element sessions, for the life of the module.
#[derive(Debug)]
pub struct AppStateSessions {
    /// Distinguishes this module process's image ids from a previous one's.
    /// Image numbers restart with the process, and without this an image id
    /// handed out before a restart would name whatever image a new read
    /// numbered the same.
    salt: String,
    /// The two letters every element id of this run starts with. See the
    /// module documentation for why ids carry it.
    run_tag: String,
    state: Mutex<StoreState>,
}

/// The letters a run tag is drawn from: the lowercase alphabet without `l`
/// and `o`, which a reader confuses with the digits `1` and `0` that follow.
const RUN_TAG_ALPHABET: &[u8; 24] = b"abcdefghijkmnpqrstuvwxyz";

/// A fresh two-letter run tag.
fn random_run_tag() -> String {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default(),
    );
    hasher.write_u32(std::process::id());
    let value = hasher.finish() as usize;
    let letters = RUN_TAG_ALPHABET.len();
    [value % letters, (value / letters) % letters]
        .iter()
        .map(|index| RUN_TAG_ALPHABET[*index] as char)
        .collect()
}

/// Whether text has the shape of a run tag: two letters of the alphabet.
fn is_run_tag(text: &str) -> bool {
    text.len() == 2 && text.bytes().all(|byte| RUN_TAG_ALPHABET.contains(&byte))
}

impl Default for AppStateSessions {
    fn default() -> Self {
        Self::new()
    }
}

fn process_salt() -> String {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default(),
    );
    hasher.write_u32(std::process::id());
    let mut value = hasher.finish();
    let alphabet = b"abcdefghijklmnopqrstuvwxyz";
    let mut salt = String::new();
    for _ in 0..4 {
        salt.push(alphabet[(value % 26) as usize] as char);
        value /= 26;
    }
    salt
}

impl AppStateSessions {
    pub fn new() -> Self {
        Self::with_run_tag(&random_run_tag())
    }

    /// A store whose ids carry the given run tag rather than a random one, so
    /// tests can pin exact ids. Panics on a tag that is not two letters of the
    /// tag alphabet, since ids carrying it could never be parsed back.
    pub fn with_run_tag(run_tag: &str) -> Self {
        assert!(is_run_tag(run_tag), "{run_tag:?} is not a run tag");
        Self {
            salt: process_salt(),
            run_tag: run_tag.to_string(),
            state: Mutex::new(StoreState::default()),
        }
    }

    /// The run tag this store's element ids start with.
    pub fn run_tag(&self) -> &str {
        &self.run_tag
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StoreState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Number a read, compare it with the session's baseline, and make it the
    /// new baseline.
    ///
    /// A process generation other than the one the conversation last read is
    /// a new session: its elements are new objects, and carrying ids across
    /// would point them at whatever the new process put in the same place.
    pub fn observe(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
        read: &RawAppState,
    ) -> SessionRead {
        self.observe_with_context(conversation_key, target, read, None)
    }

    fn observe_with_context(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
        read: &RawAppState,
        root_context: Option<&ZoomRootContext>,
    ) -> SessionRead {
        let key = SessionKey::new(conversation_key, target);
        let mut guard = self.lock();
        let state = &mut *guard;
        let replaced: Vec<SessionKey> = state
            .sessions
            .keys()
            .filter(|existing| existing.same_application(&key) && **existing != key)
            .cloned()
            .collect();
        for old in replaced {
            state.remove_session(&old);
        }
        state
            .sessions
            .entry(key.clone())
            .or_insert_with(|| Session {
                entries: BTreeMap::new(),
                by_hash: HashMap::new(),
                has_baseline: false,
                seen: None,
                latest: None,
                pressed_menus: HashSet::new(),
                batch_menus: bar_menus::BarMenus::default(),
                pressed_item_changed: false,
            });
        let session = state
            .sessions
            .get_mut(&key)
            .expect("the session was just ensured");
        let next_number = &mut state.last_number;
        let first_new = *next_number + 1;

        let mut walk = Walk {
            tag: &self.run_tag,
            session,
            next_number,
            seen: HashSet::new(),
            diff: StateDiff::default(),
            closed_menus: HashSet::new(),
        };
        let roots: Vec<ObservedNode> = read
            .roots
            .iter()
            .enumerate()
            .map(|(index, root)| {
                if let Some(context) = root_context.filter(|_| read.roots.len() == 1) {
                    walk.node(
                        root,
                        context.is_apple_menu.then_some("AXMenuBar"),
                        0,
                        false,
                        context.in_apple_menu,
                        MenuContext {
                            selected: context.selected_menu,
                            ancestors: &context.menu_ancestors,
                            top: context.menu_top,
                            bar: context.bar_place.and_then(|place| place.above),
                        },
                    )
                } else {
                    walk.node(root, None, index, false, false, MenuContext::default())
                }
            })
            .collect();
        let Walk {
            tag: _,
            session,
            next_number,
            seen,
            mut diff,
            closed_menus,
        } = walk;
        let last_new = *next_number;

        let complete = read.is_complete();
        let had_baseline = session.has_baseline;
        let mut evicted = Vec::new();
        for entry in session.entries.values_mut() {
            if seen.contains(&entry.number) {
                entry.in_baseline = true;
                entry.absent_reads = 0;
            } else if complete
                && !entry
                    .menu_ancestors
                    .iter()
                    .any(|menu| closed_menus.contains(menu))
            {
                // Only a read that visited everything can say an element is
                // gone. A read that left a subtree unopened may simply not
                // have reached it, so it neither removes nor ages anything.
                if entry.in_baseline && !entry.refusing && !entry.menu_closed && had_baseline {
                    diff.removed
                        .push(session_element_id(&self.run_tag, entry.number));
                }
                entry.in_baseline = false;
                entry.menu_closed = false;
                entry.absent_reads = entry.absent_reads.saturating_add(1);
                if entry.absent_reads >= EVICT_AFTER_ABSENT_READS {
                    evicted.push(entry.number);
                }
            }
        }
        for number in &evicted {
            session.evict(*number);
        }
        if !had_baseline {
            diff = StateDiff::default();
        }
        session.has_baseline = true;
        let focused_number = read
            .focused
            .as_ref()
            .and_then(|handle| session.find(handle))
            .filter(|number| {
                seen.contains(number)
                    && session
                        .entries
                        .get(number)
                        .is_some_and(|entry| !entry.refusing)
            });
        let issued: Vec<u64> = (first_new..=last_new)
            .filter(|number| session.entries.contains_key(number))
            .collect();
        for number in issued {
            state.owners.insert(number, key.clone());
        }
        for number in evicted {
            state.owners.remove(&number);
        }

        let focused_element_id =
            focused_number.map(|number| session_element_id(&self.run_tag, number));
        #[cfg(all(windows, feature = "desk-probe", debug_assertions))]
        cerebellum_windows::desk_note!(
            "uia.focus.session",
            "handle_present={} numbered_in_observed_tree={} focused_id={focused_element_id:?} unreadable_subtrees={}",
            read.focused.is_some(), focused_element_id.is_some(), read.unreadable_subtrees
        );

        let mut observed = SessionRead {
            roots,
            focused_element_id,
            unreadable_subtrees: read.unreadable_subtrees,
            diff,
            replacement: false,
            complete: read.is_complete(),
        };
        let session = state.sessions.get_mut(&key).expect("live session");
        if let Some(before) = &session.latest {
            observed.replacement = mostly_replaced(&before.roots, &observed.roots, &observed.diff);
        }
        session.latest = Some(observed.clone());
        observed
    }

    /// Observe only a zoom target's subtree without aging elements outside it.
    pub fn observe_zoomed_subtree(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
        element_id: &str,
        read: &RawAppState,
    ) -> SessionRead {
        let key = SessionKey::new(conversation_key, target);
        let context = {
            let state = self.lock();
            let entry = parse_element_id(element_id)
                .and_then(|(_, number)| state.sessions.get(&key)?.entries.get(&number));
            entry.map_or_else(ZoomRootContext::default, |entry| ZoomRootContext {
                in_apple_menu: entry.in_apple_menu,
                is_apple_menu: entry.is_apple_menu,
                selected_menu: entry.selected_menu,
                menu_ancestors: entry.menu_ancestors.clone(),
                menu_top: entry.menu_top,
                bar_place: entry.bar_place,
            })
        };
        let before = self.latest(conversation_key, target);
        if read.roots.is_empty() {
            return SessionRead {
                roots: Vec::new(),
                focused_element_id: None,
                unreadable_subtrees: read.unreadable_subtrees,
                diff: StateDiff::default(),
                replacement: false,
                complete: read.is_complete(),
            };
        };

        // A scoped read has not inspected the elements outside its target. Keep
        // their IDs live while the ordinary numbering walk observes this subtree.
        let mut partial = read.clone();
        partial.limits_hit.time = true;
        let mut observed =
            self.observe_with_context(conversation_key, target, &partial, Some(&context));
        let target_node = observed
            .roots
            .first()
            .cloned()
            .expect("a scoped read has one root");
        let mut roots = before
            .as_ref()
            .map(|previous| previous.roots.clone())
            .unwrap_or_default();
        if !replace_observed_node(&mut roots, element_id, &target_node) {
            roots.push(target_node);
        }
        observed.roots = roots.clone();
        observed.focused_element_id = None;
        observed.complete = read.is_complete();
        observed.replacement = before.as_ref().is_some_and(|previous| {
            mostly_replaced(&previous.roots, &observed.roots, &observed.diff)
        });

        let mut latest = observed.clone();
        latest.focused_element_id = before
            .as_ref()
            .and_then(|previous| previous.focused_element_id.clone());
        latest.unreadable_subtrees = before
            .as_ref()
            .map_or(read.unreadable_subtrees, |previous| {
                previous.unreadable_subtrees
            });
        latest.complete = false;
        if let Some(session) = self.lock().sessions.get_mut(&key) {
            session.latest = Some(latest);
        }
        observed
    }

    pub fn latest(&self, conversation_key: &str, target: &ProcessGrant) -> Option<SessionRead> {
        self.lock()
            .sessions
            .get(&SessionKey::new(conversation_key, target))?
            .latest
            .clone()
    }

    /// A content zoom must not pay for unrelated closed menu trees.
    pub fn zoom_expands_menus(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
        zoom: Option<&str>,
    ) -> bool {
        let Some(zoom) = zoom else {
            return false;
        };
        if zoom
            .trim()
            .eq_ignore_ascii_case(super::render::MENU_BAR_ZOOM)
        {
            return true;
        }
        let Some(read) = self.latest(conversation_key, target) else {
            return false;
        };
        let mut stack: Vec<_> = read.roots.iter().collect();
        while let Some(node) = stack.pop() {
            if node.element_id.as_deref() == Some(zoom.trim()) {
                return matches!(
                    node.description.role.as_deref(),
                    Some("AXMenuBar" | "AXMenuBarItem" | "AXMenu")
                );
            }
            stack.extend(&node.children);
        }
        false
    }

    /// Give an element found some other way than by a read -- a hit test --
    /// an id in the conversation's session for its process, so it can be
    /// named in the diff that follows an action on it.
    ///
    /// An element the session already numbered keeps its id. A new one is
    /// numbered but not yet part of the baseline, so the next read reports it
    /// as added if it is visible.
    pub fn adopt(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
        handle: &ElementHandle,
    ) -> Adoption {
        let key = SessionKey::new(conversation_key, target);
        let mut guard = self.lock();
        let state = &mut *guard;
        let Some(session) = state.sessions.get_mut(&key) else {
            return Adoption::NoSession;
        };
        if let Some(number) = session.find(handle) {
            return if session
                .entries
                .get(&number)
                .is_some_and(|entry| entry.refusing)
            {
                Adoption::Refusing
            } else {
                Adoption::Numbered(session_element_id(&self.run_tag, number))
            };
        }
        match session.insert(&mut state.last_number, handle.clone(), String::new(), false) {
            Some(number) => {
                state.owners.insert(number, key);
                Adoption::Numbered(session_element_id(&self.run_tag, number))
            }
            None => Adoption::Full,
        }
    }

    /// Whether a read differs from the conversation's baseline for this
    /// process, without moving the baseline. Used to wait for an action's
    /// effect to show before the diff is taken; a session with no baseline
    /// counts as changed, since there is nothing to wait against.
    pub fn differs_from_baseline(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
        read: &RawAppState,
    ) -> bool {
        let key = SessionKey::new(conversation_key, target);
        let state = self.lock();
        let Some(session) = state.sessions.get(&key) else {
            return true;
        };
        if !session.has_baseline {
            return true;
        }
        let mut seen = HashSet::new();
        let mut closed_menus = HashSet::new();
        let mut stack: Vec<&RawElement> = read.roots.iter().collect();
        while let Some(element) = stack.pop() {
            stack.extend(element.children.iter());
            match session.find(&element.handle) {
                Some(number) => {
                    if element.closed_menu_children > 0 {
                        closed_menus.insert(number);
                    }
                    let entry = &session.entries[&number];
                    if !entry.in_baseline
                        || entry.differs_from(element, &element_signature(element))
                    {
                        return true;
                    }
                    seen.insert(number);
                }
                None => return true,
            }
        }
        read.is_complete()
            && session.entries.values().any(|entry| {
                entry.in_baseline
                    && !entry.menu_closed
                    && !seen.contains(&entry.number)
                    && !entry
                        .menu_ancestors
                        .iter()
                        .any(|menu| closed_menus.contains(menu))
            })
    }

    /// Record what the conversation was just shown of this process's focused
    /// element and window. Kept only while the session lives, so a new
    /// process generation starts with nothing remembered.
    pub fn remember_seen(&self, conversation_key: &str, target: &ProcessGrant, marks: SeenMarks) {
        let key = SessionKey::new(conversation_key, target);
        if let Some(session) = self.lock().sessions.get_mut(&key) {
            session.seen = Some(marks);
        }
    }

    /// What the conversation was last shown of this process's focused element
    /// and window, or `None` when it has not been shown this process.
    pub fn last_seen(&self, conversation_key: &str, target: &ProcessGrant) -> Option<SeenMarks> {
        let key = SessionKey::new(conversation_key, target);
        self.lock().sessions.get(&key)?.seen.clone()
    }

    /// Compare the full readable text, not the renderer's folded or clipped label.
    #[cfg(target_os = "linux")]
    pub fn atspi_text_digest(
        &self,
        conversation_key: &str,
        target: &ProcessGrant,
        handle: &ElementHandle,
    ) -> Option<[u8; 32]> {
        let state = self.lock();
        let session = state
            .sessions
            .get(&SessionKey::new(conversation_key, target))?;
        let entry = session.entries.get(&session.find(handle)?)?;
        entry
            .atspi_text_digest
            .filter(|_| entry.in_baseline && !entry.refusing)
    }

    /// The label of an element this conversation's reads keep out of their
    /// text because it is never pressed, so a refusal can name the command.
    pub fn refused_label(&self, conversation_key: &str, element_id: &str) -> Option<String> {
        fn find<'a>(nodes: &'a [ObservedNode], id: &str) -> Option<&'a ObservedNode> {
            nodes.iter().find_map(|node| {
                if node.element_id.as_deref() == Some(id) {
                    Some(node)
                } else {
                    find(&node.children, id)
                }
            })
        }
        let (_, number) = parse_element_id(element_id)?;
        let state = self.lock();
        let key = state
            .owners
            .get(&number)
            .filter(|key| key.conversation_key == conversation_key)?;
        let latest = state.sessions.get(key)?.latest.as_ref()?;
        let node = find(&latest.roots, element_id).filter(|node| node.hazard)?;
        Some(node.description.label.clone())
    }

    /// Where an element id leads, for the conversation holding it.
    pub fn resolve(&self, conversation_key: &str, element_id: &str) -> ElementResolution {
        let Some((tag, number)) = parse_element_id(element_id) else {
            return ElementResolution::Stale;
        };
        if tag != self.run_tag {
            return ElementResolution::PreviousRun;
        }
        let state = self.lock();
        let Some(key) = state.owners.get(&number) else {
            return ElementResolution::Stale;
        };
        if key.conversation_key != conversation_key {
            return ElementResolution::Stale;
        }
        let Some(session) = state.sessions.get(key) else {
            return ElementResolution::Stale;
        };
        match session.entries.get(&number) {
            Some(entry) if entry.refusing => ElementResolution::Refusing,
            Some(entry) if entry.in_baseline => ElementResolution::Live {
                handle: entry.handle.clone(),
                bundle_identity: key.bundle_identity.clone(),
                pid: key.pid,
                process_generation: key.process_generation.clone(),
            },
            _ => ElementResolution::Stale,
        }
    }

    /// Remember an image handed to a conversation, and name it, without the
    /// window it shows. Such an image can still be resolved, but a coordinate
    /// action refuses it, because nothing ties its pixels to a window.
    pub fn register_image(&self, conversation_key: &str, image: RegisteredImage) -> String {
        self.register(conversation_key, image, None, None)
    }

    /// Remember an image handed to a conversation together with the
    /// window-server number of the window it was captured from, and name it.
    pub fn register_window_image(
        &self,
        conversation_key: &str,
        image: RegisteredImage,
        window_number: u32,
    ) -> String {
        self.register(conversation_key, image, Some(window_number), None)
    }

    /// Remember the desktop frame the image's coordinate mapping used.
    pub fn register_framed_window_image(
        &self,
        conversation_key: &str,
        image: RegisteredImage,
        window_number: u32,
        window_frame: [f64; 4],
    ) -> String {
        self.register(
            conversation_key,
            image,
            Some(window_number),
            Some(window_frame),
        )
    }

    fn register(
        &self,
        conversation_key: &str,
        image: RegisteredImage,
        window_number: Option<u32>,
        window_frame: Option<[f64; 4]>,
    ) -> String {
        let mut state = self.lock();
        state.next_image += 1;
        let image_id = format!("i{}{}", self.salt, state.next_image);
        state.images.insert(
            image_id.clone(),
            HeldImage {
                conversation_key: conversation_key.to_string(),
                image,
                window_number,
                window_frame,
            },
        );
        let mut held: Vec<(u64, String)> = state
            .images
            .iter()
            .filter(|(_, held)| held.conversation_key == conversation_key)
            .filter_map(|(id, _)| {
                id.strip_prefix('i')
                    .and_then(|rest| rest.strip_prefix(self.salt.as_str()))
                    .and_then(|number| number.parse().ok())
                    .map(|number| (number, id.clone()))
            })
            .collect();
        if held.len() > MAX_IMAGES_PER_CONVERSATION {
            held.sort();
            let excess = held.len() - MAX_IMAGES_PER_CONVERSATION;
            for (_, id) in held.into_iter().take(excess) {
                state.images.remove(&id);
            }
        }
        image_id
    }

    /// An image this conversation was given, if it is still remembered.
    pub fn resolve_image(&self, conversation_key: &str, image_id: &str) -> Option<RegisteredImage> {
        let state = self.lock();
        let held = state.images.get(image_id)?;
        (held.conversation_key == conversation_key).then(|| held.image.clone())
    }

    /// The window-server number of the window an image this conversation
    /// holds was captured from; `None` when the image is unknown to this
    /// conversation or was registered without its window.
    pub fn image_window(&self, conversation_key: &str, image_id: &str) -> Option<u32> {
        let state = self.lock();
        let held = state.images.get(image_id)?;
        if held.conversation_key != conversation_key {
            return None;
        }
        held.window_number
    }

    /// Resolve the exact window number and, if retained, its frame in the image.
    pub fn image_window_geometry(
        &self,
        conversation_key: &str,
        image_id: &str,
    ) -> Option<(u32, Option<[f64; 4]>)> {
        let state = self.lock();
        let held = state.images.get(image_id)?;
        if held.conversation_key != conversation_key {
            return None;
        }
        Some((held.window_number?, held.window_frame))
    }

    /// Forget everything held for a conversation that has ended.
    pub fn end_conversation(&self, conversation_key: &str) {
        let mut state = self.lock();
        let ended: Vec<SessionKey> = state
            .sessions
            .keys()
            .filter(|key| key.conversation_key == conversation_key)
            .cloned()
            .collect();
        for key in ended {
            state.remove_session(&key);
        }
        // The element-number counter is shared by every conversation and is
        // not reset here, so a conversation that later starts under the same
        // key is numbered from where the counter stands and never resolves an
        // id issued before.
        state
            .images
            .retain(|_, held| held.conversation_key != conversation_key);
    }

    /// How many sessions are held, for tests of their lifetime.
    pub fn session_count(&self) -> usize {
        self.lock().sessions.len()
    }
}

fn session_element_id(run_tag: &str, number: u64) -> String {
    format!("{run_tag}{number}")
}

/// The run tag and number an element id carries: exactly two tag letters then
/// digits only, so `"kq389"` and nothing like `"kq+389"`, `"kq389 "` or
/// `"389"`.
fn parse_element_id(element_id: &str) -> Option<(&str, u64)> {
    let tag = element_id.get(..2)?;
    let digits = &element_id[2..];
    if !is_run_tag(tag) || digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((tag, digits.parse().ok()?))
}

struct Walk<'a> {
    /// The run tag the ids this walk issues start with.
    tag: &'a str,
    session: &'a mut Session,
    next_number: &'a mut u64,
    seen: HashSet<u64>,
    diff: StateDiff,
    closed_menus: HashSet<u64>,
}

#[derive(Default)]
struct ZoomRootContext {
    in_apple_menu: bool,
    is_apple_menu: bool,
    selected_menu: bool,
    menu_ancestors: Vec<u64>,
    menu_top: Option<u64>,
    bar_place: Option<BarPlace>,
}

/// The menus an element of a read is inside.
#[derive(Clone, Copy, Default)]
struct MenuContext<'a> {
    /// The element is directly beneath a selected menu title.
    selected: bool,
    ancestors: &'a [u64],
    top: Option<u64>,
    /// The element directly above, when that is in a menu bar.
    bar: Option<u64>,
}

fn replace_observed_node(
    nodes: &mut [ObservedNode],
    element_id: &str,
    replacement: &ObservedNode,
) -> bool {
    for node in nodes {
        if node.element_id.as_deref() == Some(element_id) {
            *node = replacement.clone();
            return true;
        }
        if replace_observed_node(&mut node.children, element_id, replacement) {
            return true;
        }
    }
    false
}

impl Walk<'_> {
    /// Number one element and its descendants.
    ///
    /// `parent_role` and `index` place the element among its siblings, which
    /// is how the Apple menu is recognised: it is the first item of a menu
    /// bar, whatever language titles it, so every menu item beneath it is
    /// refused by position rather than by an English title. `hazard` is set
    /// beneath a refused item, so nothing under it is shown either.
    fn node(
        &mut self,
        element: &RawElement,
        parent_role: Option<&str>,
        index: usize,
        mut hazard: bool,
        in_apple_menu: bool,
        menus: MenuContext<'_>,
    ) -> ObservedNode {
        let selected_menu = menus.selected;
        let description = describe(element);
        let is_apple_menu = parent_role == Some("AXMenuBar")
            && index == 0
            && element.role.as_deref() == Some("AXMenuBarItem");
        hazard |= is_session_ending_item(element)
            || (in_apple_menu && element.role.as_deref() == Some("AXMenuItem"));
        let signature = element_signature(element);

        let number = match self.session.find(&element.handle) {
            Some(number) => {
                let entry = self
                    .session
                    .entries
                    .get_mut(&number)
                    .expect("found entries exist");
                // A known element that has turned into a session-ending item
                // is refused from now on; one that stopped being one is not
                // re-admitted, because its id was never shown.
                entry.refusing |= hazard;
                if !entry.refusing && !self.seen.contains(&number) {
                    let id = session_element_id(self.tag, number);
                    if entry.signature.is_empty() {
                        // Hit-test adoption allocates an id before any tree
                        // read has shown its line. Its first appearance is new.
                        self.diff.added.push(id);
                    } else if entry.differs_from(element, &signature) {
                        self.diff.changed.push(id);
                    }
                }
                entry.signature = signature;
                entry.menu_closed = false;
                Some(number)
            }
            None => {
                let number = self.session.insert(
                    self.next_number,
                    element.handle.clone(),
                    signature,
                    hazard,
                );
                if let Some(number) = number {
                    if !hazard {
                        self.diff.added.push(session_element_id(self.tag, number));
                    }
                }
                number
            }
        };
        if let Some(number) = number {
            self.seen.insert(number);
            let entry = self
                .session
                .entries
                .get_mut(&number)
                .expect("numbered entry");
            entry.menu_ancestors = menus.ancestors.to_vec();
            entry.menu_top = menus.top;
            entry.bar_place = if element.role.as_deref() == Some("AXMenuBar") {
                Some(BarPlace { above: None })
            } else {
                menus.bar.map(|above| BarPlace { above: Some(above) })
            };
            entry.open_menu = menu_press::shows_open_menu(element);
            entry.menu_line =
                (menus.top.is_some() || entry.bar_place.is_some()).then(|| menu_item_line(element));
            entry.in_apple_menu = in_apple_menu;
            entry.is_apple_menu = is_apple_menu;
            entry.selected_menu = selected_menu;
            #[cfg(target_os = "linux")]
            if crate::platform::linux::Source::token_grant(&element.handle).is_some() {
                entry.atspi_text_digest = match &element.value {
                    super::source::ElementValue::Text(text) => {
                        use sha2::{Digest, Sha256};
                        Some(Sha256::digest(text.as_bytes()).into())
                    }
                    _ => None,
                };
            }
            if element.closed_menu_children > 0 {
                self.closed_menus.insert(number);
            }
        }

        let mut child_menus = menus.ancestors.to_vec();
        if element.role.as_deref() == Some("AXMenu") {
            if let Some(number) = number {
                child_menus.push(number);
            }
        }

        let child_top = menus.top.or_else(|| {
            number.filter(|_| menu_press::is_menu_part(element.role.as_deref().unwrap_or("")))
        });

        let child_bar =
            number.filter(|_| menus.bar.is_some() || element.role.as_deref() == Some("AXMenuBar"));

        let children: Vec<ObservedNode> = element
            .children
            .iter()
            .enumerate()
            .map(|(child_index, child)| {
                self.node(
                    child,
                    element.role.as_deref(),
                    child_index,
                    hazard,
                    in_apple_menu || is_apple_menu,
                    MenuContext {
                        selected: element.role.as_deref() == Some("AXMenuBarItem")
                            && element.selected,
                        ancestors: &child_menus,
                        top: child_top,
                        bar: child_bar,
                    },
                )
            })
            .collect();

        ObservedNode {
            element_id: number.map(|number| session_element_id(self.tag, number)),
            description,
            offscreen: element.offscreen,
            hazard,
            menu_open: element.menu_visible
                || element.selected
                || selected_menu
                || children_menu_open(&children),
            menu_child_count: if element.role.as_deref() == Some("AXMenuBarItem") {
                children
                    .iter()
                    .map(|child: &ObservedNode| child.menu_child_count)
                    .sum()
            } else {
                element.children.len() + element.closed_menu_children
            },
            children,
        }
    }
}

fn children_menu_open(children: &[ObservedNode]) -> bool {
    children
        .iter()
        .any(|child| child.description.role.as_deref() == Some("AXMenu") && child.menu_open)
}

fn element_signature(element: &RawElement) -> String {
    let description = describe(element);
    if matches!(element.role.as_deref(), Some("AXMenu" | "AXMenuBarItem")) {
        format!(
            "{}\0{}\0{}",
            description.signature(),
            element.menu_visible,
            element.children.len() + element.closed_menu_children
        )
    } else {
        description.signature()
    }
}

// The render module owns the grammar; re-exported here so a caller holding a
// session read can render it without naming both modules.
pub use render::{render_diff, render_state};
