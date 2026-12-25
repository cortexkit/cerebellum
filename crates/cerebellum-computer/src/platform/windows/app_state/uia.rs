use super::{
    actions::PressPattern, contains, current, same_binding, BoundWindow, Element, ElementKey,
    Fingerprint, ReadError, ReadResult,
};
use crate::app_state::handover::Handover;
use crate::app_state::source::{
    ElementFacts, ElementHandle, ElementValue, RawElement, ReadBounds, ReadLimitsHit,
};
use crate::platform::windows::identity::{reprove_package, IDENTITY_BOUND};
use crate::platform::windows::session_lock_state;
use cerebellum_windows::{
    desk_note, desk_step, root_window_number, window_owner, RetainedProcessHandle, ScopedUia,
    UiaElementRef,
};
use std::{sync::Arc, time::Instant};

const MAX_PATH: usize = 64;

/// How far up a chain of parents is followed. A web page can nest a field more
/// deeply than a tree is read. The operation's own time limit still applies.
const MAX_ANCESTORS: usize = 256;

pub(super) struct TreeBudget {
    max_elements: usize,
    max_depth: usize,
    remaining: usize,
    pub(super) limits_hit: ReadLimitsHit,
}

impl TreeBudget {
    pub(super) fn new(bounds: ReadBounds) -> Self {
        Self {
            max_elements: bounds.max_elements,
            max_depth: bounds.max_depth.min(MAX_PATH - 1),
            remaining: bounds.max_elements,
            limits_hit: ReadLimitsHit::default(),
        }
    }

    fn stops_child(&mut self, depth: usize) -> bool {
        if depth == 0 {
            self.limits_hit.depth = Some(self.max_depth);
        }
        if self.remaining == 0 {
            self.limits_hit.elements = Some(self.max_elements);
        }
        depth == 0 || self.remaining == 0
    }
}
const MENU_BAR: i32 = 50010;
const MENU_ITEM: i32 = 50011;

#[cfg(test)]
mod tests;

// Name each check separately so a refusal does not have to repeat a provider call.
macro_rules! focus_check {
    ($name:literal, $result:expr) => {
        desk_step!(
            concat!("uia.focus.", $name),
            $result.and_then(|passed| passed.then_some(()).ok_or(ReadError::Unreadable))
        )?
    };
}

pub(super) fn role(control: i32, password: bool, root: bool, menu_bar_item: bool) -> String {
    if password {
        return "AXSecureTextField".into();
    }
    if root {
        return "AXWindow".into();
    }
    match control {
        50000 => "AXButton",
        50002 => "AXCheckBox",
        50003 => "AXComboBox",
        50004 => "AXTextField",
        50009 => "AXMenu",
        MENU_BAR => "AXMenuBar",
        MENU_ITEM if menu_bar_item => "AXMenuBarItem",
        MENU_ITEM => "AXMenuItem",
        50013 => "AXRadioButton",
        50030 => "AXTextArea",
        50032 => "AXWindow",
        _ => return format!("uia_control_type:{control}"),
    }
    .into()
}

#[derive(Debug)]
pub(super) struct Node {
    pub token: Element,
    pub role: String,
}

impl Node {
    fn hazard(&self) -> bool {
        crate::app_state::pointer_sensitivity::hazardous_role_title(
            Some(&self.role),
            Some(&self.token.name),
            true,
        )
    }
    pub fn handle(self) -> ElementHandle {
        Arc::new(self.token)
    }
}

pub(super) struct UiWindow<'a> {
    uia: &'a ScopedUia,
    process: &'a RetainedProcessHandle,
    pid: u32,
    generation: u64,
    window: &'a BoundWindow,
    root: UiaElementRef,
    /// The end of the operation this window is read or acted on for.
    end: Instant,
}

impl<'a> UiWindow<'a> {
    pub fn new(
        uia: &'a ScopedUia,
        process: &'a RetainedProcessHandle,
        pid: u32,
        generation: u64,
        window: &'a BoundWindow,
        end: Instant,
    ) -> ReadResult<Self> {
        same_binding(process, pid, window, end)?;
        let root = uia.at_window(window.content())?;
        let scope = Self {
            uia,
            process,
            pid,
            generation,
            window,
            root,
            end,
        };
        scope.contained(&scope.root)?;
        Ok(scope)
    }

    pub fn root(&self) -> &UiaElementRef {
        &self.root
    }

    pub fn confirm(&self) -> ReadResult<()> {
        same_binding(self.process, self.pid, self.window, self.end)
    }

