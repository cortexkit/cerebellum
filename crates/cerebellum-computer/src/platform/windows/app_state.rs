//! Windows application state and addressed actions. AppStateSessions assigns the public element IDs.

use crate::app_state::handover::Handover;
use crate::app_state::source::*;
use crate::platform::ProcessGrant;
#[cfg(not(test))]
use cerebellum_windows::with_scoped_uia;
use cerebellum_windows::{
    foreground_window_number, window_identity_facts, with_scoped_uia_while,
    AccessibilityReadFailure, RetainedProcessHandle, ScopedUia,
};
use std::{
    any::Any,
    collections::{hash_map::DefaultHasher, BTreeMap},
    hash::{Hash, Hasher},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use self::{
    uia::{TreeBudget, UiWindow},
    windows::*,
};
use super::identity::{
    frame_proof, frame_target_pid, identity_inventory, running_list, FrameProof, IdentityInventory,
    LiveIdentity, Principal, IDENTITY_BOUND,
};
use super::launch::{script_host, LaunchInventory};
use super::person_input::PersonInputWatch;

mod actions;
mod package_names;
mod uia;
mod wait;
pub(super) mod windows;
pub use wait::WindowsAppStatePoller;

#[cfg(test)]
mod tests;
#[cfg(test)]
use tests::with_scoped_uia;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadError {
    Gone,
    Replaced,
    Permission,
    NotInspectable,
    Deadline,
    Bound,
    Unsupported,
    Unreadable,
    /// The console session is locked, or its lock state could not be read,
    /// right before an action would have been sent.
    Locked,
}

type ReadResult<T> = Result<T, ReadError>;

/// The refusal word an action that met a locked screen at dispatch carries.
pub const SCREEN_LOCKED: &str = "screen_locked";

/// The running instances of an app that is about to be opened.
///
/// A window whose program couldn't be read doesn't count. If it is the app, for
/// example as administrator, a second instance starts, which can be used.
fn instances_for_principal(
    inventory: IdentityInventory,
    principal: &Principal,
    blocked: fn(&LiveIdentity) -> bool,
) -> Result<Vec<RunningAppInstance>, AppStateReadError> {
    let mut instances = Vec::new();
    for app in inventory
        .apps
        .into_iter()
        .filter(|app| &app.identity.principal == principal)
    {
        // Do not mistake a blocked instance for an absent one or make its sibling unique.
        if blocked(&app.identity) || script_host(&app.identity.image_path, &app.identity.principal)
        {
            return Err(AppStateReadError::Unreadable);
        }
        instances.push(RunningAppInstance {
            process: app.identity.grant(app.pid),
            executable_path: app.identity.image_path,
        });
    }
    Ok(instances)
}

impl From<AccessibilityReadFailure> for ReadError {
    fn from(value: AccessibilityReadFailure) -> Self {
        match value {
            AccessibilityReadFailure::TargetGone => Self::Gone,
            AccessibilityReadFailure::TargetReplaced => Self::Replaced,
            AccessibilityReadFailure::PermissionRequired => Self::Permission,
            AccessibilityReadFailure::TargetNotInspectable => Self::NotInspectable,
            AccessibilityReadFailure::RetryableDeadlineExceeded => Self::Deadline,
            AccessibilityReadFailure::TreeExceedsBound => Self::Bound,
            _ => Self::Unreadable,
        }
    }
}

impl From<ReadError> for AppStateReadError {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Gone | ReadError::Replaced => Self::TargetGone,
            ReadError::Permission => Self::AccessibilityNotPermitted,
            _ => Self::Unreadable,
        }
    }
}

impl From<ReadError> for ElementReadError {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Gone | ReadError::Replaced => Self::Gone,
            _ => Self::Unreadable,
        }
    }
}

