use crate::app_state::handover::Handover;
use crate::app_state::source::{
    AppStateReadError, AppStateSource, ElementActionError, ElementFacts, ElementReadError,
    RunningApp, RunningApps, TextAttribute, WindowMark,
};

use super::*;
use cerebellum_linux::{session::AccessibilityBus, x11};

const FOCUS_UNREADABLE: &str = "focus_unreadable";

fn action_error(reason: &'static str) -> ElementActionError {
    ElementActionError::PlatformRefused(reason)
}

/// Send one action and wait for the application's answer. A press can close
/// the element's own window before the answer, so an object that is gone by
/// then, or an application that answers "no", proves nothing about the press.
fn post(call: impl Future<Output = Result<bool, Error>>) -> Result<(), ElementActionError> {
    Handover::act(|handover| {
        handover.send(|sending| {
            sending();
            match atspi::bounded(Instant::now() + QUERY_LIMIT, call) {
                Ok(true) => Ok(()),
                Ok(false) | Err(_) => Err(ElementActionError::Failed),
            }
        })
    })
}

fn byte_offset(text: &str, character: i32) -> Option<usize> {
    let offset = usize::try_from(character).ok()?;
    text.char_indices()
        .map(|(index, _)| index)
        .chain([text.len()])
        .nth(offset)
}

/// What a write at the caret would replace: the selection in character
/// offsets and, unless it is only the caret, the whole text it is part of.
#[derive(Debug, PartialEq, Eq)]
struct Selected {
    range: (i32, i32),
    text: Option<String>,
}

impl Selected {
    async fn read(bus: &Bus, object: &Object) -> Result<Self, Error> {
        let range = bus.selection(object).await?;
        let text = if range.0 == range.1 {
            None
        } else {
            Some(bus.text(object).await?)
        };
        Ok(Self { range, text })
    }

    /// The whole text with `replacement` in the place of the selection.
    fn replaced_with(self, replacement: &str) -> Option<String> {
        let mut text = self.text?;
        let (start, end) = byte_offset(&text, self.range.0)
            .zip(byte_offset(&text, self.range.1))
            .filter(|(start, end)| start <= end)?;
        text.replace_range(start..end, replacement);
        Some(text)
    }
}

/// The length `InsertText` expects for all of `text`. AT-SPI and GTK count
/// bytes. Qt resizes its UTF-16 string to this number, so a byte count would
/// add characters after any text that isn't ASCII.
fn insert_length(text: &str, qt: bool) -> Option<i32> {
    let length = if qt {
        text.encode_utf16().count()
    } else {
        text.len()
    };
    i32::try_from(length).ok()
}

enum TextEdit {
    Insert { position: i32, length: i32 },
    SetWhole(String),
}

fn press_index(actions: &[String]) -> Option<i32> {
    let mut choices = actions
        .iter()
        .enumerate()
        .filter(|(_, name)| matches!(name.as_str(), "click" | "press" | "activate" | "toggle"));
    let (index, _) = choices.next()?;
    if choices.next().is_some() {
        return None;
    }
    i32::try_from(index).ok()
}

pub struct KeyboardFocus {
    open: Open,
    grant: ProcessGrant,
    qt: bool,
    window: Option<Object>,
}

pub struct ClassifiedFocus<'a> {
    open: &'a Open,
    object: Object,
    qt_anchor_sequence: Option<u64>,
    role: (u32, String),
    window_ancestor: Option<Object>,
    pid: u32,
}

/// What one per-down sensitive-field check (the floor) read: the field's
/// ancestry, where roles and attributes were checked, and the nodes the
/// uniqueness proof depended on.
pub(super) struct FloorReads {
    lineage: Vec<Object>,
    uniqueness: tree::UniquenessReads,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum FocusProofError {
    AppBusy,
    Refused(&'static str),
}

impl FocusProofError {
    pub(super) fn refusal(self) -> &'static str {
        match self {
            Self::AppBusy => FOCUS_UNREADABLE,
            Self::Refused(reason) => reason,
        }
    }

    fn app_reply(error: atspi::Error) -> Self {
        if error == atspi::Error::Timeout {
            Self::AppBusy
        } else {
            Self::Refused(FOCUS_UNREADABLE)
        }
    }
}

impl From<&'static str> for FocusProofError {
    fn from(reason: &'static str) -> Self {
        Self::Refused(reason)
    }
}