    fn contained(&self, element: &UiaElementRef) -> ReadResult<()> {
        let pid = self.uia.pid(element)?;
        if pid != self.pid {
            desk_note!(
                "uia.contained",
                "another process's element: pid={pid} target_pid={} native_window={:?} class={:?}",
                self.pid,
                self.uia.native_window(element),
                self.uia.class_name(element)
            );
            return Err(ReadError::Unreadable);
        }
        if let Some(hwnd) = self.uia.native_window(element)? {
            if root_window_number(hwnd) != Some(self.window.root.number)
                || !window_owner(hwnd).is_ok_and(|(pid, _)| pid == self.pid)
            {
                desk_note!(
                    "uia.contained",
                    "another window's element: native_window={hwnd} its_root={:?} its_owner={:?} target_root={} target_pid={} class={:?}",
                    root_window_number(hwnd),
                    window_owner(hwnd),
                    self.window.root.number,
                    self.pid,
                    self.uia.class_name(element)
                );
                return Err(ReadError::Unreadable);
            }
        }
        Ok(())
    }

    fn fingerprint(&self, element: &UiaElementRef) -> ReadResult<Fingerprint> {
        let control_type = self.uia.control_type(element)?;
        if control_type <= 0 {
            return Err(ReadError::Unreadable);
        }
        Ok(Fingerprint {
            control_type,
            automation_id: self.uia.automation_id(element)?,
            class_name: self.uia.class_name(element)?,
        })
    }

    fn element_key(&self, element: &UiaElementRef) -> ReadResult<ElementKey> {
        self.contained(element)?;
        Ok(ElementKey {
            pid: self.pid,
            generation: self.generation,
            hwnd: self.window.root.number,
            runtime_id: self.uia.runtime_id(element)?.ok_or(ReadError::Gone)?,
            fingerprint: self.fingerprint(element)?,
        })
    }

    pub fn node(&self, element: &UiaElementRef) -> ReadResult<Node> {
        let key = self.element_key(element)?;
        let is_root = self.uia.same(&self.root, element)?;
        let menu_bar_item = if !is_root && key.fingerprint.control_type == MENU_ITEM {
            let parent = self.uia.parent(element)?.ok_or(ReadError::Unreadable)?;
            self.contained(&parent)?;
            self.uia.control_type(&parent)? == MENU_BAR
        } else {
            false
        };
        let role = role(
            key.fingerprint.control_type,
            self.uia.password(element)?,
            is_root,
            menu_bar_item,
        );
        Ok(Node {
            role,
            token: Element {
                key,
                proof: self.window.proof.clone(),
                name: self.uia.name(element)?,
            },
        })
    }

    pub fn facts(&self, element: &UiaElementRef) -> ReadResult<ElementFacts> {
        let node = self.node(element)?;
        let patterns = self.uia.patterns(element)?;
        Ok(ElementFacts {
            pid: Some(self.pid),
            subrole: (node.role == "AXButton" && patterns.toggle).then(|| "AXToggle".to_owned()),
            role: Some(node.role),
            title: Some(node.token.name),
            actions: if PressPattern::first(patterns).is_some() {
                vec!["AXPress".into()]
            } else {
                Vec::new()
            },
            value_settable: patterns.value_read_only == Some(false),
            ..Default::default()
        })
    }

    pub fn enabled(&self, element: &UiaElementRef) -> ReadResult<bool> {
        Ok(self.uia.enabled(element)?)
    }

    pub fn parent(&self, element: &UiaElementRef) -> ReadResult<Option<ElementHandle>> {
        if self.uia.same(element, &self.root)? {
            return Ok(None);
        }
        let parent = self.uia.parent(element)?.ok_or(ReadError::Unreadable)?;
        Ok(Some(self.node(&parent)?.handle()))
    }

    pub(super) fn safe_path(&self, element: &UiaElementRef) -> ReadResult<bool> {
        if self.node(element)?.hazard() {
            return Ok(false);
        }
        if self.uia.same(element, &self.root)? {
            return Ok(true);
        }
        let mut current = self.uia.parent(element)?;
        for _ in 0..MAX_ANCESTORS {
            let parent = current.ok_or(ReadError::Unreadable)?;
            if self.node(&parent)?.hazard() {
                return Ok(false);
            }
            if self.uia.same(&parent, &self.root)? {
                return Ok(true);
            }
            current = self.uia.parent(&parent)?;
        }
        Err(ReadError::Bound)
    }

    fn confirm_mutation_target(&self, found: &UiaElementRef, key: &ElementKey) -> ReadResult<()> {
        self.contained(found)?;
        if self.fingerprint(found)? != key.fingerprint {
            return Err(ReadError::Gone);
        }
        if !self.safe_path(found)? || !self.enabled(found)? {
            return Err(ReadError::Unsupported);
        }
        Ok(())
    }