impl From<ReadError> for ElementActionError {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Gone | ReadError::Replaced => Self::Gone,
            ReadError::Permission | ReadError::NotInspectable => Self::NotPermitted,
            ReadError::Unsupported => Self::Unsupported,
            ReadError::Locked => Self::PlatformRefused(SCREEN_LOCKED),
            _ => Self::Failed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Fingerprint {
    control_type: i32,
    automation_id: String,
    class_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ElementKey {
    pid: u32,
    generation: u64,
    hwnd: u32,
    runtime_id: Vec<i32>,
    fingerprint: Fingerprint,
}

#[derive(Clone, Debug)]
struct Element {
    key: ElementKey,
    proof: FrameProof,
    // A title can change without changing the underlying element.
    name: String,
}

impl ElementToken for Element {
    fn same_element(&self, other: &dyn ElementToken) -> bool {
        other
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|other| self.key == other.key && self.proof == other.proof)
    }

    fn identity_hash(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.key.hash(&mut hasher);
        hasher.finish()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn uses_windows_menu_titles(&self) -> bool {
        true
    }
}

fn element_token(handle: &ElementHandle) -> ReadResult<&Element> {
    handle.as_any().downcast_ref().ok_or(ReadError::Gone)
}

fn grant_generation(target: &ProcessGrant) -> ReadResult<u64> {
    target
        .process_generation_evidence
        .parse()
        .map_err(|_| ReadError::Unreadable)
}

fn operation<T: Send + 'static>(
    pid: u32,
    generation: u64,
    end: Instant,
    work: impl FnOnce(&ScopedUia, &RetainedProcessHandle) -> ReadResult<T> + Send + 'static,
) -> ReadResult<T> {
    operation_while(pid, generation, end, None, work)
}

fn operation_while<T: Send + 'static>(
    pid: u32,
    generation: u64,
    end: Instant,
    stop: Option<&dyn Fn() -> bool>,
    work: impl FnOnce(&ScopedUia, &RetainedProcessHandle) -> ReadResult<T> + Send + 'static,
) -> ReadResult<T> {
    require_default_desktop()?;
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    let trace = cerebellum_windows::desk_trace::Context::capture();
    let read = move |uia: &ScopedUia| {
        let run = || {
            let process = retain(pid, generation)?;
            let result = work(uia, &process)?;
            current(&process, generation)?;
            if !is_default_desktop() {
                return Err(ReadError::NotInspectable);
            }
            Ok(result)
        };
        // Carry the diagnostic scope across the thread boundary to the UIA worker.
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        if let Some(trace) = trace {
            return trace.run(run);
        }
        run()
    };
    match stop {
        Some(stop) => with_scoped_uia_while(pid, generation, end, Some(stop), read),
        None => with_scoped_uia(pid, generation, end, read),
    }
}

pub(super) struct InputFocus {
    pub element: ElementHandle,
    pub caret: Option<(usize, usize)>,
}

/// What a read of the focus is for.
pub(super) struct FocusRead {
    /// Read where the caret is, in a text of at most this many UTF-16 units.
    pub caret_limit: Option<u32>,
    /// The input can enter text, so it needs a field that says what it is.
    pub enters_text: bool,
    /// Check that the input still went to the same window. Do this on the
    /// worker so that a slow check cannot hold up an interrupted wait.
    pub recheck: Option<Box<dyn FnOnce() -> bool + Send>>,
}

/// Resolve live Windows UI Automation focus inside the bound HWND. A
/// protected or unclassifiable element never supplies document text.
pub(super) fn input_focus(
    pid: u32,
    generation: u64,
    hwnd: u32,
    proof: FrameProof,
    read: FocusRead,
    end: Instant,
    stop: Option<&dyn Fn() -> bool>,
) -> ReadResult<InputFocus> {
    operation_while(pid, generation, end, stop, move |uia, process| {
        let window = bound_window(process, pid, hwnd, end)?
            .filter(|candidate| candidate.proof == proof)
            .ok_or(ReadError::Gone)?;
        let (_, thread) = window.proof.content_window_and_thread();
        let native =
            cerebellum_windows::gui_thread_windows(thread).map_err(|_| ReadError::Unreadable)?;
        let scope = UiWindow::new(uia, process, pid, generation, &window, end)?;
        let (found, element) = scope.focus_for_input(native.focus.ok_or(ReadError::Unreadable)?)?;
        if read.enters_text && uia::is_bare_window(&scope, &found)? {
            cerebellum_windows::desk_note!("uia.focus.route", "bare_window=true");
            return Err(ReadError::Unreadable);
        }
        let caret = scope.input_selection(&found, read.caret_limit)?;
        scope.confirm()?;
        if cerebellum_windows::gui_thread_windows(thread)
            .is_ok_and(|current| current.focus == native.focus && current.active == native.active)
        {
            if read.recheck.is_some_and(|recheck| !recheck()) {
                return Err(ReadError::NotInspectable);
            }
            Ok(InputFocus { element, caret })
        } else {
            Err(ReadError::Unreadable)
        }
    })
}

