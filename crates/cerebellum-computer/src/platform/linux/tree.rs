use std::collections::HashMap;

use crate::app_state::source::ElementValue;

use super::actions::FocusProofError;
use super::*;
#[cfg(feature = "desk-probe")]
use cerebellum_linux::desk_trace::note;

const ACTIVE: usize = 1;
const CHECKED: usize = 4;
const INDETERMINATE: usize = 32;
const DEFUNCT: usize = 6;
const EDITABLE: usize = 7;
const EXPANDABLE: usize = 9;
const EXPANDED: usize = 10;
pub(super) const FOCUSED: usize = atspi::STATE_FOCUSED;
const SENSITIVE: usize = 24;
const SELECTED: usize = 23;
const SHOWING: usize = 25;
pub(super) const PASSWORD_ROLE: u32 = 40;

pub(super) fn state(bits: &[u32], index: usize) -> Option<bool> {
    bits.get(index / 32)
        .map(|word| (word & (1 << (index % 32))) != 0)
}

pub(super) fn toggle_state(bits: &[u32]) -> Option<bool> {
    (state(bits, INDETERMINATE) != Some(true))
        .then(|| state(bits, CHECKED))
        .flatten()
}

pub(super) fn enabled(bits: &[u32]) -> Option<bool> {
    // SENSITIVE describes whether the control responds to interaction.
    // GTK 4 reports it without setting the separate ENABLED bit.
    state(bits, SENSITIVE)
}

pub(super) fn editable(bits: &[u32], interfaces: &[String]) -> bool {
    has_editable_state(bits) && has(interfaces, "EditableText")
}

pub(super) fn has_editable_state(bits: &[u32]) -> bool {
    state(bits, EDITABLE) == Some(true)
}

pub(super) fn has(interfaces: &[String], name: &str) -> bool {
    interfaces
        .iter()
        .any(|i| i.strip_prefix("org.a11y.atspi.") == Some(name))
}

pub(super) fn role(raw: &(u32, String)) -> &str {
    if password(raw) {
        return "AXSecureTextField";
    }
    // GTK4's GetRoleName returns a toolkit role name (for example "button"
    // or "text box"). GetRole carries the AT-SPI enum even in that case.
    match raw.0 {
        2 | 16 | 19 | 23 | 69 => return "AXWindow", // alert, dialog, file chooser, frame, window
        43 | 62 => return "AXButton",               // push button, toggle button
        61 | 79 => return "AXTextField",            // text, entry
        35 => return "AXMenuItem",
        7 => return "AXCheckBox",
        44 => return "AXRadioButton",
        _ => {}
    }
    match raw.1.as_str() {
        "frame" | "dialog" | "window" | "file chooser" | "alert" => "AXWindow",
        "push button" | "toggle button" => "AXButton",
        "text" | "entry" => "AXTextField",
        "menu item" => "AXMenuItem",
        "check box" => "AXCheckBox",
        "radio button" => "AXRadioButton",
        other => other,
    }
}

pub(super) fn password(raw: &(u32, String)) -> bool {
    // ATSPI_ROLE_PASSWORD_TEXT is independent of the toolkit's role string.
    raw.0 == PASSWORD_ROLE || raw.1 == "password text"
}

pub(super) fn payment(attributes: &Attributes) -> bool {
    attributes.get("autocomplete").is_some_and(|value| {
        value.split_whitespace().any(|token| {
            token
                .get(..3)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cc-"))
                && token.len() > 3
        })
    })
}

pub(super) async fn floor(open: &Open, object: &Object, writing: bool) -> Result<(), &'static str> {
    walk_floor(&open.live.bus, &open.root, object, writing, None, |_, _| {})
        .await
        .map_err(FocusProofError::refusal)
}

pub(super) struct KeyboardFloor {
    pub role: (u32, String),
    pub window_ancestor: Option<Object>,
    lineage: Vec<Object>,
}