    /// The approval was matched against an earlier reading of this process.
    /// Prove the program again on the handle this action holds, and then that
    /// the process and its window are still the same.
    fn prove_program(&self) -> ReadResult<()> {
        reprove_package(self.process, Instant::now() + IDENTITY_BOUND)
            .map_err(|_| ReadError::NotInspectable)?;
        current(self.process, self.generation)?;
        self.confirm()
    }

    pub fn press(
        &self,
        element: &UiaElementRef,
        key: &ElementKey,
        handover: &Handover,
    ) -> ReadResult<()> {
        let pattern =
            PressPattern::first(self.uia.patterns(element)?).ok_or(ReadError::Unsupported)?;
        handover.send(|sending| {
            pattern.run(
                self.uia,
                self.window.content(),
                &key.runtime_id,
                before_mutation(
                    |found| self.confirm_mutation_target(found, key),
                    || self.prove_program(),
                    session_lock_state,
                ),
                sending,
            )
        })
    }

    pub fn set_value(&self, key: &ElementKey, text: &str, handover: &Handover) -> ReadResult<()> {
        handover.send(|sending| {
            self.uia.set_value_at(
                self.window.content(),
                &key.runtime_id,
                text,
                before_set_value(
                    |found| self.confirm_mutation_target(found, key),
                    || self.prove_program(),
                    session_lock_state,
                ),
                sending,
            )
        })
    }

    pub fn value(&self, element: &UiaElementRef) -> ReadResult<Option<String>> {
        self.confirm()?;
        if !self.safe_path(element)? {
            return Err(ReadError::Unsupported);
        }
        Ok(self.uia.current_value(element)?)
    }

    pub fn toggle_value(&self, element: &UiaElementRef) -> ReadResult<Option<bool>> {
        self.confirm()?;
        if !self.safe_path(element)? {
            return Err(ReadError::Unsupported);
        }
        Ok(self.uia.current_toggle(element)?)
    }

    pub fn selected_range(&self, element: &UiaElementRef) -> ReadResult<Option<(usize, usize)>> {
        self.confirm()?;
        if !self.safe_path(element)? {
            return Err(ReadError::Unsupported);
        }
        Ok(self.uia.text_selection(element)?)
    }

    pub fn input_selection(
        &self,
        element: &UiaElementRef,
        caret_limit: Option<u32>,
    ) -> ReadResult<Option<(usize, usize)>> {
        if !self.safe_path(element).map_err(too_deep_to_prove)? {
            return Err(ReadError::Unsupported);
        }
        match caret_limit {
            Some(limit) => Ok(self.uia.bounded_text_selection(element, limit)?),
            None => Ok(None),
        }
    }

    /// The element that would get keys now, when `hwnd` has the focus. See
    /// [`focus_for_input`].
    pub fn focus_for_input(&self, hwnd: u32) -> ReadResult<(UiaElementRef, ElementHandle)> {
        let (element, node) = focus_for_input(self, hwnd)?;
        Ok((element, node.handle()))
    }

    /// The focus as `read_state` shows it. See [`focus_or_window`]; its answer
    /// must never decide where input goes.
    pub fn focus_or_window(&self, native: Option<u32>) -> ReadResult<Option<ElementHandle>> {
        let Some(hwnd) = native else {
            desk_note!("uia.focus.binding", "hwndFocus=None in_scope=false");
            return Ok(None);
        };
        Ok(Some(focus_or_window(self, hwnd)?.handle()))
    }

    fn focused_binding(&self, hwnd: u32) -> ReadResult<()> {
        desk_step!(
            "uia.focus.binding.process",
            current(self.process, self.generation)
        )?;
        desk_step!("uia.focus.binding.window", self.confirm())?;
        focus_check!(
            "binding.owner",
            Ok(window_owner(hwnd).is_ok_and(|(pid, _)| pid == self.pid))
        );
        focus_check!(
            "binding.root",
            Ok(root_window_number(hwnd) == Some(self.window.root.number))
        );
        let thread = self.window.proof.content_window_and_thread().1;
        let now = desk_step!(
            "uia.focus.binding.gui_thread",
            cerebellum_windows::gui_thread_windows(thread).map_err(|_| ReadError::Unreadable)
        )?;
        desk_note!(
            "uia.focus.binding.current",
            "hwndFocus={:?} hwndActive={:?}",
            now.focus,
            now.active
        );
        focus_check!("binding.same_focus", Ok(now.focus == Some(hwnd)));
        focus_check!(
            "binding.active_window",
            Ok(now.active.is_some_and(|active| {
                active == self.window.root.number || active == self.window.content()
            }))
        );
        Ok(())
    }