/// Check both paths in one bounded live UIA read, never from a prior image or
/// the pressable ancestor substituted by the background press hit test.
pub(super) fn pointer_safe(
    target: &ProcessGrant,
    hwnd: u32,
    proof: FrameProof,
    point: (i32, i32),
    end: Instant,
) -> ReadResult<()> {
    let (pid, generation) = (target.pid, grant_generation(target)?);
    operation(pid, generation, end, move |uia, process| {
        let reading = windows(process, pid, end)?;
        if reading.unreadable != 0 {
            return Err(ReadError::Unreadable);
        }
        let window = reading
            .eligible
            .iter()
            .find(|w| w.root.number == hwnd && w.proof == proof)
            .ok_or(ReadError::Gone)?;
        let point = (f64::from(point.0), f64::from(point.1));
        if !contains(window.state.bounds, point) {
            return Err(ReadError::Unreadable);
        }
        let scope = UiWindow::new(uia, process, pid, generation, window, end)?;
        let hit = scope.deepest_at(point)?.ok_or(ReadError::Unreadable)?;
        if !scope.safe_path(&hit)? {
            return Err(ReadError::Unsupported);
        }
        let active = active_window(&reading)?;
        if let Some((window, native)) = active {
            let focused_scope = UiWindow::new(uia, process, pid, generation, window, end)?;
            // Without a focus in the window there is no field to protect.
            if let Some(hwnd) = native.focus {
                let (found, _) = focused_scope.focus_for_input(hwnd)?;
                if !focused_scope.safe_path(&found)? {
                    return Err(ReadError::Unsupported);
                }
            }
            focused_scope.confirm()?;
        }
        if active_window(&reading)?.map(|(w, info)| (w.root.number, info))
            != active.map(|(w, info)| (w.root.number, info))
        {
            return Err(ReadError::Unreadable);
        }
        scope.confirm()
    })
}

#[derive(Clone)]
pub struct WindowsAppStateSource {
    cache: Arc<Mutex<WindowCache>>,
    app_blocked: fn(&LiveIdentity) -> bool,
    launch: Option<LaunchInventory>,
    person_input: Option<Arc<PersonInputWatch>>,
}

#[derive(Default)]
struct WindowCache {
    trees: BTreeMap<u32, CachedTree>,
    serial: u64,
}

struct CachedTree {
    pid: u32,
    generation: u64,
    serial: u64,
    root: RawElement,
}

impl WindowCache {
    fn replace(&mut self, pid: u32, generation: u64, roots: &[RawElement]) {
        self.trees.retain(|_, cached| cached.pid != pid);
        self.serial = self.serial.wrapping_add(1);
        for root in roots {
            if let Ok(element) = element_token(&root.handle) {
                self.trees.insert(
                    element.key.hwnd,
                    CachedTree {
                        pid,
                        generation,
                        serial: self.serial,
                        root: root.clone(),
                    },
                );
            }
        }
        while self.trees.len() > 64 {
            let oldest = self
                .trees
                .iter()
                .min_by_key(|(_, entry)| entry.serial)
                .map(|(hwnd, _)| *hwnd);
            if let Some(oldest) = oldest {
                self.trees.remove(&oldest);
            }
        }
    }
}

impl WindowsAppStateSource {
    /// Exclude applications reserved for the operator from running-app listings.
    pub fn new(app_blocked: fn(&LiveIdentity) -> bool) -> Self {
        Self {
            cache: Arc::default(),
            app_blocked,
            launch: None,
            person_input: None,
        }
    }

    /// Start the inventory verifier after the serving layer admits launch.
    pub fn with_launch_inventory(
        mut self,
        name_blocked: fn(&str) -> bool,
    ) -> std::io::Result<Self> {
        self.launch = Some(LaunchInventory::start(name_blocked)?);
        Ok(self)
    }

    /// Start watching for the person's keyboard and mouse input. Touch and pen
    /// input isn't seen directly: it counts as a gap in the watch. Call this
    /// only in a build whose release keys admit input to the front app, and
    /// only when the startup check found that input can be observed.
    ///
    /// `desktop_changed` runs on the watch's thread whenever the session is
    /// unlocked or another desktop or window comes to the front. It may only
    /// wake someone, because the person's input isn't heard while it runs.
    pub fn with_person_input_watch(mut self, desktop_changed: impl Fn() + Send + 'static) -> Self {
        self.person_input = PersonInputWatch::start(Box::new(desktop_changed)).map(Arc::new);
        self
    }
    /// Test the same client setup used for reads, without opening an application window.
    pub fn client_available() -> bool {
        with_scoped_uia(
            std::process::id(),
            0,
            Instant::now() + Duration::from_secs(1),
            |_| Ok::<_, AccessibilityReadFailure>(()),
        )
        .is_ok()
    }