impl ClassifiedFocus<'_> {
    pub(super) fn await_app_reply(&self, deadline: Instant) -> Result<(), &'static str> {
        // After a short proof reply times out, give the toolkit time to finish
        // its X work before spending another attempt on a fresh floor.
        desk_step!(
            "keyboard",
            "pre-grab app GetState round trip",
            atspi::bounded(deadline, self.open.live.bus.state(&self.object))
        )
        .map_err(|_| FOCUS_UNREADABLE)?;
        (Instant::now() < deadline)
            .then_some(())
            .ok_or(FOCUS_UNREADABLE)
    }

    pub(super) fn verify_peer_set(
        &self,
        deadline: Instant,
        budget: Duration,
    ) -> Result<(), FocusProofError> {
        atspi::bounded(
            deadline,
            atspi::with_reply_budget(budget, self.open.match_process_peers(self.pid)),
        )
        .map_err(FocusProofError::app_reply)
    }

    pub(super) fn verify_floor(
        &self,
        history: &mut atspi::FocusHistory,
        deadline: Instant,
        budget: Duration,
    ) -> Result<(FloorReads, Instant), FocusProofError> {
        // Check uniqueness first: the Qt scan can take many round trips. Read
        // the field's current classification and state after the scan so that
        // a silent change to a sensitive field has less time to go unseen.
        let result = desk_step!(
            "keyboard",
            "complete pre-grab sensitive-field proof",
            atspi::bounded(
                deadline,
                atspi::with_reply_budget(budget, async {
                    Ok(async {
                        let uniqueness = tree::verify_keyboard_focus_uniqueness(
                            self.open,
                            &self.object,
                            self.qt_anchor_sequence.is_some(),
                        )
                        .await?;
                        let lineage = tree::reclassify_keyboard_focus(
                            self.open,
                            &self.object,
                            &self.role,
                            self.window_ancestor.as_ref(),
                        )
                        .await?;
                        let last_reply = self.verify_focus_history(history).await?;
                        Ok((
                            FloorReads {
                                lineage,
                                uniqueness,
                            },
                            last_reply,
                        ))
                    }
                    .await)
                })
            )
        )
        .map_err(FocusProofError::app_reply)?;
        if Instant::now() >= deadline {
            return Err(FOCUS_UNREADABLE.into());
        }
        result
    }

    /// Withhold the down if the bus routed an invalidating event after the
    /// pre-grab field checks began: a state change or legacy Focus from any
    /// watched peer, a Qt activation, a role, name, parent or attributes
    /// property change, new attributes on the field or its ancestry (where
    /// the payment and secure hints were read), or new children on a node
    /// read by the uniqueness or ancestry checks.
    pub(super) fn verify_announced_floor(
        &self,
        history: &mut atspi::FocusHistory,
        reads: &FloorReads,
        deadline: Instant,
    ) -> Result<(), &'static str> {
        let changes = desk_step!(
            "keyboard",
            "drain announced AT-SPI changes under X11 grab",
            atspi::bounded(deadline, history.drain_keyboard_floor())
        )
        .map_err(|_| FOCUS_UNREADABLE)?;
        let property_changed = changes.properties.iter().any(|kind| {
            matches!(
                kind.strip_prefix("accessible-").unwrap_or(kind),
                "role" | "name" | "parent" | "attributes"
            )
        });
        if changes.state_changed
            || changes.focus_or_activation_changed
            || property_changed
            || changes
                .attributes
                .iter()
                .any(|node| reads.lineage.contains(node))
            || changes
                .children
                .iter()
                .any(|node| reads.lineage.contains(node) || reads.uniqueness.includes(node))
            || self.anchor_changed(history)
        {
            return Err(input::FOCUS);
        }
        Ok(())
    }

    /// The last check before a down is sent: fence the bus once more and
    /// withhold the key on any watched signal routed since the drain above,
    /// whatever object it names. A signal routed after this fence's reply
    /// is still unseen; the range notes describe that residual.
    pub(super) fn require_no_late_floor_change(
        &self,
        history: &mut atspi::FocusHistory,
        deadline: Instant,
    ) -> Result<(), &'static str> {
        let changes = desk_step!(
            "keyboard",
            "fence AT-SPI changes before XTEST down",
            atspi::bounded(deadline, history.fence_keyboard_send())
        )
        .map_err(|_| FOCUS_UNREADABLE)?;
        if !changes.is_empty() || self.anchor_changed(history) {
            return Err(input::FOCUS);
        }
        Ok(())
    }

    pub(super) fn extents_before_grab(
        &self,
        deadline: Instant,
    ) -> Result<Option<tree::ScreenExtents>, &'static str> {
        desk_step!(
            "keyboard",
            "pre-grab AT-SPI extents deadline",
            atspi::bounded(deadline, async {
                Ok(tree::focus_extents(
                    &self.open.live.bus,
                    &self.object,
                    self.window_ancestor.as_ref(),
                )
                .await)
            })
        )
        .map_err(|_| FOCUS_UNREADABLE)?
    }

    async fn verify_focus_history(
        &self,
        history: &mut atspi::FocusHistory,
    ) -> Result<Instant, FocusProofError> {
        let reading = desk_step!(
            "keyboard",
            "ordered AT-SPI focus events, GetRole and GetState",
            history.read(&self.object, None).await
        )
        .map_err(FocusProofError::app_reply)?;
        let last_reply = Instant::now();
        let changed = if self.qt_anchor_sequence.is_some() {
            self.anchor_changed(history)
        } else {
            reading.event_seen
        };
        if changed {
            Err(input::FOCUS.into())
        } else if reading.role == tree::PASSWORD_ROLE
            || matches!(
                reading.role_name.as_deref(),
                Some("password text" | "AXSecureTextField")
            )
        {
            Err("secure_field_focused".into())
        } else if reading.role != self.role.0
            || !tree::focused_and_live(&reading.state)
            || (self.qt_anchor_sequence.is_some()
                && (!tree::has_editable_state(&reading.state)
                    || reading.role_name.as_deref() != Some(self.role.1.as_str())))
        {
            Err(FOCUS_UNREADABLE.into())
        } else {
            Ok(last_reply)
        }
    }

    fn anchor_changed(&self, history: &atspi::FocusHistory) -> bool {
        self.qt_anchor_sequence.is_some_and(|anchor| {
            history.last_focus_change() != anchor
                || self.window_ancestor.as_ref().is_some_and(|window| {
                    history
                        .last_window_activation(window)
                        .is_some_and(|activation| activation >= anchor)
                })
        })
    }
}