pub(super) async fn keyboard_floor(
    open: &Open,
    object: &Object,
) -> Result<KeyboardFloor, FocusProofError> {
    let mut field = None;
    let mut window_ancestor = None;
    let mut lineage = Vec::new();
    walk_floor(
        &open.live.bus,
        &open.root,
        object,
        true,
        None,
        |current, raw| {
            lineage.push(current.clone());
            if current == object {
                field = Some(raw.clone());
            } else if current != &open.root && role(raw) == "AXWindow" {
                // The walk visits the toplevel after any nested dialog or frame.
                window_ancestor = Some(current.clone());
            }
        },
    )
    .await?;
    Ok(KeyboardFloor {
        role: field.ok_or("focus_unreadable")?,
        window_ancestor,
        lineage,
    })
}

const MAX_FLOOR_NODES: usize = 64;
// A positive verdict carries the number of nodes left to check, including
// this one. A cache hit must not let a deep path skip the normal ancestry cap.
type ReadFloors = HashMap<Object, Option<usize>>;

async fn walk_floor(
    bus: &Bus,
    root: &Object,
    object: &Object,
    writing: bool,
    cache: Option<&mut ReadFloors>,
    mut seen_role: impl FnMut(&Object, &(u32, String)),
) -> Result<(), FocusProofError> {
    let mut current = object.clone();
    let mut visited = Vec::new();
    let mut web = false;
    let suffix = loop {
        if visited.len() == MAX_FLOOR_NODES {
            // Skip cache insertion: an ancestor closer to the root can still pass.
            return Err("focus_unreadable".into());
        }
        if current.peer != root.peer || visited.contains(&current) {
            break Err("focus_unreadable".into());
        }
        if let Some(verdict) = cache.as_ref().and_then(|cache| cache.get(&current)) {
            break verdict.ok_or_else(|| "focus_unreadable".into());
        }
        visited.push(current.clone());
        match floor_role(bus, &current).await {
            Ok(raw) => {
                web |= raw.1 == "document web";
                seen_role(&current, &raw);
            }
            Err(reason) => break Err(reason),
        }
        if current == *root {
            break Ok(0);
        }
        current = match bus.parent(&current).await {
            Ok(Some(parent)) => parent,
            Ok(None) => break Err("focus_unreadable".into()),
            Err(error) => break Err(floor_error(error)),
        };
    };
    let walked = visited.len();
    if let Some(cache) = cache {
        let mut depth = suffix.ok();
        for ancestor in visited.into_iter().rev() {
            depth = depth
                .filter(|count| *count < MAX_FLOOR_NODES)
                .map(|count| count + 1);
            cache.insert(ancestor, depth);
        }
    }
    if walked + suffix? > MAX_FLOOR_NODES {
        Err("focus_unreadable".into())
    } else if writing && web {
        Err("web_content_needs_type".into())
    } else {
        Ok(())
    }
}

async fn floor_role(bus: &Bus, object: &Object) -> Result<(u32, String), FocusProofError> {
    let raw = bus.role(object).await.map_err(floor_error)?;
    if role(&raw) == "AXSecureTextField"
        || payment(&bus.attributes(object).await.map_err(floor_error)?)
    {
        return Err("secure_field_focused".into());
    }
    Ok(raw)
}

fn floor_error(error: Error) -> FocusProofError {
    match error {
        Error::Stale => STALE.into(),
        Error::Unreadable => "focus_unreadable".into(),
        Error::Timeout => FocusProofError::AppBusy,
    }
}

#[cfg(feature = "desk-probe")]
pub(super) fn trace_keyboard_classification(
    open: &Open,
    object: &Object,
    role: &(u32, String),
    frame: Option<&Object>,
    deadline: Instant,
) {
    let bus = &open.live.bus;
    let deadline = deadline.min(Instant::now() + Duration::from_millis(10));
    let field_state = atspi::bounded(deadline, bus.state(object));
    note(
        "keyboard",
        "classified AT-SPI field",
        format_args!("object={object:?} role={role:?} state={field_state:#x?}"),
    );
    if let Some(frame) = frame {
        let frame_role = atspi::bounded(deadline, bus.role(frame));
        let bits = atspi::bounded(deadline, bus.state(frame));
        let name = atspi::bounded(deadline, bus.name(frame));
        note(
            "keyboard",
            "classified AT-SPI window ancestor",
            format_args!(
                "object={frame:?} role={frame_role:?} state={bits:#x?} ACTIVE={:?} name={name:?}",
                bits.as_ref().ok().and_then(|bits| state(bits, ACTIVE)),
            ),
        );
    } else {
        note(
            "keyboard",
            "classified AT-SPI window ancestor",
            format_args!("no window ancestor"),
        );
    }
}