    pub fn find(&self, key: &ElementKey) -> ReadResult<UiaElementRef> {
        let mut budget = crate::app_state::source::READ_BOUND_ELEMENTS;
        let root = desk_step!(
            "uia.content_root.bind",
            self.uia.at_window(self.window.content())
        )?;
        let element = desk_step!(
            "uia.content_root.runtime_lookup",
            Search {
                wanted: |element: &UiaElementRef| {
                    self.contained(element)?;
                    let id = self.uia.runtime_id(element)?;
                    Ok(id.ok_or(ReadError::Unreadable)? == key.runtime_id)
                },
                child: |element: &UiaElementRef| Ok(self.uia.child(element)?),
                sibling: |element: &UiaElementRef| Ok(self.uia.sibling(element)?),
                skipped: None,
            }
            .run(root, &mut budget)
        )?;
        desk_step!(
            "uia.content_root.fingerprint",
            self.fingerprint(&element).and_then(|fingerprint| {
                (fingerprint == key.fingerprint)
                    .then_some(element)
                    .ok_or(ReadError::Gone)
            })
        )
    }

    pub fn tree(
        &self,
        root: &UiaElementRef,
        budget: &mut TreeBudget,
        values: bool,
    ) -> ReadResult<RawElement> {
        self.tree_inner(root, budget.max_depth, budget, values)
    }

    fn tree_inner(
        &self,
        element: &UiaElementRef,
        depth: usize,
        budget: &mut TreeBudget,
        values: bool,
    ) -> ReadResult<RawElement> {
        budget.remaining = budget.remaining.checked_sub(1).ok_or(ReadError::Bound)?;
        let node = self.node(element)?;
        let enabled = self.enabled(element)?;
        let (children, unreadable_children) = read_children(
            depth,
            budget,
            self.uia.child(element).map_err(ReadError::from),
            |child| Ok(self.uia.sibling(child)?),
            |child, depth, budget| self.tree_inner(child, depth, budget, values),
        )?;
        let candidate_value = values
            && matches!(
                node.role.as_str(),
                "AXTextField" | "AXTextArea" | "AXComboBox"
            );
        let value = if candidate_value {
            self.value(element)
                .ok()
                .flatten()
                .map_or(ElementValue::Absent, ElementValue::Text)
        } else {
            ElementValue::Absent
        };
        let value_settable = candidate_value
            && self
                .uia
                .patterns(element)
                .is_ok_and(|p| p.value_read_only == Some(false));
        let (menu_visible, offscreen) =
            menu_visibility(&node.role, || Ok(self.uia.offscreen(element)?))?;
        let title = (!node.token.name.is_empty()).then(|| node.token.name.clone());
        let role = Some(node.role.clone());
        Ok(RawElement {
            handle: node.handle(),
            role,
            title,
            value,
            value_settable,
            enabled,
            children,
            unreadable_children,
            menu_visible,
            subrole: None,
            description: None,
            value_description: None,
            selected: false,
            focused: false,
            offscreen,
            main_window: false,
            focused_window: false,
            expanded: None,
            closed_menu_children: 0,
            url: None,
        })
    }

    pub fn hit(&self, point: (f64, f64)) -> ReadResult<Option<ElementHandle>> {
        let Some(mut hit) = self.deepest_at(point)? else {
            return Ok(None);
        };
        let deepest = self.node(&hit)?;
        for _ in 0..MAX_PATH {
            let node = self.node(&hit)?;
            if node.hazard() || PressPattern::first(self.uia.patterns(&hit)?).is_some() {
                return Ok(Some(node.handle()));
            }
            if self.uia.same(&hit, &self.root)? {
                return Ok(Some(deepest.handle()));
            }
            hit = self.uia.parent(&hit)?.ok_or(ReadError::Unreadable)?;
        }
        Err(ReadError::Bound)
    }

    pub(super) fn deepest_at(&self, point: (f64, f64)) -> ReadResult<Option<UiaElementRef>> {
        let mut budget = crate::app_state::source::READ_BOUND_ELEMENTS;
        self.deepest(
            self.uia.at_window(self.window.content())?,
            point,
            MAX_PATH - 1,
            &mut budget,
        )
    }