    fn with_element<T: Send + 'static>(
        &self,
        element: &ElementHandle,
        end: Instant,
        read: impl FnOnce(&UiWindow<'_>, &cerebellum_windows::UiaElementRef) -> ReadResult<T>
            + Send
            + 'static,
    ) -> ReadResult<T> {
        let element = element_token(element)?.clone();
        let ElementKey {
            pid,
            generation,
            hwnd,
            ..
        } = element.key;
        operation(pid, generation, end, move |uia, process| {
            let window = bound_window(process, pid, hwnd, end)?.ok_or(ReadError::Gone)?;
            if element.proof != window.proof {
                return Err(ReadError::Gone);
            }
            let scope = UiWindow::new(uia, process, pid, generation, &window, end)?;
            let found = match uia::focused_with_key(&scope, &element.key) {
                Some(focused) => focused,
                None => scope.find(&element.key)?,
            };
            let result = read(&scope, &found)?;
            scope.confirm()?;
            Ok(result)
        })
    }

    /// Act on an element. The checks after `act` still run, but `Handover`
    /// decides what their errors mean once the application has the action.
    fn act_on_element(
        &self,
        element: &ElementHandle,
        act: impl FnOnce(&UiWindow<'_>, &cerebellum_windows::UiaElementRef, &Handover) -> ReadResult<()>
            + Send
            + 'static,
    ) -> Result<(), ElementActionError> {
        Handover::act(|handover| {
            let handover = handover.clone();
            self.with_element(element, read_deadline(), move |ui, found| {
                act(ui, found, &handover)
            })
            .map_err(actions::mutation_error)
        })
    }

    fn read_forest(
        &self,
        grant: &ProcessGrant,
        bounds: ReadBounds,
        end: Instant,
        values: bool,
    ) -> ReadResult<RawAppState> {
        let generation = grant_generation(grant)?;
        let pid = grant.pid;
        let raw = operation(pid, generation, end, move |uia, process| {
            let windows = windows(process, pid, end)?;
            let active = values
                .then(|| {
                    cerebellum_windows::desk_step!(
                        "uia.focus.active_window",
                        active_window(&windows)
                    )
                    .ok()
                    .flatten()
                })
                .flatten();
            cerebellum_windows::desk_note!(
                "uia.focus.active_selection",
                "values={values} unreadable_windows={} active_in_scope={} hwndFocus={:?}",
                windows.unreadable,
                active.is_some(),
                active.and_then(|(_, info)| info.focus)
            );
            let mut focused = None;
            let mut budget = TreeBudget::new(bounds);
            let mut raw = collect_forest(
                windows.unreadable,
                bounds.max_elements,
                windows.eligible.iter().map(|window| {
                    let scope = UiWindow::new(uia, process, pid, generation, window, end)?;
                    let mut root = scope.tree(scope.root(), &mut budget, values)?;
                    let is_active =
                        active.is_some_and(|(active, _)| active.root.number == window.root.number);
                    root.focused_window = is_active;
                    let focus = active.filter(|_| is_active).and_then(|(_, info)| {
                        cerebellum_windows::desk_step!(
                            "uia.focus.tree_resolution",
                            scope.focus_or_window(info.focus)
                        )
                        .ok()
                        .flatten()
                    });
                    scope.confirm()?;
                    if is_active {
                        focused = focus;
                    }
                    Ok(root)
                }),
            )?;
            raw.limits_hit.merge(budget.limits_hit);
            cerebellum_windows::desk_note!(
                "uia.tree.forest",
                "unreadable_subtrees={} read_bound_reached={}",
                raw.unreadable_subtrees,
                raw.limits_hit.any()
            );
            raw.focused = focused;
            Ok(raw)
        })?;
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.replace(pid, generation, &raw.roots);
        // The readback is assembled from the entries for this exact observation.
        // A retained element never uses these snapshots as evidence of current facts.
        let roots = raw
            .roots
            .iter()
            .filter_map(|root| {
                let hwnd = element_token(&root.handle).ok()?.key.hwnd;
                cache
                    .trees
                    .get(&hwnd)
                    .filter(|entry| entry.generation == generation)
                    .map(|entry| entry.root.clone())
                    .or_else(|| Some(root.clone()))
            })
            .collect();
        Ok(RawAppState { roots, ..raw })
    }
}

fn collect_forest(
    unreadable_windows: usize,
    max_elements: usize,
    trees: impl IntoIterator<Item = ReadResult<RawElement>>,
) -> ReadResult<RawAppState> {
    let mut raw = RawAppState {
        roots: Vec::new(),
        focused: None,
        unreadable_subtrees: unreadable_windows,
        limits_hit: ReadLimitsHit::default(),
    };
    for tree in trees {
        match tree {
            Ok(root) => {
                raw.unreadable_subtrees += unreadable_children(&root);
                raw.roots.push(root);
            }
            Err(ReadError::Bound) => {
                raw.limits_hit.elements = Some(max_elements);
                break;
            }
            Err(ReadError::Deadline) if !raw.roots.is_empty() => {
                raw.limits_hit.time = true;
                break;
            }
            Err(
                error @ (ReadError::Deadline
                | ReadError::Gone
                | ReadError::Replaced
                | ReadError::Permission),
            ) => {
                return Err(error);
            }
            Err(_error) => {
                cerebellum_windows::desk_note!(
                    "uia.tree.unreadable",
                    "phase=window error={_error:?}"
                );
                raw.unreadable_subtrees += 1;
            }
        }
    }
    Ok(raw)
}

fn unreadable_children(root: &RawElement) -> usize {
    root.unreadable_children + root.children.iter().map(unreadable_children).sum::<usize>()
}

/// Which focus [`focused_mark`] reads beside the window.
#[derive(Clone, Copy)]
enum MarkFocus {
    /// None at all.
    WindowOnly,
    /// The element that would get keys. Without a proven one it is an error.
    ForInput,
    /// The element, or its window when it can't be proven. It only shows whether
    /// the focus moved and must never decide where input goes.
    OrWindow,
}

fn focused_mark(
    target: &ProcessGrant,
    read_focus: MarkFocus,
    end: Instant,
) -> ReadResult<Option<(WindowMark, Option<ElementHandle>)>> {
    let (pid, generation) = (target.pid, grant_generation(target)?);
    operation(pid, generation, end, move |uia, process| {
        let windows = windows(process, pid, end)?;
        let Some((active, info)) = active_window(&windows)? else {
            return Ok(None);
        };
        let ui = UiWindow::new(uia, process, pid, generation, active, end)?;
        let mark = WindowMark {
            handle: ui.node(ui.root())?.handle(),
            title: Some(active.root.title.clone()).filter(|title| !title.is_empty()),
        };
        let focus = match read_focus {
            MarkFocus::WindowOnly => None,
            MarkFocus::ForInput => info
                .focus
                .map(|hwnd| ui.focus_for_input(hwnd).map(|(_, focus)| focus))
                .transpose()?,
            MarkFocus::OrWindow => ui.focus_or_window(info.focus)?,
        };
        let now = active_window(&windows)?;
        if !now.is_some_and(|(window, current)| {
            window.root.number == active.root.number && current == info
        }) {
            return Err(ReadError::Unreadable);
        }
        ui.confirm()?;
        Ok(Some((mark, focus)))
    })
}

fn bound_hit(
    pid: u32,
    generation: u64,
    point: (f64, f64),
) -> ReadResult<Option<(ElementHandle, Option<u32>)>> {
    let end = Instant::now() + ReadBounds::default().timeout;
    operation(pid, generation, end, move |uia, process| {
        let windows = windows(process, pid, end)?;
        if windows.unreadable != 0 {
            return Err(ReadError::Unreadable);
        }
        let candidates: BTreeMap<_, _> = windows
            .eligible
            .iter()
            .filter(|window| contains(window.state.bounds, point))
            .map(|window| (window.root.number, window))
            .collect();
        if candidates.is_empty() {
            return Ok(None);
        }
        let order = cerebellum_windows::desktop_z_order().map_err(|_| ReadError::Unreadable)?;
        let mut ordered = order.iter().filter_map(|id| candidates.get(id));
        let window = ordered.next().ok_or(ReadError::Unreadable)?;
        if ordered.count() + 1 != candidates.len() {
            return Err(ReadError::Unreadable);
        }
        let ui = UiWindow::new(uia, process, pid, generation, window, end)?;
        let result = ui.hit(point)?;
        ui.confirm()?;
        Ok(result.map(|element| (element, Some(pid))))
    })
}

fn read_foreground_pid() -> Option<u32> {
    if !is_default_desktop() {
        return None;
    }
    let end = Instant::now() + IDENTITY_BOUND;
    let hwnd = foreground_window_number()?;
    let root = window_identity_facts(hwnd).ok()?;
    let pid = frame_target_pid(&root, end).ok()?;
    // CortexKit's desktop app, Alfonso, grants other programs only these two rights
    // (`subc_os::windows_acl::restrict_current_process`), and it must be recognized
    // when it is in front.
    let process = cerebellum_windows::retain_process_handle_for_image(pid).ok()?;
    frame_proof(&process, pid, hwnd, end).ok().flatten()?;
    (foreground_window_number()? == hwnd).then_some(pid)
}

impl AppStateSource for WindowsAppStateSource {
    fn read_app_state(
        &self,
        target: &ProcessGrant,
        bounds: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        Ok(self.read_forest(target, bounds, Instant::now() + bounds.timeout, true)?)
    }