pub(super) type ScreenExtents = (i32, i32, i32, i32);

pub(super) fn focused_and_live(bits: &[u32]) -> bool {
    state(bits, DEFUNCT) == Some(false) && state(bits, FOCUSED) == Some(true)
}

pub(super) async fn reclassify_keyboard_focus(
    open: &Open,
    object: &Object,
    expected_role: &(u32, String),
    expected_window: Option<&Object>,
) -> Result<Vec<Object>, FocusProofError> {
    // GTK 3 under Mutter can leave the AT-SPI toplevel's ACTIVE bit clear
    // while it has X focus, and accessible names are independent of
    // _NET_WM_NAME. The caller verifies exact XID focus and its uninterrupted
    // history under the grab; here we revalidate the classified object path.
    let floor = desk_step!(
        "keyboard",
        "pre-grab classify AT-SPI field and ancestry",
        keyboard_floor(open, object).await
    )?;
    let observed_role = &floor.role;
    if observed_role != expected_role {
        #[cfg(feature = "desk-probe")]
        note(
            "keyboard",
            "pre-grab field role changed",
            format_args!("expected={expected_role:?} observed={observed_role:?}"),
        );
        return Err("focus_unreadable".into());
    }
    // The pre-grab containment proof may have used the toplevel's extents.
    if floor.window_ancestor.as_ref() != expected_window {
        return Err("focus_unreadable".into());
    }
    Ok(floor.lineage)
}

/// What a focus-uniqueness proof read. A children change on any of it can
/// change which object is the only focused one.
pub(super) enum UniquenessReads {
    /// Collection.GetMatches searched this application's whole tree.
    Application(String),
    /// The tree walk read exactly these nodes.
    Nodes(HashSet<Object>),
}

impl UniquenessReads {
    pub(super) fn includes(&self, object: &Object) -> bool {
        match self {
            Self::Application(peer) => object.peer == *peer,
            Self::Nodes(nodes) => nodes.contains(object),
        }
    }
}

pub(super) async fn verify_keyboard_focus_uniqueness(
    open: &Open,
    object: &Object,
    qt_anchored: bool,
) -> Result<UniquenessReads, FocusProofError> {
    let (observed, reads) = desk_step!(
        "keyboard",
        "pre-grab select AT-SPI focus",
        focused(
            open,
            qt_anchored.then_some(object),
            #[cfg(feature = "desk-probe")]
            None,
        )
        .await
    )
    .map_err(floor_error)?;
    if observed != *object {
        #[cfg(feature = "desk-probe")]
        note(
            "keyboard",
            "pre-grab focused object changed",
            format_args!("expected={object:?} observed={observed:?}"),
        );
        return Err("focus_unreadable".into());
    }
    Ok(reads)
}

pub(super) async fn focus_extents(
    bus: &Bus,
    object: &Object,
    window_ancestor: Option<&Object>,
) -> Result<Option<ScreenExtents>, &'static str> {
    if let Some(extents) = keyboard_extents(bus, object).await? {
        return Ok(Some(extents));
    }
    if let Some(window) = window_ancestor {
        return keyboard_extents(bus, window).await;
    }
    Ok(None)
}

async fn keyboard_extents(
    bus: &Bus,
    object: &Object,
) -> Result<Option<ScreenExtents>, &'static str> {
    let reading = bus.screen_extents(object).await;
    #[cfg(feature = "desk-probe")]
    note(
        "keyboard",
        "pre-grab AT-SPI GetExtents",
        format_args!("object={object:?} extents={reading:?}"),
    );
    match reading {
        // GTK 4 reports (0, 0) as the screen origin even when it knows the
        // widget size. Without a position, require the single-window proof.
        Ok(rect @ (x, y, w, h)) if (x != 0 || y != 0) && w > 0 && h > 0 => Ok(Some(rect)),
        Err(Error::Stale) => Err(STALE),
        _ => Ok(None),
    }
}