impl KeyboardFocus {
    pub fn requires_focus_anchor(&self) -> bool {
        self.qt
    }

    /// Subscribe only if the selected bus has the daemon already checked for this focus.
    pub fn subscribe(
        &self,
        selected: &AccessibilityBus,
        deadline: Instant,
    ) -> Option<atspi::FocusHistory> {
        if self.open.live.bus.daemon_peer() != &selected.daemon {
            return None;
        }
        atspi::bounded(
            deadline,
            atspi::FocusHistory::subscribe_process(
                selected,
                &self.open.root,
                &self.open.roots,
                self.qt,
            ),
        )
        .ok()
    }

    /// Read and classify the granted application's AT-SPI typing focus.
    pub fn read(
        &self,
        target: &input::bracket::Target<'_>,
        cutoff: Option<Instant>,
        read_before: bool,
        history: Option<&atspi::FocusHistory>,
    ) -> Result<(ClassifiedFocus<'_>, ElementHandle, Option<String>), &'static str> {
        // The bracket records X focus events before these samples. Passing
        // both samples is not enough: posting revalidates the object path
        // before grabbing X and checks for announced changes under the grab.
        if target.grant != &self.grant {
            return Err(STALE);
        }
        {
            #[cfg(feature = "desk-probe")]
            let _guard = cerebellum_linux::desk_trace::phase(
                "keyboard",
                "recheck retained session, window and X input focus before AT-SPI",
            );
            target.check()?;
            target.require_active()?;
        }
        if let Some(window) = &self.window {
            let deadline = Instant::now() + QUERY_LIMIT;
            let deadline = cutoff.map_or(deadline, |cutoff| deadline.min(cutoff));
            let x = &target.seat.connection;
            atspi::bounded(deadline, self.open.match_process_peers(self.grant.pid))
                .map_err(|_| FOCUS_UNREADABLE)?;
            let rect = pointer::client_geometry(x, target.window.id, &self.grant)
                .map_err(|_| FOCUS_UNREADABLE)?;
            let (now, _) = pointer::match_window(
                &self.open,
                x,
                target.window.id,
                self.grant.pid,
                rect,
                deadline,
            )
            .map_err(|_| FOCUS_UNREADABLE)?;
            if &now != window {
                return Err(FOCUS_UNREADABLE);
            }
        }
        let focus = self.read_accessibility(cutoff, read_before, history);
        if cutoff.is_some_and(|end| Instant::now() >= end) {
            // An expired X request can break the connection needed to restore
            // the prior window. The caller refuses the press at its cutoff.
            return Err(FOCUS_UNREADABLE);
        }
        #[cfg(feature = "desk-probe")]
        if cerebellum_linux::desk_trace::is_recording() {
            let title = target.seat.connection.net_wm_name(target.window.id);
            cerebellum_linux::desk_trace::note(
                "keyboard",
                "classified X window name",
                format_args!("_NET_WM_NAME={title:?}"),
            );
        }
        #[cfg(feature = "desk-probe")]
        let _guard =
            cerebellum_linux::desk_trace::phase("keyboard", "recheck X input focus after AT-SPI");
        target.require_active()?;
        focus
    }

    fn read_accessibility(
        &self,
        cutoff: Option<Instant>,
        read_before: bool,
        history: Option<&atspi::FocusHistory>,
    ) -> Result<(ClassifiedFocus<'_>, ElementHandle, Option<String>), &'static str> {
        let deadline = Instant::now() + QUERY_LIMIT;
        let deadline = cutoff.map_or(deadline, |cutoff| deadline.min(cutoff));
        let open = &self.open;
        let qt_anchor = if self.qt {
            let history = history.ok_or(FOCUS_UNREADABLE)?;
            let anchor = history.latest_focus_gain();
            #[cfg(feature = "desk-probe")]
            cerebellum_linux::desk_trace::note(
                "keyboard",
                "Qt focus anchor",
                format_args!(
                    "focus_gain={:?}; last_focus_change={}",
                    anchor.map(|(_, n)| n),
                    history.last_focus_change()
                ),
            );
            let (field, sequence) = anchor.ok_or(FOCUS_UNREADABLE)?;
            if field.peer != open.root.peer
                || (open.roots.len() > 1 && history.last_focus_change() != sequence)
            {
                return Err(FOCUS_UNREADABLE);
            }
            Some((field, sequence))
        } else {
            None
        };
        let object = desk_step!(
            "keyboard",
            "select AT-SPI focus",
            tree::focused_before_grab(open, deadline, qt_anchor.map(|(object, _)| object))
        )
        .map_err(|_| FOCUS_UNREADABLE)?;
        #[cfg(feature = "desk-probe")]
        let _classify = cerebellum_linux::desk_trace::phase(
            "keyboard",
            "classify focused field and capture optional readback",
        );
        let floor = desk_step!(
            "keyboard",
            "classify AT-SPI field and ancestry",
            atspi::bounded(deadline, async {
                Ok(tree::keyboard_floor(open, &object)
                    .await
                    .map_err(FocusProofError::refusal))
            })
            .map_err(|_| FOCUS_UNREADABLE)
            .flatten()
        )?;
        if self
            .window
            .as_ref()
            .is_some_and(|window| floor.window_ancestor.as_ref() != Some(window))
        {
            return Err(FOCUS_UNREADABLE);
        }
        if let (Some((_, anchor)), Some(history)) = (qt_anchor, history) {
            let window = floor.window_ancestor.as_ref().ok_or(FOCUS_UNREADABLE)?;
            let activation = history.last_window_activation(window);
            #[cfg(feature = "desk-probe")]
            cerebellum_linux::desk_trace::note(
                "keyboard",
                "Qt window activation",
                format_args!(
                    "activation={activation:?}; focus_gain={anchor}; fronted={}",
                    cutoff.is_some()
                ),
            );
            // Fronting requires a confirmed activation for the same toplevel
            // as the recipient, not merely a fresh event from a window sibling.
            if activation.is_some_and(|activation| activation >= anchor)
                || (cutoff.is_some() && activation.is_none())
            {
                return Err(FOCUS_UNREADABLE);
            }
        }
        let before = read_before
            .then(|| atspi::bounded(deadline, open.live.bus.text(&object)).ok())
            .flatten();
        #[cfg(feature = "desk-probe")]
        if cerebellum_linux::desk_trace::is_recording() {
            tree::trace_keyboard_classification(
                open,
                &object,
                &floor.role,
                floor.window_ancestor.as_ref(),
                deadline,
            );
        }
        Ok((
            ClassifiedFocus {
                open,
                object: object.clone(),
                qt_anchor_sequence: qt_anchor.map(|(_, sequence)| sequence),
                role: floor.role,
                window_ancestor: floor.window_ancestor,
                pid: self.grant.pid,
            },
            Arc::new(Token {
                object,
                grant: self.grant.clone(),
                raw_role: None,
                attributes: None,
            }),
            before,
        ))
    }
}

impl Source {
    /// Bind the application's AT-SPI peer to the selected Linux session before X11 activation.
    pub fn prepare_keyboard_focus(
        &self,
        grant: &ProcessGrant,
        live: Live,
        x: &x11::Connection,
        xid: u32,
    ) -> Result<KeyboardFocus, &'static str> {
        let binding = Binding::decode(&grant.process_generation_evidence)?;
        let mut open = self.open_live(grant, binding, live, Instant::now() + QUERY_LIMIT)?;
        let window = if open.roots.len() == 1 {
            None
        } else {
            let rect = pointer::client_geometry(x, xid, grant).map_err(|_| FOCUS_UNREADABLE)?;
            let (window, _) =
                pointer::match_window(&open, x, xid, grant.pid, rect, Instant::now() + QUERY_LIMIT)
                    .map_err(|_| FOCUS_UNREADABLE)?;
            open.select_peer(&window.peer)?;
            Some(window)
        };
        let qt = atspi::bounded(
            Instant::now() + QUERY_LIMIT,
            open.live.bus.toolkit_name(&open.root),
        )
        .map_err(|_| FOCUS_UNREADABLE)?
            == "Qt";
        Ok(KeyboardFocus {
            open,
            grant: grant.clone(),
            qt,
            window,
        })
    }

    pub fn action_floor(&self, element: &ElementHandle, writing: bool) -> Result<(), &'static str> {
        let deadline = Instant::now() + QUERY_LIMIT;
        let (token, open) = self.resolve_token(element, deadline)?;
        // Keep refusing an element already read as a password or payment
        // field. A previously ordinary role or attribute set must be re-read.
        if token.raw_role.as_ref().is_some_and(tree::password)
            || token.attributes.as_ref().is_some_and(tree::payment)
        {
            return Err("secure_field_focused");
        }
        atspi::bounded(deadline, async {
            Ok(tree::floor(&open, &token.object, writing).await)
        })
        .map_err(|error| {
            if error == Error::Stale {
                STALE
            } else {
                "focus_unreadable"
            }
        })??;
        self.same_epoch(open.live.epoch)
    }