    fn deepest(
        &self,
        element: UiaElementRef,
        point: (f64, f64),
        depth: usize,
        budget: &mut usize,
    ) -> ReadResult<Option<UiaElementRef>> {
        *budget = budget.checked_sub(1).ok_or(ReadError::Bound)?;
        self.contained(&element)?;
        let at_point =
            !self.uia.offscreen(&element)? && contains(self.uia.rectangle(&element)?, point);
        let mut next = self.uia.child(&element)?;
        let mut hit = None;
        // A provider's parent bounding rectangle need not enclose its children.
        // Inspect each branch rather than pruning away a possible deeper hit.
        while let Some(child) = next {
            next = self.uia.sibling(&child)?;
            if let Some(found) = self.deepest(
                child,
                point,
                depth.checked_sub(1).ok_or(ReadError::Bound)?,
                budget,
            )? {
                if hit.replace(found).is_some() {
                    return Err(ReadError::Unreadable);
                }
            }
        }
        Ok(hit.or_else(|| at_point.then_some(element)))
    }
}

/// A search for one element below a root.
///
/// `wanted` refuses an element that isn't provably the target app's. The search
/// then leaves out everything below that element and goes on beside it, as
/// `UiWindow::tree` does. A browser's window can hold a window of the browser's
/// graphics process, and one such element mustn't hide all the others. The
/// element that is found has passed `wanted`, and so has each one above it.
struct Search<W, C, S> {
    wanted: W,
    child: C,
    sibling: S,
    /// Why a part of the tree was left out.
    skipped: Option<ReadError>,
}

impl<W, C, S> Search<W, C, S> {
    /// `Gone` means that nothing left in the tree is the element. If a part of
    /// the tree was left out, the element may be in it, and the error says why
    /// that part was.
    fn run<T>(mut self, root: T, budget: &mut usize) -> ReadResult<T>
    where
        W: Fn(&T) -> ReadResult<bool>,
        C: Fn(&T) -> ReadResult<Option<T>>,
        S: Fn(&T) -> ReadResult<Option<T>>,
    {
        self.below(root, MAX_PATH - 1, budget)?
            .ok_or(self.skipped.unwrap_or(ReadError::Gone))
    }

    fn skip(&mut self, error: ReadError) -> ReadResult<()> {
        if error == ReadError::Bound {
            return Err(error);
        }
        recoverable(error)?;
        desk_note!("uia.content_root.search", "left out a subtree: {error:?}");
        // An element that vanished can't hold the wanted one any more, so any
        // other error explains a failed search better.
        if self
            .skipped
            .is_none_or(|earlier| earlier == ReadError::Gone)
        {
            self.skipped = Some(error);
        }
        Ok(())
    }

    fn below<T>(&mut self, element: T, depth: usize, budget: &mut usize) -> ReadResult<Option<T>>
    where
        W: Fn(&T) -> ReadResult<bool>,
        C: Fn(&T) -> ReadResult<Option<T>>,
        S: Fn(&T) -> ReadResult<Option<T>>,
    {
        *budget = budget.checked_sub(1).ok_or(ReadError::Bound)?;
        match (self.wanted)(&element) {
            Ok(true) => return Ok(Some(element)),
            Ok(false) => (),
            Err(error) => return self.skip(error).map(|()| None),
        }
        let mut next = (self.child)(&element);
        loop {
            let child = match next {
                Ok(Some(child)) => child,
                Ok(None) => return Ok(None),
                Err(error) => return self.skip(error).map(|()| None),
            };
            next = (self.sibling)(&child);
            let depth = depth.checked_sub(1).ok_or(ReadError::Bound)?;
            if let Some(found) = self.below(child, depth, budget)? {
                return Ok(Some(found));
            }
        }
    }
}

fn before_mutation<T>(
    confirm: impl FnOnce(&T) -> ReadResult<()>,
    prove_program: impl FnOnce() -> ReadResult<()>,
    read_lock: impl FnOnce() -> Option<bool>,
) -> impl FnOnce(&T) -> ReadResult<()> {
    move |found| {
        confirm(found)?;
        prove_program()?;
        // Read last, right before the action is sent: the person may have
        // locked the screen since the call was admitted, and UI Automation
        // still reaches a locked session's apps.
        match read_lock() {
            Some(false) => Ok(()),
            Some(true) => Err(ReadError::Locked),
            // If we can no longer verify a console session, use the same
            // refusal as the earlier default-desktop check.
            None => Err(ReadError::NotInspectable),
        }
    }
}

fn before_set_value<T>(
    confirm: impl FnOnce(&T) -> ReadResult<()>,
    prove_program: impl FnOnce() -> ReadResult<()>,
    read_lock: impl FnOnce() -> Option<bool>,
) -> impl FnOnce(&T, bool) -> ReadResult<()> {
    let before = before_mutation(confirm, prove_program, read_lock);
    move |found, read_only| {
        before(found)?;
        if read_only {
            return Err(ReadError::Unsupported);
        }
        Ok(())
    }
}

pub(super) trait FocusScope {
    type Ref;
    type Node;

