//! The macOS reader behind the application-state seam.

use std::any::Any;
use std::sync::Arc;
use std::time::Instant;

use cerebellum_macos::{
    read_app_state, AxAppState, AxAppStateBounds, AxAppStateError, AxElementActionError,
    AxHitScope, AxRetainedElement, AxStateElement, AxStateValue, AxTextAttribute,
};

use super::handover::Handover;
use super::source::{
    AppStateReadError, AppStateSource, CursorWindowWatch, ElementActionError, ElementFacts,
    ElementHandle, ElementReadError, ElementToken, ElementValue, HitScope, RawAppState, RawElement,
    ReadBounds, ReadLimitsHit, RunningApp, TextAttribute, WindowMark,
};
use crate::platform::native::{verify_grant, GrantVerification};
use crate::platform::ProcessGrant;

/// A retained macOS accessibility element as an element token.
#[derive(Debug)]
struct MacElementToken(AxRetainedElement);

impl ElementToken for MacElementToken {
    fn same_element(&self, other: &dyn ElementToken) -> bool {
        other
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|other| self.0.same_element(&other.0))
    }

    fn identity_hash(&self) -> u64 {
        self.0.identity_hash()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn handle(element: AxRetainedElement) -> ElementHandle {
    Arc::new(MacElementToken(element))
}

/// A window watch for the cursor picture; dropping it removes the observer.
struct MacWindowWatch(cerebellum_macos::AxWindowWatch);

impl CursorWindowWatch for MacWindowWatch {
    fn poll_visibility(&self) -> (bool, bool) {
        self.0.poll_visibility()
    }
}

/// The retained element behind a token, when the token is this reader's.
fn retained(element: &ElementHandle) -> Result<&AxRetainedElement, ElementActionError> {
    element
        .as_any()
        .downcast_ref::<MacElementToken>()
        .map(|token| &token.0)
        .ok_or(ElementActionError::Gone)
}

fn action_error(error: AxElementActionError) -> ElementActionError {
    match error {
        AxElementActionError::NotPermitted => ElementActionError::NotPermitted,
        AxElementActionError::ElementGone => ElementActionError::Gone,
        AxElementActionError::Unsupported => ElementActionError::Unsupported,
        // kAXErrorCannotComplete: the message went out and no answer came
        // back within the messaging timeout. The target may have acted.
        AxElementActionError::Failed { ax_error: -25_204 } => ElementActionError::Indeterminate,
        AxElementActionError::Failed { .. } => ElementActionError::Failed,
    }
}

/// Send one action to an element and pass on what the application answered.
fn act(
    element: &ElementHandle,
    call: impl FnOnce(&AxRetainedElement) -> Result<(), AxElementActionError>,
) -> Result<(), ElementActionError> {
    Handover::act(|handover| {
        let element = retained(element)?;
        handover.send(|sending| answered(call(element), sending))
    })
}

/// A missing permission is refused before the application is asked. Every
/// other error is the application's answer, or the lack of one, and a press
/// that closes its own window can end in one too.
fn answered(
    answer: Result<(), AxElementActionError>,
    sending: &dyn Fn(),
) -> Result<(), ElementActionError> {
    if answer != Err(AxElementActionError::NotPermitted) {
        sending();
    }
    answer.map_err(action_error)
}

fn convert(element: AxStateElement) -> RawElement {
    RawElement {
        handle: handle(element.element),
        role: element.role,
        subrole: element.subrole,
        title: element.title,
        description: element.description,
        value_description: element.value_description,
        value: match element.value {
            AxStateValue::Absent => ElementValue::Absent,
            AxStateValue::Text(text) => ElementValue::Text(text),
            AxStateValue::Boolean(flag) => ElementValue::Boolean(flag),
            AxStateValue::Number(number) => ElementValue::Number(number),
            AxStateValue::Other => ElementValue::Other,
            AxStateValue::Withheld => ElementValue::Withheld,
        },
        value_settable: element.value_settable,
        selected: element.selected,
        enabled: element.enabled,
        focused: element.focused,
        offscreen: element.offscreen,
        main_window: element.main,
        focused_window: element.focused_window,
        expanded: element.expanded,
        menu_visible: element.menu_visible,
        closed_menu_children: element.closed_menu_children,
        url: element.url,
        children: element.children.into_iter().map(convert).collect(),
        unreadable_children: element.unreadable_children,
    }
}

impl From<cerebellum_macos::AxMenuShortcut> for super::menu::MenuShortcut {
    fn from(shortcut: cerebellum_macos::AxMenuShortcut) -> Self {
        Self {
            character: shortcut.character,
            virtual_key: shortcut.virtual_key,
            glyph: shortcut.glyph,
            modifiers: shortcut.modifiers,
        }
    }
}

fn convert_state(state: AxAppState) -> RawAppState {
    RawAppState {
        roots: state.roots.into_iter().map(convert).collect(),
        focused: state.focused.map(handle),
        unreadable_subtrees: state.unreadable_subtrees,
        limits_hit: ReadLimitsHit {
            elements: state.limits_hit.elements,
            depth: state.limits_hit.depth,
            time: state.limits_hit.time,
            focus: state.limits_hit.focus,
            password_focus: state.limits_hit.password_focus,
        },
    }
}

/// Reads applications through the macOS accessibility API.
#[derive(Debug, Clone, Copy, Default)]
pub struct MacAppStateSource;

impl MacAppStateSource {
    fn read_native(
        &self,
        target: &ProcessGrant,
        bounds: ReadBounds,
        expand_menus: bool,
    ) -> Result<RawAppState, AppStateReadError> {
        match verify_grant(target.pid, target) {
            GrantVerification::Current => {}
            GrantVerification::TargetGone | GrantVerification::TargetReplaced => {
                return Err(AppStateReadError::TargetGone)
            }
            _ => return Err(AppStateReadError::Unreadable),
        }
        let bounds = AxAppStateBounds {
            max_elements: bounds.max_elements,
            max_depth: bounds.max_depth,
            timeout: bounds.timeout,
        };
        let state = if expand_menus {
            cerebellum_macos::read_app_state_with_menus(target.pid, bounds, true)
        } else {
            read_app_state(target.pid, bounds)
        }
        .map_err(|error| match error {
            AxAppStateError::NotPermitted => AppStateReadError::AccessibilityNotPermitted,
            AxAppStateError::ProcessGone => AppStateReadError::TargetGone,
            AxAppStateError::Unreadable { .. } => AppStateReadError::Unreadable,
        })?;
        Ok(convert_state(state))
    }
}

impl AppStateSource for MacAppStateSource {
    fn cursor_label(&self, element: &ElementHandle) -> Option<(Option<String>, bool)> {
        cerebellum_macos::cursor_element_label(retained(element).ok()?)
    }
    fn cursor_frame(&self, element: &ElementHandle) -> Option<[f64; 4]> {
        cerebellum_macos::cursor_element_frame(retained(element).ok()?)
    }
    fn cursor_caret_frame(&self, element: &ElementHandle) -> Option<[f64; 4]> {
        cerebellum_macos::cursor_caret_frame(retained(element).ok()?)
    }
    fn reports_screen_geometry(&self) -> bool {
        true
    }
    fn display_frames(&self) -> Option<Vec<[f64; 4]>> {
        cerebellum_macos::display_frames()
    }
    fn visible_window_numbers(&self, target: &ProcessGrant) -> Option<Vec<u32>> {
        cerebellum_macos::visible_window_ids(target.pid)
    }

    fn window_frame(&self, target: &ProcessGrant, window_number: u32) -> Option<[f64; 4]> {
        if verify_grant(target.pid, target) != GrantVerification::Current {
            return None;
        }
        cerebellum_macos::visible_window_frame(target.pid, window_number)
    }

    fn visible_cursor_point(
        &self,
        target: &ProcessGrant,
        point: Option<[f64; 2]>,
        frame: Option<[f64; 4]>,
    ) -> Option<[f64; 2]> {
        if verify_grant(target.pid, target) != GrantVerification::Current {
            return None;
        }
        cerebellum_macos::visible_cursor_point(target.pid, point, frame)
    }

    /// Only for the granted process, for the same reason a state read is. An
    /// element with no window of its own (a menu bar item) has nothing to
    /// follow; only a picture with no element falls back to the focused
    /// window, the one its badge is drawn over.
    fn cursor_window(
        &self,
        target: &ProcessGrant,
        element: Option<&ElementHandle>,
    ) -> Option<ElementHandle> {
        if verify_grant(target.pid, target) != GrantVerification::Current {
            return None;
        }
        let window = match element {
            Some(element) => cerebellum_macos::cursor_element_window(retained(element).ok()?),
            None => cerebellum_macos::cursor_focused_window(target.pid),
        };
        window.map(handle)
    }

    fn window_minimized(&self, window: &ElementHandle) -> Option<bool> {
        cerebellum_macos::window_minimized(retained(window).ok()?)
    }

    fn application_hidden(&self, target: &ProcessGrant) -> Option<bool> {
        if verify_grant(target.pid, target) != GrantVerification::Current {
            return None;
        }
        cerebellum_macos::application_is_hidden(target.pid)
    }

    fn watch_cursor_window(
        &self,
        window: &ElementHandle,
        changed: Box<dyn Fn(crate::cursor::WindowChange) + Send + Sync>,
    ) -> Option<Box<dyn CursorWindowWatch>> {
        use crate::cursor::WindowChange;
        use cerebellum_macos::AxWindowChange;
        let watch = cerebellum_macos::watch_window(
            retained(window).ok()?,
            Box::new(move |change| {
                changed(match change {
                    AxWindowChange::Moved => WindowChange::Moved,
                    AxWindowChange::Resized => WindowChange::Resized,
                    AxWindowChange::Gone => WindowChange::Gone,
                })
            }),
        )?;
        Some(Box::new(MacWindowWatch(watch)))
    }
    /// Read the granted process, and only while it is still the granted
    /// process: a pid reused by another program after the grant was made is
    /// refused rather than read under the old grant.
    fn read_app_state(
        &self,
        target: &ProcessGrant,
        bounds: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        self.read_native(target, bounds, false)
    }

    fn read_app_state_expanding_menus(
        &self,
        target: &ProcessGrant,
        bounds: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        self.read_native(target, bounds, true)
    }

    fn read_element_state(
        &self,
        target: &ProcessGrant,
        element: &ElementHandle,
        bounds: ReadBounds,
        expand_menus: bool,
    ) -> Result<RawAppState, ElementReadError> {
        match verify_grant(target.pid, target) {
            GrantVerification::Current => {}
            GrantVerification::TargetGone | GrantVerification::TargetReplaced => {
                return Err(ElementReadError::Gone)
            }
            _ => return Err(ElementReadError::Unreadable),
        }
        let element = retained(element).map_err(|error| match error {
            ElementActionError::Gone => ElementReadError::Gone,
            _ => ElementReadError::Unreadable,
        })?;
        let bounds = AxAppStateBounds {
            max_elements: bounds.max_elements,
            max_depth: bounds.max_depth,
            timeout: bounds.timeout,
        };
        let state = cerebellum_macos::read_element_state(element, bounds, expand_menus).map_err(
            |error| match error {
                AxAppStateError::ProcessGone => ElementReadError::Gone,
                AxAppStateError::NotPermitted | AxAppStateError::Unreadable { .. } => {
                    ElementReadError::Unreadable
                }
            },
        )?;
        Ok(convert_state(state))
    }

    fn element_facts(&self, element: &ElementHandle) -> Result<ElementFacts, ElementActionError> {
        let facts = cerebellum_macos::element_facts(retained(element)?).map_err(action_error)?;
        Ok(ElementFacts {
            pid: facts.pid,
            role: facts.role,
            subrole: facts.subrole,
            title: facts.title,
            actions: facts.actions,
            value_settable: facts.value_settable,
            selected_text_settable: facts.selected_text_settable,
        })
    }

    fn element_enabled(&self, element: &ElementHandle) -> Option<bool> {
        cerebellum_macos::element_enabled(retained(element).ok()?)
    }

    fn element_parent(
        &self,
        element: &ElementHandle,
    ) -> Result<Option<ElementHandle>, ElementActionError> {
        Ok(cerebellum_macos::element_parent(retained(element)?)
            .map_err(action_error)?
            .map(handle))
    }

    fn has_macos_menu_bar(&self) -> bool {
        true
    }

    fn first_child(
        &self,
        element: &ElementHandle,
    ) -> Result<Option<ElementHandle>, ElementActionError> {
        Ok(cerebellum_macos::element_first_child(retained(element)?)
            .map_err(action_error)?
            .map(handle))
    }

    fn menu_shortcut(&self, item: &ElementHandle) -> Option<super::menu::MenuShortcut> {
        cerebellum_macos::menu_item_shortcut(retained(item).ok()?).map(Into::into)
    }

    fn menu_is_open(&self, title: &ElementHandle) -> Option<bool> {
        cerebellum_macos::element_selected(retained(title).ok()?)
    }

    fn cancel_menu(&self, menu: &ElementHandle) -> Result<(), ElementActionError> {
        cerebellum_macos::cancel_element(retained(menu)?).map_err(action_error)
    }

    fn press(&self, element: &ElementHandle) -> Result<(), ElementActionError> {
        act(element, cerebellum_macos::press_element)
    }

    fn show_menu(&self, element: &ElementHandle) -> Result<(), ElementActionError> {
        act(element, cerebellum_macos::show_element_menu)
    }

    fn text_value(&self, element: &ElementHandle) -> Result<Option<String>, ElementActionError> {
        cerebellum_macos::element_text_value(retained(element)?).map_err(action_error)
    }

    fn selected_range(
        &self,
        element: &ElementHandle,
    ) -> Result<Option<(usize, usize)>, ElementActionError> {
        cerebellum_macos::element_selected_range(retained(element)?).map_err(action_error)
    }

    fn select_range(
        &self,
        element: &ElementHandle,
        range: (usize, usize),
    ) -> Result<(), ElementActionError> {
        cerebellum_macos::select_element_range(retained(element)?, range).map_err(action_error)
    }

    fn write_text(
        &self,
        element: &ElementHandle,
        attribute: TextAttribute,
        text: &str,
    ) -> Result<(), ElementActionError> {
        let attribute = match attribute {
            TextAttribute::Value => AxTextAttribute::Value,
            TextAttribute::SelectedText => AxTextAttribute::SelectedText,
        };
        act(element, |element| {
            cerebellum_macos::write_element_text(element, attribute, text)
        })
    }

    fn element_at(
        &self,
        scope: HitScope,
        point: (f64, f64),
    ) -> Result<Option<(ElementHandle, Option<u32>)>, ElementActionError> {
        let scope = match scope {
            HitScope::Application { pid } => AxHitScope::Application(pid),
            HitScope::SystemWide => AxHitScope::SystemWide,
        };
        Ok(
            cerebellum_macos::element_at_position(scope, point.0, point.1)
                .map_err(action_error)?
                .map(|(element, pid)| (handle(element), pid)),
        )
    }

    fn element_window_number(&self, element: &ElementHandle) -> Option<u32> {
        cerebellum_macos::element_window_number(retained(element).ok()?)
    }

    fn element_window_number_until(
        &self,
        _target: &ProcessGrant,
        element: &ElementHandle,
        bound: Instant,
    ) -> Option<u32> {
        cerebellum_macos::window_root_number_until(retained(element).ok()?, bound)
    }

    fn topmost_window_at(&self, point: (f64, f64)) -> Option<u32> {
        cerebellum_macos::topmost_window_at(point.0, point.1)
    }

    fn pointer_window_at(&self, point: (f64, f64)) -> Option<u32> {
        self.pointer_recipient(point).ok().flatten()
    }

    fn pointer_recipient(&self, point: (f64, f64)) -> Result<Option<u32>, &'static str> {
        crate::pointer_query::window_at([point.0, point.1])
    }

    fn pointer_recipient_until(
        &self,
        point: (f64, f64),
        deadline: std::time::Instant,
    ) -> Result<Option<u32>, &'static str> {
        crate::pointer_query::window_at_until([point.0, point.1], deadline)
    }

    fn prewarm_pointer_query(&self, deadline: std::time::Instant) -> Result<(), &'static str> {
        crate::pointer_query::prewarm_until(deadline)
    }

    fn cursor_position(&self) -> Option<(f64, f64)> {
        cerebellum_macos::cursor_position()
    }

    /// Read only while the process is still the granted one, for the same
    /// reason a state read is.
    fn focused_element(
        &self,
        target: &ProcessGrant,
    ) -> Result<Option<ElementHandle>, ElementActionError> {
        match verify_grant(target.pid, target) {
            GrantVerification::Current => {}
            GrantVerification::TargetGone | GrantVerification::TargetReplaced => {
                return Err(ElementActionError::Gone)
            }
            GrantVerification::TargetUnreadable | GrantVerification::DifferentProcess => {
                return Err(ElementActionError::Failed)
            }
        }
        Ok(cerebellum_macos::focused_element(target.pid)
            .map_err(action_error)?
            .map(handle))
    }

    fn frontmost_pid(&self) -> Option<u32> {
        cerebellum_macos::frontmost_process_id().and_then(|pid| u32::try_from(pid).ok())
    }

    /// Read only while the process is still the granted one, for the same
    /// reason a state read is.
    fn focused_window(
        &self,
        target: &ProcessGrant,
    ) -> Result<Option<WindowMark>, ElementActionError> {
        match verify_grant(target.pid, target) {
            GrantVerification::Current => {}
            GrantVerification::TargetGone | GrantVerification::TargetReplaced => {
                return Err(ElementActionError::Gone)
            }
            GrantVerification::TargetUnreadable | GrantVerification::DifferentProcess => {
                return Err(ElementActionError::Failed)
            }
        }
        Ok(cerebellum_macos::focused_window(target.pid)
            .map_err(action_error)?
            .map(|(window, title)| WindowMark {
                handle: handle(window),
                title,
            }))
    }

    fn hardware_input(
        &self,
        _target: &ProcessGrant,
    ) -> Result<(std::time::Instant, Option<std::time::Instant>), ElementActionError> {
        cerebellum_macos::SessionEventTap::hardware_input_snapshot()
            .ok_or(ElementActionError::Failed)
    }

    /// Sender-blind HID age, retained for posting bookkeeping. It cannot
    /// identify the person because other processes' synthetic events count too.
    fn time_since_last_input(&self) -> Option<std::time::Duration> {
        let seconds = cerebellum_macos::seconds_since_last_deliberate_input(
            cerebellum_macos::EventSourceStateTable::HidSystem,
        );
        std::time::Duration::try_from_secs_f64(seconds).ok()
    }

    /// Regular applications only: an application whose policy could not be
    /// read is left out rather than guessed at, because the list is what a
    /// name given as a target is matched against.
    fn running_apps(&self) -> Result<Vec<RunningApp>, AppStateReadError> {
        self.listed_running_apps().map(|listed| listed.apps)
    }

    fn listed_running_apps(&self) -> Result<super::source::RunningApps, AppStateReadError> {
        let applications = cerebellum_macos::workspace_running_applications()
            .map_err(|_| AppStateReadError::Unreadable)?;
        let complete = applications
            .iter()
            .all(|application| application.regular.is_some());
        let frontmost = self.frontmost_pid();
        let mut apps: Vec<RunningApp> = applications
            .into_iter()
            .filter(|application| {
                application.regular == Some(true) && !application.bundle_identifier.is_empty()
            })
            .map(|application| RunningApp {
                frontmost: frontmost == Some(application.pid),
                name: application.name,
                bundle_identity: application.bundle_identifier,
                pid: application.pid,
            })
            .collect();
        apps.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then(left.pid.cmp(&right.pid))
        });
        Ok(super::source::RunningApps { apps, complete })
    }
    fn installed_apps(&self, timeout: std::time::Duration) -> super::source::InstalledApps {
        let listed = cerebellum_macos::installed_applications(timeout);
        super::source::InstalledApps {
            complete: listed.complete,
            apps: listed
                .apps
                .into_iter()
                .map(|app| super::source::InstalledApp {
                    name: app.name,
                    bundle_identity: app.bundle_identifier,
                    path: app.path,
                    version: app.version,
                    build_version: app.build_version,
                })
                .collect(),
        }
    }

    fn running_app_instances(
        &self,
        bundle: &str,
    ) -> Result<Vec<super::source::RunningAppInstance>, AppStateReadError> {
        cerebellum_macos::running_application_instances(bundle)
            .map_err(|_| AppStateReadError::Unreadable)
            .map(|instances| {
                instances
                    .into_iter()
                    .map(|instance| super::source::RunningAppInstance {
                        process: ProcessGrant {
                            pid: instance.pid,
                            bundle_identity: bundle.into(),
                            process_generation_evidence: instance.start_time_micros.to_string(),
                        },
                        executable_path: instance.executable_path,
                    })
                    .collect()
            })
    }

    fn opened_running_app(
        &self,
        app: &super::source::InstalledApp,
        process: &ProcessGrant,
    ) -> Result<super::source::OpenedApp, super::source::OpenAppError> {
        let start = process
            .process_generation_evidence
            .parse()
            .map_err(|_| super::source::OpenAppError::Failed)?;
        let opened = cerebellum_macos::inspect_running_application(
            &app.path,
            &app.bundle_identity,
            process.pid,
            start,
        )
        .map_err(|_| super::source::OpenAppError::Failed)?;
        Ok(super::source::OpenedApp {
            pid: opened.pid,
            already_running: true,
            has_window: opened.has_window,
            frontmost: opened.frontmost,
            process_started_ms: opened.process_started_ms,
            first_window_ms: opened.first_window_ms,
        })
    }

    fn open_running_app_url(
        &self,
        app: &super::source::InstalledApp,
        process: &ProcessGrant,
        url: &str,
        bounds: super::source::OpenAppBounds,
    ) -> Result<super::source::OpenedApp, super::source::OpenAppError> {
        self.open_app_guarded(
            app,
            super::source::OpenAppRequest::RunningUrl(process, url),
            bounds,
            std::time::Instant::now() + bounds.ready_timeout,
            &mut |open| {
                open();
                true
            },
        )
    }

    fn bundle_signature(
        &self,
        app: &super::source::InstalledApp,
    ) -> Result<super::source::BundleSignature, AppStateReadError> {
        let timeout = std::time::Duration::from_secs(2);
        let signature = cerebellum_macos::bundle_code_signing_identity(&app.path, timeout)
            .map_err(|_| AppStateReadError::Unreadable)?;
        let satisfies = |requirement: &str| {
            matches!(
                cerebellum_macos::bundle_code_satisfies_requirement(
                    &app.path,
                    requirement,
                    timeout
                ),
                Ok(cerebellum_macos::RequirementCheck::Satisfied)
            )
        };
        let apple_anchored = satisfies("anchor apple");
        let publisher = crate::platform::apple_signer::publisher(
            signature.leaf_common_name.as_deref(),
            satisfies,
        );
        Ok(super::source::BundleSignature {
            signed: signature.signed,
            ad_hoc: signature.ad_hoc,
            team_id: signature.team_id,
            designated_requirement: signature.designated_requirement,
            apple_anchored,
            publisher,
        })
    }

    fn bundle_satisfies(&self, app: &super::source::InstalledApp, requirement: &str) -> bool {
        matches!(
            cerebellum_macos::bundle_code_satisfies_requirement(
                &app.path,
                requirement,
                std::time::Duration::from_secs(2)
            ),
            Ok(cerebellum_macos::RequirementCheck::Satisfied)
        )
    }

    fn open_app(
        &self,
        app: &super::source::InstalledApp,
        bounds: super::source::OpenAppBounds,
    ) -> Result<super::source::OpenedApp, super::source::OpenAppError> {
        self.open_app_guarded(
            app,
            super::source::OpenAppRequest::Launch,
            bounds,
            std::time::Instant::now() + bounds.ready_timeout,
            &mut |open| {
                open();
                true
            },
        )
    }

    fn bundle_url_schemes(
        &self,
        app: &super::source::InstalledApp,
    ) -> Result<Vec<String>, AppStateReadError> {
        cerebellum_macos::application_url_schemes(&app.path)
            .map_err(|_| AppStateReadError::Unreadable)
    }

    fn open_app_url(
        &self,
        app: &super::source::InstalledApp,
        url: &str,
        bounds: super::source::OpenAppBounds,
    ) -> Result<super::source::OpenedApp, super::source::OpenAppError> {
        self.open_app_guarded(
            app,
            super::source::OpenAppRequest::Url(url),
            bounds,
            std::time::Instant::now() + bounds.ready_timeout,
            &mut |open| {
                open();
                true
            },
        )
    }

    fn open_app_guarded(
        &self,
        app: &super::source::InstalledApp,
        request: super::source::OpenAppRequest<'_>,
        bounds: super::source::OpenAppBounds,
        deadline: std::time::Instant,
        run: &mut super::source::OpenAppEffect<'_>,
    ) -> Result<super::source::OpenedApp, super::source::OpenAppError> {
        use super::source::{OpenAppError, OpenAppRequest};
        let (page_url, expected) = match request {
            OpenAppRequest::Launch => (None, None),
            OpenAppRequest::Url(url) => (Some(url), None),
            OpenAppRequest::Running(process) | OpenAppRequest::RunningUrl(process, _) => {
                let start = process
                    .process_generation_evidence
                    .parse()
                    .map_err(|_| OpenAppError::RunningChanged)?;
                let url = match request {
                    OpenAppRequest::RunningUrl(_, url) => Some(url),
                    _ => None,
                };
                (url, Some((process.pid, start)))
            }
        };
        let opened = cerebellum_macos::open_application_with_admission(
            &app.path,
            &app.bundle_identity,
            page_url,
            expected.is_none() && bounds.activates,
            bounds.process_timeout,
            bounds.window_timeout,
            bounds.ready_timeout,
            expected,
            Some(&mut |instance, ready_deadline, run| {
                reopen_macos_app(app, instance, deadline.min(ready_deadline), run)
            }),
            run,
        )
        .map_err(|error| match error.as_str() {
            "process_timeout" => OpenAppError::TimedOut,
            "reopen_failed" => OpenAppError::ReopenFailed,
            "running_application_changed" => OpenAppError::RunningChanged,
            "process_generation_changed"
            | "process_outside_selected_bundle"
            | "multiple_running_instances"
            | "process_identity_unavailable"
            | "process_executable_unavailable"
                if expected.is_some() =>
            {
                OpenAppError::RunningChanged
            }
            _ => OpenAppError::Failed,
        })?;
        Ok(super::source::OpenedApp {
            pid: opened.pid,
            already_running: opened.already_running,
            has_window: opened.has_window,
            frontmost: opened.frontmost,
            process_started_ms: opened.process_started_ms,
            first_window_ms: opened.first_window_ms,
        })
    }
}