    fn get<T>(
        &self,
        element: &ElementHandle,
        read: impl for<'a> FnOnce(
            &'a Open,
            &'a Object,
        ) -> Pin<Box<dyn Future<Output = Result<T, Error>> + 'a>>,
    ) -> Result<T, ElementActionError> {
        self.get_bounded(element, QUERY_LIMIT, read)
    }

    fn get_bounded<T>(
        &self,
        element: &ElementHandle,
        timeout: Duration,
        read: impl for<'a> FnOnce(
            &'a Open,
            &'a Object,
        ) -> Pin<Box<dyn Future<Output = Result<T, Error>> + 'a>>,
    ) -> Result<T, ElementActionError> {
        let deadline = Instant::now() + timeout;
        let (token, open) = self
            .resolve_token(element, deadline)
            .map_err(action_error)?;
        let value = atspi::bounded(deadline, read(&open, &token.object))
            .map_err(|error| action_error(reason(error)))?;
        self.same_epoch(open.live.epoch).map_err(action_error)?;
        Ok(value)
    }
}

impl AppStateSource for Source {
    fn frontmost_pid(&self) -> Option<u32> {
        self.0.frontmost_pid()
    }

    fn x11_has_no_active_window(&self) -> bool {
        self.0.x11_has_no_active_window()
    }