    fn read_element_state(
        &self,
        target: &ProcessGrant,
        element: &ElementHandle,
        bounds: ReadBounds,
        _expand_menus: bool,
    ) -> Result<RawAppState, ElementReadError> {
        let token = element_token(element)?;
        if token.key.pid != target.pid || token.key.generation != grant_generation(target)? {
            return Err(ElementReadError::Gone);
        }
        let result = self.with_element(
            element,
            Instant::now() + bounds.timeout,
            move |scope, found| {
                let mut budget = TreeBudget::new(bounds);
                let root = scope.tree(found, &mut budget, true)?;
                Ok((root, budget.limits_hit))
            },
        );
        match result {
            Ok((root, limits_hit)) => Ok(RawAppState {
                unreadable_subtrees: unreadable_children(&root),
                roots: vec![root],
                focused: None,
                limits_hit,
            }),
            Err(ReadError::Deadline) => Ok(RawAppState {
                unreadable_subtrees: 1,
                roots: Vec::new(),
                focused: None,
                limits_hit: ReadLimitsHit {
                    time: true,
                    ..Default::default()
                },
            }),
            Err(error) => Err(error.into()),
        }
    }

    fn element_facts(&self, element: &ElementHandle) -> Result<ElementFacts, ElementActionError> {
        Ok(self.with_element(element, read_deadline(), |ui, found| ui.facts(found))?)
    }