    fn focused_element(&self) -> ReadResult<Option<Self::Ref>>;
    fn native_window(&self, element: &Self::Ref) -> ReadResult<Option<u32>>;
    fn at_window(&self, hwnd: u32) -> ReadResult<Self::Ref>;
    fn node(&self, element: &Self::Ref) -> ReadResult<Self::Node>;
    fn key(node: &Self::Node) -> &ElementKey;
    fn element_key(&self, element: &Self::Ref) -> ReadResult<ElementKey>;
    /// Prove that the element is in the bound window.
    fn under_root(&self, element: &Self::Ref) -> ReadResult<()>;
    fn is_root(&self, element: &Self::Ref) -> ReadResult<bool>;
    fn same(&self, left: &Self::Ref, right: &Self::Ref) -> ReadResult<bool>;
    fn focused_binding(&self, hwnd: u32) -> ReadResult<()>;
    /// The window that the app draws in. For most apps it is the bound window.
    fn content_window(&self) -> u32;
    /// Whether the element offers its text or a value.
    fn takes_text(&self, element: &Self::Ref) -> ReadResult<bool>;
}

impl FocusScope for UiWindow<'_> {
    type Ref = UiaElementRef;
    type Node = Node;

    fn focused_element(&self) -> ReadResult<Option<Self::Ref>> {
        Ok(self.uia.focused()?)
    }

    fn native_window(&self, element: &Self::Ref) -> ReadResult<Option<u32>> {
        Ok(self.uia.native_window(element)?)
    }

    fn at_window(&self, hwnd: u32) -> ReadResult<Self::Ref> {
        Ok(self.uia.at_window(hwnd)?)
    }

    fn node(&self, element: &Self::Ref) -> ReadResult<Node> {
        self.node(element)
    }

    fn key(node: &Node) -> &ElementKey {
        &node.token.key
    }

    fn element_key(&self, element: &Self::Ref) -> ReadResult<ElementKey> {
        self.element_key(element)
    }

    fn under_root(&self, element: &Self::Ref) -> ReadResult<()> {
        reaches_root(
            element,
            |element| Ok(self.uia.same(element, &self.root)?),
            |element| self.contained(element),
            |element| Ok(self.uia.parent(element)?),
        )
    }

    fn is_root(&self, element: &Self::Ref) -> ReadResult<bool> {
        Ok(self.uia.same(&self.root, element)?)
    }

    fn same(&self, left: &Self::Ref, right: &Self::Ref) -> ReadResult<bool> {
        Ok(self.uia.same(left, right)?)
    }

    fn focused_binding(&self, hwnd: u32) -> ReadResult<()> {
        self.focused_binding(hwnd)
    }

    fn content_window(&self) -> u32 {
        self.window.content()
    }

    fn takes_text(&self, element: &Self::Ref) -> ReadResult<bool> {
        Ok(self.uia.takes_text(element)?)
    }
}

/// Follow the parents of `element` up to the root, and check on the way that
/// each of them belongs to the app and its window.
///
/// Looking for the element from the root downwards proves the same, but it reads
/// everything before it: a whole web page for a field at its end. An input read
/// has no time for that.
fn reaches_root<T>(
    element: &T,
    is_root: impl Fn(&T) -> ReadResult<bool>,
    contained: impl Fn(&T) -> ReadResult<()>,
    parent: impl Fn(&T) -> ReadResult<Option<T>>,
) -> ReadResult<()> {
    contained(element)?;
    if is_root(element)? {
        return Ok(());
    }
    let mut above = parent(element)?;
    for _ in 0..MAX_ANCESTORS {
        let current = above.ok_or(ReadError::Unreadable)?;
        contained(&current)?;
        if is_root(&current)? {
            return Ok(());
        }
        above = parent(&current)?;
    }
    Err(ReadError::Bound)
}

/// The focused element, if it is the one with this key and in the bound window.
///
/// Most reads of one element ask about the field that has the focus. A search
/// reads everything before it, and misses a field that is nested deeply.
pub(super) fn focused_with_key<S: FocusScope>(scope: &S, key: &ElementKey) -> Option<S::Ref> {
    let focused = scope.focused_element().ok()??;
    let proven = scope
        .element_key(&focused)
        .is_ok_and(|focused| focused == *key)
        && scope.under_root(&focused).is_ok();
    proven.then_some(focused)
}

/// What UI Automation calls a window that says nothing of what it is for: a
/// window, a pane or a custom control.
const PLAIN_AREAS: [i32; 3] = [50032, 50033, 50025];

/// The window classes of text editors that say nothing of their text either, and
/// never show a password field. Scintilla is the editor in Notepad++.
const PLAIN_EDITORS: &[&str] = &["Scintilla"];