    fn hardware_input(
        &self,
        _target: &ProcessGrant,
    ) -> Result<(Instant, Option<Instant>), ElementActionError> {
        self.0.hardware_input().map_err(action_error)
    }

    fn semantic_action_floor(
        &self,
        element: &ElementHandle,
        writing: bool,
    ) -> Result<(), &'static str> {
        self.action_floor(element, writing)
    }

    fn running_apps(&self) -> Result<Vec<RunningApp>, AppStateReadError> {
        self.listed_running_apps().map(|listed| listed.apps)
    }

    fn listed_running_apps(&self) -> Result<RunningApps, AppStateReadError> {
        let apps = self
            .inventory()
            .map_err(|_| AppStateReadError::Unreadable)?;
        let complete = apps.iter().all(|app| app.grant.is_some());
        let mut processes = HashSet::new();
        let apps = apps
            .into_iter()
            .filter_map(|app| {
                let grant = app.grant?;
                if !processes.insert((
                    grant.pid,
                    kernel_generation(&grant.process_generation_evidence),
                )) {
                    return None;
                }
                Some(RunningApp {
                    name: app.name,
                    bundle_identity: grant.bundle_identity,
                    pid: grant.pid,
                    frontmost: false,
                })
            })
            .collect();
        Ok(RunningApps { apps, complete })
    }

    fn read_app_state(
        &self,
        target: &ProcessGrant,
        bounds: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        self.read_tree(target, None, bounds)
            .map_err(|reason| match reason {
                STALE => AppStateReadError::TargetGone,
                _ => AppStateReadError::Unreadable,
            })
    }

    fn read_element_state(
        &self,
        target: &ProcessGrant,
        element: &ElementHandle,
        bounds: ReadBounds,
        _expand_menus: bool,
    ) -> Result<RawAppState, ElementReadError> {
        self.read_tree(target, Some(element), bounds)
            .map_err(|reason| match reason {
                STALE => ElementReadError::Gone,
                _ => ElementReadError::Unreadable,
            })
    }

    fn element_facts(&self, element: &ElementHandle) -> Result<ElementFacts, ElementActionError> {
        let pid = Self::token_grant(element).ok_or(action_error(STALE))?.pid;
        self.get(element, |open, object| {
            Box::pin(async move {
                let bus = &open.live.bus;
                let raw = bus.role(object).await?;
                let interfaces = bus.interfaces(object).await?;
                let bits = bus.state(object).await?;
                let editable = tree::editable(&bits, &interfaces);
                let actionable = tree::has(&interfaces, "Action")
                    && press_index(&bus.action_names(object).await?).is_some();
                Ok(ElementFacts {
                    pid: Some(pid),
                    role: Some(
                        if *object == open.root {
                            "AXApplication"
                        } else {
                            tree::role(&raw)
                        }
                        .to_owned(),
                    ),
                    title: bus.name(object).await.ok(),
                    actions: if actionable {
                        vec!["AXPress".into()]
                    } else {
                        Vec::new()
                    },
                    value_settable: editable,
                    selected_text_settable: editable && tree::has(&interfaces, "Text"),
                    subrole: (raw.0 == 62 || raw.1 == "toggle button")
                        .then(|| "AXToggle".to_owned()),
                })
            })
        })
    }

    fn element_parent(
        &self,
        element: &ElementHandle,
    ) -> Result<Option<ElementHandle>, ElementActionError> {
        let grant = Self::token_grant(element)
            .ok_or(action_error(STALE))?
            .clone();
        self.get(element, |open, object| {
            Box::pin(async move {
                if *object == open.root {
                    return Ok(None);
                }
                let Some(parent) = open.live.bus.parent(object).await? else {
                    return Ok(None);
                };
                if parent.peer != open.root.peer {
                    return Err(Error::Unreadable);
                }
                let raw_role = open.live.bus.role(&parent).await.ok();
                let attributes = open.live.bus.attributes(&parent).await.ok();
                Ok(Some(Arc::new(Token {
                    object: parent,
                    grant,
                    raw_role,
                    attributes,
                }) as ElementHandle))
            })
        })
    }

    fn element_enabled(&self, element: &ElementHandle) -> Option<bool> {
        self.get(element, |open, object| {
            Box::pin(async move { Ok(tree::enabled(&open.live.bus.state(object).await?)) })
        })
        .ok()
        .flatten()
    }

    fn press(&self, element: &ElementHandle) -> Result<(), ElementActionError> {
        let deadline = Instant::now() + QUERY_LIMIT;
        let (token, open) = self
            .resolve_token(element, deadline)
            .map_err(action_error)?;
        let actions = atspi::bounded(deadline, open.live.bus.action_names(&token.object))
            .map_err(|e| action_error(reason(e)))?;
        let index = press_index(&actions).ok_or(ElementActionError::Unsupported)?;
        self.action_floor(element, false).map_err(action_error)?;
        self.verify(&token.grant).map_err(action_error)?;
        post(open.live.bus.action(&token.object, index))
    }

    fn text_value(&self, element: &ElementHandle) -> Result<Option<String>, ElementActionError> {
        self.action_floor(element, false).map_err(action_error)?;
        self.get(element, |open, object| {
            Box::pin(async move { open.live.bus.text(object).await.map(Some) })
        })
    }

    fn toggle_value(
        &self,
        _: &ProcessGrant,
        element: &ElementHandle,
        timeout: Duration,
    ) -> Option<bool> {
        self.get_bounded(element, timeout.min(QUERY_LIMIT), |open, object| {
            Box::pin(async move { Ok(tree::toggle_state(&open.live.bus.state(object).await?)) })
        })
        .ok()
        .flatten()
    }

    fn selected_range(
        &self,
        element: &ElementHandle,
    ) -> Result<Option<(usize, usize)>, ElementActionError> {
        self.action_floor(element, false).map_err(action_error)?;
        self.get(element, |open, object| {
            Box::pin(async move {
                let (start, end) = open.live.bus.selection(object).await?;
                let text = open.live.bus.text(object).await?;
                Ok(byte_offset(&text, start)
                    .zip(byte_offset(&text, end))
                    .and_then(|(start, end)| {
                        let selected = text.get(start..end)?;
                        Some((
                            text[..start].encode_utf16().count(),
                            selected.encode_utf16().count(),
                        ))
                    }))
            })
        })
    }

    fn write_text(
        &self,
        element: &ElementHandle,
        attribute: TextAttribute,
        text: &str,
    ) -> Result<(), ElementActionError> {
        self.action_floor(element, true).map_err(action_error)?;
        let deadline = Instant::now() + QUERY_LIMIT;
        let (token, open) = self
            .resolve_token(element, deadline)
            .map_err(action_error)?;
        let (bus, object) = (&open.live.bus, &token.object);
        let planned = if attribute == TextAttribute::SelectedText {
            let planned = atspi::bounded(deadline, async {
                let selected = Selected::read(bus, object).await?;
                let qt = selected.text.is_none()
                    && !text.is_ascii()
                    && bus.toolkit_name(&open.root).await? == "Qt";
                let length = insert_length(text, qt).ok_or(Error::Unreadable)?;
                Ok((selected, length))
            })
            .map_err(|error| action_error(reason(error)))?;
            Some(planned)
        } else {
            None
        };
        self.action_floor(element, true).map_err(action_error)?;
        self.verify(&token.grant).map_err(action_error)?;
        let edit = if let Some((planned, length)) = planned {
            // The checks above take many calls, and the person or the app can
            // change the field during them. Look again right before writing.
            let now = atspi::bounded(Instant::now() + QUERY_LIMIT, Selected::read(bus, object))
                .map_err(|error| action_error(reason(error)))?;
            if planned.text.is_none() && now.text.is_none() {
                // Nothing is selected, so only the new text goes to the app.
                // Whatever was typed meanwhile stays, wherever the caret is.
                let position = now.range.0;
                if position < 0 {
                    return Err(action_error(UNREADABLE));
                }
                TextEdit::Insert { position, length }
            } else if now != planned {
                // Writing the whole text would undo the change.
                return Err(action_error(STALE));
            } else {
                // Replace the selected characters in one setter. Separate delete
                // and insert calls could leave the field truncated on refusal.
                TextEdit::SetWhole(now.replaced_with(text).ok_or(action_error(UNREADABLE))?)
            }
        } else {
            TextEdit::SetWhole(text.to_owned())
        };
        #[cfg(feature = "test-support")]
        let started = Instant::now();
        let result = match &edit {
            TextEdit::Insert { position, length } => {
                post(bus.insert_text(object, *position, text, *length))
            }
            TextEdit::SetWhole(contents) => post(bus.set_text(object, contents)),
        };
        #[cfg(feature = "test-support")]
        self.0.record_write_setter_ack_for_test(started.elapsed());
        result
    }

    fn focused_element(
        &self,
        target: &ProcessGrant,
    ) -> Result<Option<ElementHandle>, ElementActionError> {
        let state = self
            .read_tree(target, None, focus_bounds())
            .map_err(action_error)?;
        if !state.is_complete() {
            return Err(action_error("focus_unreadable"));
        }
        Ok(state.focused)
    }

    fn focused_window(
        &self,
        target: &ProcessGrant,
    ) -> Result<Option<WindowMark>, ElementActionError> {
        let state = self
            .read_tree(target, None, focus_bounds())
            .map_err(action_error)?;
        if !state.is_complete() || state.roots.iter().any(|node| node.role.is_none()) {
            return Err(action_error("focus_unreadable"));
        }
        let mut windows = state
            .roots
            .into_iter()
            .filter(|node| node.role.as_deref() == Some("AXWindow"));
        let first = windows.next();
        let chosen = match (first, windows.next()) {
            (Some(window), None) => Some(window),
            (Some(first), Some(second)) => {
                let mut active = [first, second]
                    .into_iter()
                    .chain(windows)
                    .filter(|node| node.focused_window);
                let current = active.next();
                if current.is_none() || active.next().is_some() {
                    return Err(action_error("focus_unreadable"));
                }
                current
            }
            (None, _) => None,
        };
        Ok(chosen.map(|node| WindowMark {
            handle: node.handle,
            title: node.title,
        }))
    }
}

fn focus_bounds() -> ReadBounds {
    ReadBounds {
        timeout: QUERY_LIMIT,
        ..ReadBounds::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_length_counts_what_each_toolkit_reads() {
        for (text, bytes, utf16) in [("abc", 3, 3), ("\u{e9}", 2, 1), ("a\u{1f980}", 5, 3)] {
            assert_eq!(insert_length(text, false), Some(bytes), "{text}");
            assert_eq!(insert_length(text, true), Some(utf16), "{text}");
        }
    }

    #[test]
    fn a_replacement_covers_exactly_the_selected_characters() {
        let selected = |range, text: &str| Selected {
            range,
            text: Some(text.into()),
        };
        assert_eq!(
            selected((1, 2), "a\u{1f980}b")
                .replaced_with("X")
                .as_deref(),
            Some("aXb")
        );
        for range in [(2, 1), (-1, 1), (0, 4)] {
            assert_eq!(selected(range, "abc").replaced_with("X"), None, "{range:?}");
        }
    }
}