    fn element_parent(
        &self,
        element: &ElementHandle,
    ) -> Result<Option<ElementHandle>, ElementActionError> {
        Ok(self.with_element(element, read_deadline(), |ui, found| ui.parent(found))?)
    }

    fn element_enabled(&self, element: &ElementHandle) -> Option<bool> {
        self.with_element(element, read_deadline(), |ui, found| ui.enabled(found))
            .ok()
    }

    fn press(&self, element: &ElementHandle) -> Result<(), ElementActionError> {
        let key = element_token(element)?.key.clone();
        self.act_on_element(element, move |ui, found, handover| {
            ui.press(found, &key, handover)
        })
    }

    fn write_text(
        &self,
        element: &ElementHandle,
        attribute: TextAttribute,
        text: &str,
    ) -> Result<(), ElementActionError> {
        if !matches!(attribute, TextAttribute::Value) {
            return Err(ElementActionError::Unsupported);
        }
        let text = text.to_owned();
        let key = element_token(element)?.key.clone();
        self.act_on_element(element, move |ui, _, handover| {
            ui.set_value(&key, &text, handover)
        })
    }

    fn focused_window(
        &self,
        target: &ProcessGrant,
    ) -> Result<Option<WindowMark>, ElementActionError> {
        Ok(focused_mark(target, MarkFocus::WindowOnly, read_deadline())?.map(|(window, _)| window))
    }

    fn focused_element(
        &self,
        target: &ProcessGrant,
    ) -> Result<Option<ElementHandle>, ElementActionError> {
        Ok(
            focused_mark(target, MarkFocus::ForInput, read_deadline())?
                .and_then(|(_, focus)| focus),
        )
    }

    fn focused_element_or_window(
        &self,
        target: &ProcessGrant,
    ) -> Result<Option<ElementHandle>, ElementActionError> {
        Ok(
            focused_mark(target, MarkFocus::OrWindow, read_deadline())?
                .and_then(|(_, focus)| focus),
        )
    }

    fn text_value(&self, element: &ElementHandle) -> Result<Option<String>, ElementActionError> {
        Ok(self.with_element(element, read_deadline(), |ui, found| ui.value(found))?)
    }