#[cfg(target_os = "macos")]
fn reopen_macos_app(
    app: &super::source::InstalledApp,
    instance: &cerebellum_macos::RunningApplicationInstance,
    deadline: std::time::Instant,
    run: &mut super::source::OpenAppEffect<'_>,
) -> Result<cerebellum_macos::ApplicationOpenResult, String> {
    use super::source::{reopen_running_app, OpenAppError, OpenedApp};
    use std::{cell::RefCell, sync::mpsc::Receiver};

    let completion = RefCell::new(None);
    let opened = reopen_running_app(
        deadline,
        || {
            if matches!(completion.borrow().as_ref().map(Receiver::try_recv), Some(Ok(Ok(pid))) if pid != instance.pid) {
                return Err(OpenAppError::RunningChanged);
            }
            let opened = cerebellum_macos::inspect_running_application(
                &app.path,
                &app.bundle_identity,
                instance.pid,
                instance.start_time_micros,
            )
            .map_err(|_| OpenAppError::RunningChanged)?;
            Ok(OpenedApp {
                pid: opened.pid,
                already_running: true,
                has_window: opened.has_window,
                frontmost: opened.frontmost,
                process_started_ms: 0,
                first_window_ms: None,
            })
        },
        |activates| {
            *completion.borrow_mut() = Some(
                cerebellum_macos::request_application_reopen(&app.path, activates)
                    .map_err(|_| OpenAppError::ReopenFailed)?,
            );
            Ok(())
        },
        run,
    )
    .map_err(|error| match error {
        OpenAppError::RunningChanged => "running_application_changed",
        _ => "reopen_failed",
    })?;
    Ok(cerebellum_macos::ApplicationOpenResult {
        pid: opened.pid,
        already_running: true,
        has_window: opened.has_window,
        frontmost: opened.frontmost,
        process_started_ms: 0,
        first_window_ms: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::source::FixtureElementToken;

    #[test]
    fn an_answer_other_than_a_missing_permission_leaves_the_action_unknown() {
        for (answer, expected) in [
            (Ok(()), Ok(())),
            (
                Err(AxElementActionError::NotPermitted),
                Err(ElementActionError::NotPermitted),
            ),
            (
                Err(AxElementActionError::ElementGone),
                Err(ElementActionError::Indeterminate),
            ),
            (
                Err(AxElementActionError::Unsupported),
                Err(ElementActionError::Indeterminate),
            ),
            (
                Err(AxElementActionError::Failed { ax_error: -25_200 }),
                Err(ElementActionError::Indeterminate),
            ),
        ] {
            assert_eq!(
                Handover::act(|handover| handover.send(|sending| answered(answer, sending))),
                expected,
                "{answer:?}"
            );
        }
        let foreign: ElementHandle = Arc::new(FixtureElementToken(1));
        assert_eq!(
            act(&foreign, |_| panic!("another reader's element was used")),
            Err(ElementActionError::Gone)
        );
    }

    /// Each of these alone can refuse typing, so none may get lost or stand in
    /// for another one.
    #[test]
    fn what_a_read_left_open_about_the_focus_is_passed_on() {
        for (focus, password_focus) in [(false, false), (true, false), (false, true)] {
            let mut state = AxAppState {
                roots: Vec::new(),
                focused: None,
                unreadable_subtrees: 0,
                limits_hit: Default::default(),
            };
            state.limits_hit.focus = focus;
            state.limits_hit.password_focus = password_focus;
            let read = convert_state(state).limits_hit;
            assert_eq!((read.focus, read.password_focus), (focus, password_focus));
        }
    }

    #[test]
    fn bounded_number_requires_a_retained_ax_element() {
        let target = ProcessGrant {
            pid: 44,
            bundle_identity: "com.example.Fixture".into(),
            process_generation_evidence: "52".into(),
        };
        let handle: ElementHandle = Arc::new(FixtureElementToken(1));
        assert_eq!(
            MacAppStateSource.element_window_number_until(&target, &handle, Instant::now()),
            None,
        );
    }
}