/// Whether all that is known of the focus is which window has it.
///
/// An app that draws its own fields can tell Windows nothing about them. Then its
/// window has the focus, as in a Java program, or a window inside that one, as in
/// a Tk program. A window is never a password field, but the field drawn in it
/// can be one.
pub(super) fn is_bare_window<S: FocusScope>(scope: &S, element: &S::Ref) -> ReadResult<bool> {
    let window = scope.native_window(element)?;
    let is_plain = if scope.is_root(element)? || window == Some(scope.content_window()) {
        true
    } else if window.is_some() {
        let kind = scope.element_key(element)?.fingerprint;
        PLAIN_AREAS.contains(&kind.control_type)
            && !PLAIN_EDITORS.contains(&kind.class_name.as_str())
    } else {
        false
    };
    Ok(is_plain && !scope.takes_text(element)?)
}

/// What UI Automation says about the focus while `hwnd` has it.
enum FocusCandidate<R, N> {
    /// The focused element, proven to be in the window.
    Proven(R, N),
    /// The focused element couldn't be read, or isn't in the window.
    Refused(ReadError),
    /// UI Automation names another native window than Windows does.
    OtherWindow,
    /// UI Automation names no focused element.
    Nothing,
}

/// The focused element when it may get input, a proven one or an error.
///
/// Apps that draw their own controls, such as browsers and Electron apps, have
/// fields without a window of their own. If such a field can't be read, the
/// window around it says nothing about it: a window is never a password field,
/// so it would let text into one.
fn focus_for_input<S: FocusScope>(scope: &S, hwnd: u32) -> ReadResult<(S::Ref, S::Node)> {
    let refusal = match focus_candidate(scope, hwnd).map_err(too_deep_to_prove)? {
        FocusCandidate::Proven(element, node) => return Ok((element, node)),
        // These end the whole read, so the caller has to see which one it was.
        FocusCandidate::Refused(error) if recoverable(error).is_err() => error,
        _ => ReadError::Unreadable,
    };
    desk_note!(
        "uia.focus.route",
        "fallback=false reason=refused_for_input error={refusal:?}"
    );
    Err(refusal)
}

/// The focused element, or the window with the focus when no element is proven.
///
/// This is for showing the app and for noticing that its focus moved. Nothing
/// may be typed or pressed on its word: the window can stand for any field in
/// it, a password field included. Two fields that can't be proven also look the
/// same here, so a move between them goes unnoticed.
fn focus_or_window<S: FocusScope>(scope: &S, hwnd: u32) -> ReadResult<S::Node> {
    let _reason = match focus_candidate(scope, hwnd)? {
        FocusCandidate::Proven(_, node) => return Ok(node),
        FocusCandidate::Refused(_error) => {
            desk_note!(
                "uia.focus.route",
                "fallback=true reason=virtual_refused error={_error:?}"
            );
            return native_focus(scope, hwnd, &scope.at_window(hwnd)?);
        }
        FocusCandidate::OtherWindow => "other_native_hwnd",
        FocusCandidate::Nothing => "no_focused_element",
    };
    desk_note!(
        "uia.focus.route",
        "virtual_candidate=false fallback=true reason={_reason}"
    );
    native_focus(scope, hwnd, &scope.at_window(hwnd)?)
}

fn focus_candidate<S: FocusScope>(
    scope: &S,
    hwnd: u32,
) -> ReadResult<FocusCandidate<S::Ref, S::Node>> {
    check_focus_binding(scope, hwnd, "initial")?;
    let Some(focused) = desk_step!("uia.focus.get_focused_element", scope.focused_element())?
    else {
        return Ok(FocusCandidate::Nothing);
    };
    match desk_step!("uia.focus.candidate_hwnd", scope.native_window(&focused))? {
        Some(native) if native == hwnd => {
            desk_note!(
                "uia.focus.route",
                "virtual_candidate=false fallback=false reason=native_focused_element"
            );
            let node = native_focus(scope, hwnd, &focused)?;
            Ok(FocusCandidate::Proven(focused, node))
        }
        Some(_) => Ok(FocusCandidate::OtherWindow),
        None => {
            desk_note!("uia.focus.candidate", "virtual_candidate=true");
            Ok(match virtual_focus(scope, &focused, hwnd) {
                Ok(node) => {
                    desk_note!("uia.focus.route", "fallback=false reason=virtual_accepted");
                    FocusCandidate::Proven(focused, node)
                }
                Err(error) => FocusCandidate::Refused(error),
            })
        }
    }
}