const MULTIPLE_FOCUS: &str = "multiple focused objects";
const FALLBACK_TREE_BATCH_NODES: usize = 8;

pub(super) fn focused_before_grab(
    open: &Open,
    deadline: Instant,
    anchor: Option<&Object>,
) -> Result<Object, Error> {
    #[cfg(feature = "desk-probe")]
    let mut refused = false;
    let selection = atspi::bounded(
        deadline,
        focused(
            open,
            anchor,
            #[cfg(feature = "desk-probe")]
            Some(&mut refused),
        ),
    )
    .map(|(object, _)| object);
    #[cfg(feature = "desk-probe")]
    if refused && cerebellum_linux::desk_trace::is_recording() {
        trace_refused_focus(open, deadline);
    }
    selection
}

async fn focused(
    open: &Open,
    anchor: Option<&Object>,
    #[cfg(feature = "desk-probe")] mut refused: Option<&mut bool>,
) -> Result<(Object, UniquenessReads), Error> {
    let mut refuse = |reason| {
        #[cfg(feature = "desk-probe")]
        if let Some(refused) = refused.as_deref_mut() {
            *refused = true;
        }
        walk_failure(reason)
    };
    let bus = &open.live.bus;
    if anchor.is_none() {
        let matches = desk_step!(
            "keyboard",
            "AT-SPI Collection.GetMatches",
            bus.focused_matches(&open.root).await
        );
        match matches {
            Err(Error::Timeout) => return Err(Error::Timeout),
            Err(_) => (),
            Ok(matches) => {
                return match matches.as_slice() {
                    [Some(object)] if object.peer == open.root.peer && *object != open.root => {
                        Ok((
                            object.clone(),
                            UniquenessReads::Application(open.root.peer.clone()),
                        ))
                    }
                    [_, _, ..] => Err(refuse(MULTIPLE_FOCUS)),
                    _ => Err(Error::Unreadable),
                }
            }
        }
    }
    // GTK 4 can lack Collection. For a Qt focus anchor, a short list of
    // FOCUSED matches could be filled by non-editable focus proxies and hide
    // a competing editable or secure object. Walk the full tree instead.
    #[cfg(feature = "desk-probe")]
    let _fallback =
        cerebellum_linux::desk_trace::phase("keyboard", "AT-SPI focus tree walk fallback");
    let mut found = None;
    if let Some(anchor) = anchor {
        if anchor == &open.root {
            return Err(refuse("focus event named the application root"));
        }
        // The root cannot receive typing, but a contradictory editable or
        // secure focus reading there still makes the recipient ambiguous.
        record_focus(
            bus,
            &mut found,
            &open.root,
            &bus.state(&open.root).await?,
            Some(anchor),
            &mut refuse,
        )
        .await?;
    }
    let bounds = ReadBounds::default();
    let mut pending: Vec<_> = bus
        .children(&open.root)
        .await?
        .into_iter()
        .map(|child| (child, 1))
        .collect();
    let mut seen = HashSet::from([open.root.clone()]);
    let mut claim = |(object, depth): (Option<Object>, usize)| {
        let object = object.ok_or_else(|| walk_failure("null child"))?;
        if object.peer != open.root.peer {
            return Err(walk_failure("foreign child peer"));
        }
        if !seen.insert(object.clone()) {
            return Err(walk_failure("repeated object"));
        }
        if depth > bounds.max_depth {
            return Err(walk_failure("tree depth exceeded"));
        }
        if seen.len() > bounds.max_elements {
            return Err(walk_failure("tree element limit exceeded"));
        }
        Ok((object, depth))
    };
    // On broad Qt trees, issue more pending sibling reads before waiting
    // for the whole batch. Keep the smaller batch for the generic fallback.
    let batch_nodes = if anchor.is_some() {
        atspi::MAX_TREE_BATCH_NODES
    } else {
        FALLBACK_TREE_BATCH_NODES
    };
    while !pending.is_empty() {
        let start = pending.len().saturating_sub(batch_nodes);
        let batch = pending
            .drain(start..)
            .rev()
            .map(&mut claim)
            .collect::<Result<Vec<_>, _>>()?;
        let objects: Vec<_> = batch.iter().map(|(object, _)| object).collect();
        let readings = bus.read_tree_batch(&objects).await?;
        for ((object, depth), reading) in batch.iter().zip(readings) {
            record_focus(bus, &mut found, object, &reading.state, anchor, &mut refuse).await?;
            pending.extend(reading.children.into_iter().map(|child| (child, depth + 1)));
        }
    }
    let found = found.ok_or_else(|| refuse("no supported focus selection"))?;
    Ok((found, UniquenessReads::Nodes(seen)))
}