    fn toggle_value(
        &self,
        _: &ProcessGrant,
        element: &ElementHandle,
        timeout: Duration,
    ) -> Option<bool> {
        self.with_element(element, Instant::now() + timeout, |ui, found| {
            ui.toggle_value(found)
        })
        .ok()
        .flatten()
    }

    fn selected_range(
        &self,
        element: &ElementHandle,
    ) -> Result<Option<(usize, usize)>, ElementActionError> {
        Ok(self.with_element(element, read_deadline(), |ui, found| {
            ui.selected_range(found)
        })?)
    }

    fn element_at(
        &self,
        scope: HitScope,
        point: (f64, f64),
    ) -> Result<Option<(ElementHandle, Option<u32>)>, ElementActionError> {
        let HitScope::Application { pid } = scope else {
            return Err(ElementActionError::UnsupportedOnPlatform);
        };
        let generation = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .trees
            .values()
            .find(|tree| tree.pid == pid)
            .map(|tree| tree.generation)
            .ok_or(ElementActionError::Gone)?;
        Ok(bound_hit(pid, generation, point)?)
    }

    fn element_at_for_target(
        &self,
        target: &ProcessGrant,
        point: (f64, f64),
    ) -> Result<Option<(ElementHandle, Option<u32>)>, ElementActionError> {
        Ok(bound_hit(target.pid, grant_generation(target)?, point)?)
    }

    fn cursor_position(&self) -> Option<(f64, f64)> {
        if !is_default_desktop() {
            return None;
        }
        cerebellum_windows::cursor_position()
            .ok()
            .map(|(x, y)| (f64::from(x), f64::from(y)))
    }

    fn topmost_window_at(&self, point: (f64, f64)) -> Option<u32> {
        if !is_default_desktop() {
            return None;
        }
        let point = super::fronting::physical_pointer_pixel(point)?;
        cerebellum_windows::window_at_point(point).and_then(cerebellum_windows::root_window_number)
    }

    fn pointer_window_at(&self, point: (f64, f64)) -> Option<u32> {
        self.topmost_window_at(point)
    }

    fn visible_window_numbers(&self, target: &ProcessGrant) -> Option<Vec<u32>> {
        let generation = grant_generation(target).ok()?;
        let pid = target.pid;
        let end = read_deadline();
        operation(pid, generation, end, move |_, process| {
            let reading = windows(process, pid, end)?;
            if reading.unreadable != 0 {
                return Err(ReadError::Unreadable);
            }
            Ok(reading
                .eligible
                .into_iter()
                .map(|window| window.root.number)
                .collect())
        })
        .ok()
    }

    fn window_frame(&self, target: &ProcessGrant, window: u32) -> Option<[f64; 4]> {
        let pid = target.pid;
        let end = read_deadline();
        operation(
            pid,
            grant_generation(target).ok()?,
            end,
            move |_, process| {
                let window = bound_window(process, pid, window, end)?.ok_or(ReadError::Gone)?;
                Ok(frame(window.state.bounds))
            },
        )
        .ok()
    }

    fn element_window_number(&self, element: &ElementHandle) -> Option<u32> {
        let hwnd = element_token(element).ok()?.key.hwnd;
        self.with_element(element, read_deadline(), move |_, _| Ok(hwnd))
            .ok()
    }

    fn element_window_number_until(
        &self,
        target: &ProcessGrant,
        element: &ElementHandle,
        _bound: Instant,
    ) -> Option<u32> {
        // The original read already bound this key to the retained window.
        // Reading it here must not take another UI Automation worker slot.
        let key = &element_token(element).ok()?.key;
        (key.hwnd != 0
            && key.pid == target.pid
            && key.generation == grant_generation(target).ok()?)
        .then_some(key.hwnd)
    }

    fn frontmost_pid(&self) -> Option<u32> {
        read_foreground_pid()
    }

    fn hardware_input(
        &self,
        target: &ProcessGrant,
    ) -> Result<(Instant, Option<Instant>), ElementActionError> {
        self.person_input
            .as_ref()
            .and_then(|watch| watch.sample(|| read_foreground_pid() == Some(target.pid)))
            .ok_or(ElementActionError::UnsupportedOnPlatform)
    }

    fn running_apps(&self) -> Result<Vec<RunningApp>, AppStateReadError> {
        self.listed_running_apps().map(|listed| listed.apps)
    }