/// Read `found` as the native window that has the focus.
fn native_focus<S: FocusScope>(scope: &S, hwnd: u32, found: &S::Ref) -> ReadResult<S::Node> {
    focus_check!(
        "native.same_hwnd",
        scope
            .native_window(found)
            .map(|native| native == Some(hwnd))
    );
    let node = desk_step!("uia.focus.native.node", scope.node(found))?;
    desk_step!("uia.focus.native.under_root", scope.under_root(found))?;
    check_focus_binding(scope, hwnd, "native_recheck")?;
    Ok(node)
}

fn check_focus_binding<S: FocusScope>(scope: &S, hwnd: u32, _phase: &str) -> ReadResult<()> {
    let result = scope.focused_binding(hwnd);
    desk_note!(
        "uia.focus.binding",
        "phase={_phase} hwndFocus={hwnd} in_scope={} result={result:?}",
        result.is_ok()
    );
    result
}

fn virtual_focus<S: FocusScope>(scope: &S, candidate: &S::Ref, hwnd: u32) -> ReadResult<S::Node> {
    // Global UIA focus can name an HWND-less element in another window, even
    // in the same process. Read its node only after proving where it is.
    let key = desk_step!(
        "uia.focus.virtual.candidate_key",
        scope.element_key(candidate)
    )?;
    desk_note!(
        "uia.focus.virtual.runtime_id",
        "runtime_id={:?}",
        key.runtime_id
    );
    desk_step!("uia.focus.virtual.under_root", scope.under_root(candidate))?;
    focus_check!(
        "virtual.not_root",
        scope.is_root(candidate).map(|root| !root)
    );
    let node = desk_step!("uia.focus.virtual.node", scope.node(candidate))?;
    // UIA focus can move between virtual elements without changing hwndFocus.
    let now = desk_step!(
        "uia.focus.virtual.current_focus",
        scope
            .focused_element()
            .and_then(|now| now.ok_or(ReadError::Gone))
    )?;
    focus_check!("virtual.same_node_key", Ok(S::key(&node) == &key));
    focus_check!(
        "virtual.current_has_no_hwnd",
        scope.native_window(&now).map(|native| native.is_none())
    );
    focus_check!("virtual.same_current_element", scope.same(candidate, &now));
    focus_check!(
        "virtual.same_current_key",
        scope.element_key(&now).map(|current| current == key)
    );
    check_focus_binding(scope, hwnd, "virtual_recheck")?;
    Ok(node)
}

/// An input read that meets `Bound` reports a text that is too long to find the
/// caret in. A field nested too deeply to be proven has to say something else:
/// it can't be read.
fn too_deep_to_prove(error: ReadError) -> ReadError {
    match error {
        ReadError::Bound => ReadError::Unreadable,
        other => other,
    }
}

fn menu_visibility(
    role: &str,
    offscreen: impl FnOnce() -> ReadResult<bool>,
) -> ReadResult<(bool, bool)> {
    // The scoped reading already checks visibility for menus, not for other
    // elements. Don't add a UI Automation call for every element in the tree.
    if matches!(role, "AXMenu" | "AXMenuBar") {
        let offscreen = offscreen()?;
        Ok((!offscreen, offscreen))
    } else {
        Ok((false, false))
    }
}

fn recoverable(error: ReadError) -> ReadResult<()> {
    match error {
        ReadError::Replaced | ReadError::Deadline | ReadError::Permission => Err(error),
        _ => Ok(()),
    }
}

fn read_children<T>(
    depth: usize,
    budget: &mut TreeBudget,
    first: ReadResult<Option<T>>,
    mut sibling: impl FnMut(&T) -> ReadResult<Option<T>>,
    mut read: impl FnMut(&T, usize, &mut TreeBudget) -> ReadResult<RawElement>,
) -> ReadResult<(Vec<RawElement>, usize)> {
    let mut children = Vec::new();
    let mut unreadable = 0;
    let mut next = first;
    loop {
        let child = match next {
            Ok(Some(child)) => child,
            Ok(None) => break,
            Err(error) => {
                recoverable(error)?;
                desk_note!(
                    "uia.tree.unreadable",
                    "phase=child_navigation error={error:?}"
                );
                unreadable += 1;
                break;
            }
        };
        if budget.stops_child(depth) {
            desk_note!(
                "uia.tree.unreadable",
                "phase=budget depth={depth} remaining_elements={}",
                budget.remaining
            );
            unreadable += 1;
            break;
        }
        match read(&child, depth - 1, budget) {
            Ok(child) => children.push(child),
            Err(error) => {
                recoverable(error)?;
                desk_note!("uia.tree.unreadable", "phase=child_read error={error:?}");
                unreadable += 1;
            }
        }
        next = sibling(&child);
    }
    Ok((children, unreadable))
}