async fn record_focus(
    bus: &Bus,
    found: &mut Option<Object>,
    object: &Object,
    bits: &[u32],
    anchor: Option<&Object>,
    refuse: &mut impl FnMut(&'static str) -> Error,
) -> Result<(), Error> {
    if state(bits, DEFUNCT) != Some(false) {
        return Err(refuse("defunct object or missing state"));
    }
    if !state(bits, FOCUSED).ok_or_else(|| refuse("missing focus state"))? {
        return Ok(());
    }
    if let Some(anchor) = anchor {
        let editable = has_editable_state(bits);
        if object == anchor {
            if !editable {
                return Err(refuse("focus event did not name an editable object"));
            }
            // The field and its ancestors are checked for secure roles and
            // attributes in the keyboard floor after selecting the object.
        } else if editable || role(&bus.role(object).await?) == "AXSecureTextField" {
            return Err(refuse(MULTIPLE_FOCUS));
        } else {
            return Ok(());
        }
    }
    if found.is_some() {
        return Err(refuse(MULTIPLE_FOCUS));
    }
    *found = Some(object.clone());
    Ok(())
}

fn walk_failure(_reason: &'static str) -> Error {
    #[cfg(feature = "desk-probe")]
    note(
        "keyboard",
        "AT-SPI focus tree walk refused",
        format_args!("{_reason}"),
    );
    Error::Unreadable
}

#[cfg(feature = "desk-probe")]
struct RefusedFocusReading {
    object: Object,
    depth: usize,
    editable: bool,
    ancestor: Option<usize>,
    ancestor_of_another: bool,
}

#[cfg(feature = "desk-probe")]
fn trace_refused_focus(open: &Open, deadline: Instant) {
    // The selection stops at the first ambiguity and Collection caps its reply
    // at two. Re-read the scoped tree for the trace, never to reconsider the refusal.
    let deadline = deadline.min(Instant::now() + Duration::from_millis(100));
    let bus = &open.live.bus;
    let mut found = Vec::new();
    let toolkit_name = atspi::bounded(deadline, bus.toolkit_name(&open.root)).ok();
    let complete = atspi::bounded(deadline, read_refused_focus_tree(open, &mut found)).is_ok();
    note(
        "keyboard",
        "AT-SPI refused focus snapshot",
        format_args!(
            "focused={} complete={complete} ToolkitName={toolkit_name:?}",
            found.len()
        ),
    );
    for (index, reading) in found.into_iter().enumerate() {
        let role = atspi::bounded(deadline, bus.role(&reading.object))
            .ok()
            .map(|(_, name)| name);
        note(
            "keyboard",
            "AT-SPI refused focused object",
            format_args!(
                "index={index} role={role:?} EDITABLE={} depth={} nearest_focused_ancestor={:?} ancestor_of_another_focused={}",
                reading.editable, reading.depth, reading.ancestor, reading.ancestor_of_another,
            ),
        );
    }
}

#[cfg(feature = "desk-probe")]
async fn read_refused_focus_tree(
    open: &Open,
    found: &mut Vec<RefusedFocusReading>,
) -> Result<(), Error> {
    let bus = &open.live.bus;
    let bounds = ReadBounds::default();
    let mut seen = HashSet::new();
    let mut pending = vec![(Some(open.root.clone()), 0, None::<usize>)];
    while !pending.is_empty() {
        let start = pending.len().saturating_sub(FALLBACK_TREE_BATCH_NODES);
        let batch = pending
            .drain(start..)
            .rev()
            .map(|(object, depth, ancestor)| {
                let object = object.ok_or(Error::Unreadable)?;
                if object.peer != open.root.peer
                    || depth > bounds.max_depth
                    || seen.len() >= bounds.max_elements
                    || !seen.insert(object.clone())
                {
                    return Err(Error::Unreadable);
                }
                Ok((object, depth, ancestor))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let objects: Vec<_> = batch.iter().map(|(object, _, _)| object).collect();
        let readings = bus.read_tree_batch(&objects).await?;
        for ((object, depth, ancestor), reading) in batch.into_iter().zip(readings) {
            if state(&reading.state, DEFUNCT) != Some(false) {
                return Err(Error::Unreadable);
            }
            let ancestor = if state(&reading.state, FOCUSED).ok_or(Error::Unreadable)? {
                if let Some(parent) = ancestor {
                    found[parent].ancestor_of_another = true;
                }
                let index = found.len();
                found.push(RefusedFocusReading {
                    object,
                    depth,
                    editable: has_editable_state(&reading.state),
                    ancestor,
                    ancestor_of_another: false,
                });
                Some(index)
            } else {
                ancestor
            };
            pending.extend(
                reading
                    .children
                    .into_iter()
                    .map(|child| (child, depth + 1, ancestor)),
            );
        }
    }
    Ok(())
}

pub(super) async fn read(
    open: &Open,
    grant: &ProcessGrant,
    object: &Object,
    zoomed: bool,
    bounds: ReadBounds,
) -> Result<RawAppState, Error> {
    let mut read = Reader {
        open,
        grant,
        bounds,
        floors: ReadFloors::new(),
        visited: HashSet::new(),
        state: RawAppState {
            roots: Vec::new(),
            focused: None,
            unreadable_subtrees: 0,
            limits_hit: Default::default(),
        },
    };
    if zoomed {
        if let Some(element) = read.node(&open.root, Some(object.clone()), 0).await? {
            read.state.roots.push(element);
        }
    } else {
        for root in &open.roots {
            for child in open.live.bus.children(root).await? {
                if let Some(window) = read.node(root, child, 0).await? {
                    read.state.roots.push(window);
                }
                if read.state.limits_hit.any() {
                    return Ok(read.state);
                }
            }
        }
    }
    Ok(read.state)
}

struct Reader<'a> {
    open: &'a Open,
    grant: &'a ProcessGrant,
    bounds: ReadBounds,
    floors: ReadFloors,
    visited: HashSet<Object>,
    state: RawAppState,
}

impl Reader<'_> {
    fn node<'a>(
        &'a mut self,
        root: &'a Object,
        object: Option<Object>,
        depth: usize,
    ) -> NodeFuture<'a> {
        Box::pin(async move {
            if depth > self.bounds.max_depth {
                self.state.limits_hit.depth = Some(self.bounds.max_depth);
            }
            if self.visited.len() >= self.bounds.max_elements {
                self.state.limits_hit.elements = Some(self.bounds.max_elements);
            }
            if self.state.limits_hit.any() {
                return Ok(None);
            }
            let Some(object) = object
                .filter(|object| object.peer == root.peer && self.visited.insert(object.clone()))
            else {
                self.state.unreadable_subtrees += 1;
                return Ok(None);
            };
            let bus = &self.open.live.bus;
            let bits = match bus.state(&object).await {
                Ok(bits) if state(&bits, DEFUNCT) == Some(false) => bits,
                _ if depth == 0 => return Err(Error::Unreadable),
                _ => {
                    self.state.unreadable_subtrees += 1;
                    return Ok(None);
                }
            };
            let raw_role = bus.role(&object).await.ok();
            let attributes = bus.attributes(&object).await.ok();
            let translated = raw_role.as_ref().map(role);
            let title = bus.name(&object).await.ok().filter(|name| !name.is_empty());
            let interfaces = bus.interfaces(&object).await.unwrap_or_default();
            let focused = state(&bits, FOCUSED) == Some(true);
            let window = translated == Some("AXWindow");
            let active = state(&bits, ACTIVE) == Some(true);
            let value = if has(&interfaces, "Text")
                && walk_floor(bus, root, &object, false, Some(&mut self.floors), |_, _| {})
                    .await
                    .is_ok()
            {
                bus.text(&object)
                    .await
                    .map_or(ElementValue::Absent, ElementValue::Text)
            } else if matches!(translated, Some("AXCheckBox" | "AXRadioButton")) {
                state(&bits, CHECKED).map_or(ElementValue::Absent, ElementValue::Boolean)
            } else {
                ElementValue::Absent
            };
            let role = translated.map(str::to_owned);
            let handle: ElementHandle = Arc::new(Token {
                object: object.clone(),
                grant: self.grant.clone(),
                raw_role,
                attributes,
            });
            if focused && self.state.focused.is_none() {
                self.state.focused = Some(handle.clone());
            }
            let mut children = Vec::new();
            let before = self.state.unreadable_subtrees;
            match bus.children(&object).await {
                Ok(references) => {
                    for child in references {
                        if let Some(child) = self.node(root, child, depth + 1).await? {
                            children.push(child);
                        }
                        if self.state.limits_hit.any() {
                            break;
                        }
                    }
                }
                Err(_) => self.state.unreadable_subtrees += 1,
            }
            Ok(Some(RawElement {
                handle,
                role,
                title,
                subrole: None,
                description: None,
                value_description: None,
                value,
                value_settable: editable(&bits, &interfaces),
                selected: state(&bits, SELECTED) == Some(true),
                enabled: enabled(&bits).unwrap_or(true),
                focused,
                offscreen: false,
                main_window: window && active,
                focused_window: window && active,
                expanded: (state(&bits, EXPANDABLE) == Some(true))
                    .then(|| state(&bits, EXPANDED))
                    .flatten(),
                menu_visible: state(&bits, SHOWING) == Some(true),
                closed_menu_children: 0,
                url: None,
                children,
                unreadable_children: self.state.unreadable_subtrees - before,
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gtk4_sensitive_state_marks_actionable_widgets_without_enabled_bit() {
        // GTK 4.14 emits VISIBLE | SHOWING | SENSITIVE for a normal window,
        // adds FOCUSABLE for a button, and clears SENSITIVE when disabled.
        assert_eq!(enabled(&[0x4300_0000, 0]), Some(true));
        assert_eq!(enabled(&[0x4300_0800, 0]), Some(true));
        assert_eq!(enabled(&[0x4200_0800, 0]), Some(false));
        assert_eq!(enabled(&[0x4200_0900, 0]), Some(false));
        assert_eq!(enabled(&[]), None);
    }

    #[test]
    fn atspi_roles_and_payment_tokens() {
        for (raw, translated) in [
            ("dialog", "AXWindow"),
            ("push button", "AXButton"),
            ("entry", "AXTextField"),
            ("password text", "AXSecureTextField"),
            ("menu item", "AXMenuItem"),
            ("check box", "AXCheckBox"),
            ("radio button", "AXRadioButton"),
            ("custom", "custom"),
        ] {
            assert_eq!(role(&(1, raw.into())), translated);
        }
        assert_eq!(role(&(40, "entry".into())), "AXSecureTextField");
        assert_eq!(role(&(43, "button".into())), "AXButton");
        assert_eq!(role(&(61, "text box".into())), "AXTextField");
        for (value, blocked) in [
            ("SECTION-A shipping CC-number", true),
            ("cc-csc\tusername", true),
            ("x-cc-number", false),
            ("cc", false),
        ] {
            assert_eq!(
                payment(&Attributes::from([("autocomplete".into(), value.into())])),
                blocked
            );
        }
    }
}