    fn listed_running_apps(&self) -> Result<RunningApps, AppStateReadError> {
        let (inventory, complete) = running_list(Instant::now() + IDENTITY_BOUND)
            .map_err(|_| AppStateReadError::Unreadable)?;
        let apps = inventory
            .into_iter()
            .filter(|(_, identity, _)| {
                !(self.app_blocked)(identity)
                    && !script_host(&identity.image_path, &identity.principal)
            })
            .map(|(pid, identity, frontmost)| RunningApp {
                name: identity.display_name,
                bundle_identity: identity.principal.to_string(),
                pid,
                frontmost,
            })
            .collect();
        Ok(RunningApps { apps, complete })
    }

    fn running_app_instances(
        &self,
        bundle: &str,
    ) -> Result<Vec<RunningAppInstance>, AppStateReadError> {
        let principal = bundle
            .parse::<Principal>()
            .map_err(|_| AppStateReadError::Unreadable)?;
        let inventory = identity_inventory(Instant::now() + IDENTITY_BOUND)
            .map_err(|_| AppStateReadError::Unreadable)?;
        instances_for_principal(inventory, &principal, self.app_blocked)
    }

    fn installed_apps(&self, timeout: Duration) -> InstalledApps {
        self.installed_apps_for_list(timeout, None)
    }

    fn installed_apps_for_list(
        &self,
        timeout: Duration,
        text_filter: Option<&str>,
    ) -> InstalledApps {
        cerebellum_windows::desk_note!(
            "WindowsAppStateSource::installed_apps",
            "launch_inventory={} budget={timeout:?}",
            self.launch.is_some()
        );
        self.launch
            .as_ref()
            .map(|launch| launch.listed(timeout, text_filter))
            .unwrap_or_default()
    }

    fn installed_apps_for_open_app(&self, timeout: Duration, target: &str) -> InstalledApps {
        self.launch
            .as_ref()
            .map(|launch| launch.listed_for_open_app(timeout, target))
            .unwrap_or_default()
    }

    fn registered_package_names(
        &self,
        timeout: Duration,
    ) -> Result<Vec<String>, AppStateReadError> {
        package_names::package_names_within(
            timeout,
            cerebellum_windows::current_user_package_display_names,
        )
    }

    fn bundle_signature(&self, app: &InstalledApp) -> Result<BundleSignature, AppStateReadError> {
        self.launch
            .as_ref()
            .ok_or(AppStateReadError::UnsupportedOnPlatform)?
            .signature(app)
    }

    fn bundle_satisfies(&self, app: &InstalledApp, requirement: &str) -> bool {
        self.bundle_signature(app)
            .is_ok_and(|facts| facts.designated_requirement.as_deref() == Some(requirement))
    }

    fn open_app(
        &self,
        app: &InstalledApp,
        bounds: OpenAppBounds,
    ) -> Result<OpenedApp, OpenAppError> {
        self.open_app_with_resume_gate(app, bounds, &crate::dispatch::OpenGate)
    }

    fn open_app_with_resume_gate(
        &self,
        app: &InstalledApp,
        bounds: OpenAppBounds,
        gate: &dyn WindowsLaunchGate,
    ) -> Result<OpenedApp, OpenAppError> {
        let inventory = cerebellum_windows::desk_step!(
            "launch.pre_create.admitted_launch_inventory",
            self.launch.as_ref().ok_or(OpenAppError::Failed)
        )?;
        super::launch::open(
            inventory,
            app,
            bounds,
            self.app_blocked,
            super::launch::Launch::InJob(gate),
        )
    }

    fn open_app_with_daemon(
        &self,
        app: &InstalledApp,
        bounds: OpenAppBounds,
        create: crate::app_state::source::DaemonCreate<'_>,
    ) -> Result<OpenedApp, OpenAppError> {
        let inventory = self.launch.as_ref().ok_or(OpenAppError::Failed)?;
        super::launch::open(
            inventory,
            app,
            bounds,
            self.app_blocked,
            super::launch::Launch::Daemon(create),
        )
    }

    fn opened_running_app(
        &self,
        app: &InstalledApp,
        grant: &ProcessGrant,
    ) -> Result<OpenedApp, OpenAppError> {
        self.bundle_signature(app)
            .map_err(|_| OpenAppError::RunningChanged)?;
        super::launch::observe_running(app, grant, self.app_blocked)
    }
}

fn read_deadline() -> Instant {
    Instant::now() + ReadBounds::default().timeout
}
