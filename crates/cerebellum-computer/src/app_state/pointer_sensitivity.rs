//! Positive accessibility (AX) sensitivity evidence for raw pointer targets. Drawn content
//! without AX semantics cannot reveal a credential or payment form; readable
//! canvases remain usable under takeover. This is not pixel classification.

#[cfg(windows)]
use super::menu::has_session_ending_title;
use super::menu::is_blocked_menu_item;
use super::source::{AppStateSource, ElementFacts, ElementHandle};
use crate::platform::ProcessGrant;
use std::time::Instant;

/// Exact window number, not just application identity: a same-application
/// sheet covering the point is a different target and must refuse too.
pub fn pointer_target_contained(
    source: &dyn AppStateSource,
    target: &ProcessGrant,
    point: (f64, f64),
    window: u32,
) -> bool {
    pointer_target_check(source, target, point, window).is_ok()
}

/// Preserve the failed query step instead of turning helper failure into a match.
pub fn pointer_target_check(
    source: &dyn AppStateSource,
    target: &ProcessGrant,
    point: (f64, f64),
    window: u32,
) -> Result<(), &'static str> {
    pointer_target_check_until(
        source,
        target,
        point,
        window,
        Instant::now() + crate::pointer_query::QUERY_TIMEOUT,
    )
}

/// Use the caller's existing deadline for helper startup and the recipient
/// reply, rather than starting a new budget when posting.
pub fn pointer_target_check_until(
    source: &dyn AppStateSource,
    target: &ProcessGrant,
    point: (f64, f64),
    window: u32,
    deadline: Instant,
) -> Result<(), &'static str> {
    if source.pointer_recipient_until(point, deadline)? != Some(window) {
        return Err("pointer recipient window changed or unavailable");
    }
    // The reads that decide about a menu command end at this deadline too. When
    // the time runs out during them, the item counts as not forbidden, and the
    // caller's last look at the deadline refuses to post anything but the
    // release of a button that is already down.
    match pointer_target_sensitivity(source, target, point, window, Some(deadline)) {
        Ok(()) => Ok(()),
        Err(PointerTargetRefusal::ForbiddenMenuCommand { .. }) => Err(FORBIDDEN_MENU_COMMAND_STEP),
        Err(PointerTargetRefusal::Unsafe) => Err("pointer accessibility sensitivity step failed"),
    }
}

/// What the checks before a post answer when the pointer is over a menu
/// command that is never pressed.
pub const FORBIDDEN_MENU_COMMAND_STEP: &str =
    "the pointer is over a menu command that is never pressed";

/// Why the pointer may not act at a point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointerTargetRefusal {
    /// The point is on a menu command that is never pressed, whatever was
    /// approved. `title` is the command's own, when it has one.
    ForbiddenMenuCommand { title: Option<String> },
    /// Anything else: a secure field, another window or application, or an
    /// element that can't be read.
    Unsafe,
}

/// [`is_blocked_menu_item`], with its accessibility messages held to
/// `deadline` as well as to the time the thread's call has left. Other
/// platforms send no such messages here.
fn blocked_menu_item(
    source: &dyn AppStateSource,
    facts: &ElementFacts,
    element: &ElementHandle,
    deadline: Option<Instant>,
) -> bool {
    #[cfg(target_os = "macos")]
    let _messages = deadline.map(cerebellum_macos::ax_budget::bound_messages_until);
    #[cfg(not(target_os = "macos"))]
    let _ = deadline;
    is_blocked_menu_item(source, facts, element)
}

/// The hazards that Windows reads from a role and title alone.
#[cfg(windows)]
pub(crate) fn hazardous_role_title(role: Option<&str>, title: Option<&str>, windows: bool) -> bool {
    role == Some("AXSecureTextField") || has_session_ending_title(role, title, windows)
}

/// A readable, non-sensitive path must reach the exact imaged window. A lost
/// parent, missing role, foreign owner, cycle or bounded-out path refuses, and
/// so does a menu command that is never pressed anywhere on the path.
fn safe_path(
    source: &dyn AppStateSource,
    mut element: ElementHandle,
    pid: u32,
    window: u32,
    deadline: Option<Instant>,
) -> Result<(), PointerTargetRefusal> {
    use PointerTargetRefusal::{ForbiddenMenuCommand, Unsafe};
    for _ in 0..64 {
        let facts = source.element_facts(&element).map_err(|_| Unsafe)?;
        if facts.role.is_none() || facts.pid.is_some_and(|owner| owner != pid) || facts.is_secure()
        {
            return Err(Unsafe);
        }
        if blocked_menu_item(source, &facts, &element, deadline) {
            return Err(ForbiddenMenuCommand { title: facts.title });
        }
        if facts.role.as_deref() == Some("AXWindow") {
            return if source.element_window_number(&element) == Some(window) {
                Ok(())
            } else {
                Err(Unsafe)
            };
        }
        match source.element_parent(&element) {
            Ok(Some(parent)) => element = parent,
            _ => return Err(Unsafe),
        }
    }
    Err(Unsafe)
}

/// Check the element under the point and everything that holds it, up to the
/// window.
pub fn pointed_element_sensitivity(
    source: &dyn AppStateSource,
    target: &ProcessGrant,
    point: (f64, f64),
    window: u32,
    deadline: Option<Instant>,
) -> Result<(), PointerTargetRefusal> {
    let Ok(Some((element, owner))) = source.element_at_for_target(target, point) else {
        return Err(PointerTargetRefusal::Unsafe);
    };
    if owner.is_some_and(|owner| owner != target.pid) {
        return Err(PointerTargetRefusal::Unsafe);
    }
    safe_path(source, element, target.pid, window, deadline)
}

/// Re-read the pointed-at path and focused field in that window. Do not infer
/// permission/payment semantics from labels: system sheets are rejected by
/// exact-window/owner containment, not a word list. Inline drawn sensitive
/// forms without AX evidence are an explicit limitation of raw takeover.
///
/// `deadline` bounds the menu reads. Without one they are bounded like the
/// other reads: by the time the thread's call has left.
pub fn pointer_target_sensitivity(
    source: &dyn AppStateSource,
    target: &ProcessGrant,
    point: (f64, f64),
    window: u32,
    deadline: Option<Instant>,
) -> Result<(), PointerTargetRefusal> {
    use PointerTargetRefusal::Unsafe;
    pointed_element_sensitivity(source, target, point, window, deadline)?;
    match source.focused_element(target) {
        Ok(Some(focused)) => match source.element_window_number(&focused) {
            Some(focused_window) if focused_window != window => Ok(()),
            // The pointer is not on the focused element, so its menu command
            // is not what the call is refused for.
            Some(_) => safe_path(source, focused, target.pid, window, deadline).map_err(|_| Unsafe),
            None => Err(Unsafe),
        },
        Ok(None) => Ok(()),
        Err(_) => Err(Unsafe),
    }
}

/// [`pointer_target_sensitivity`] as a yes or no.
pub fn pointer_target_safe(
    source: &dyn AppStateSource,
    target: &ProcessGrant,
    point: (f64, f64),
    window: u32,
) -> bool {
    pointer_target_sensitivity(source, target, point, window, None).is_ok()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::app_state::menu::MenuShortcut;
    use crate::app_state::source::{
        AppStateReadError, ElementActionError, FixtureElementToken, HitScope, RawAppState,
        ReadBounds,
    };
    use cerebellum_macos::ax_budget;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const WINDOW: u32 = 7;
    const ITEM: u64 = 1;
    const MENU: u64 = 2;

    /// A window with one menu item in it, whose shortcut read records how long
    /// an accessibility message sent then could wait.
    #[derive(Default)]
    struct TimedMenu(Mutex<Vec<Option<Duration>>>);

    fn token(element: &ElementHandle) -> u64 {
        element
            .as_any()
            .downcast_ref::<FixtureElementToken>()
            .unwrap()
            .0
    }

    impl AppStateSource for TimedMenu {
        fn read_app_state(
            &self,
            _: &ProcessGrant,
            _: ReadBounds,
        ) -> Result<RawAppState, AppStateReadError> {
            unreachable!()
        }
        fn has_macos_menu_bar(&self) -> bool {
            true
        }
        fn element_at(
            &self,
            _: HitScope,
            _: (f64, f64),
        ) -> Result<Option<(ElementHandle, Option<u32>)>, ElementActionError> {
            Ok(Some((Arc::new(FixtureElementToken(ITEM)), Some(41))))
        }
        fn element_facts(
            &self,
            element: &ElementHandle,
        ) -> Result<ElementFacts, ElementActionError> {
            let role = match token(element) {
                ITEM => "AXMenuItem",
                MENU => "AXMenu",
                _ => "AXWindow",
            };
            Ok(ElementFacts {
                role: Some(role.into()),
                ..ElementFacts::default()
            })
        }
        fn element_parent(
            &self,
            element: &ElementHandle,
        ) -> Result<Option<ElementHandle>, ElementActionError> {
            Ok(Some(Arc::new(FixtureElementToken(token(element) + 1))))
        }
        fn menu_shortcut(&self, _: &ElementHandle) -> Option<MenuShortcut> {
            self.0.lock().unwrap().push(ax_budget::remaining());
            None
        }
        fn pointer_window_at(&self, _: (f64, f64)) -> Option<u32> {
            Some(WINDOW)
        }
        fn element_window_number(&self, _: &ElementHandle) -> Option<u32> {
            Some(WINDOW)
        }
        fn focused_element(
            &self,
            _: &ProcessGrant,
        ) -> Result<Option<ElementHandle>, ElementActionError> {
            Ok(None)
        }
    }

    /// The reads for a menu command can't outlast the time the takeover has
    /// left, and the limit goes no further than those reads.
    #[test]
    fn menu_reads_before_a_post_end_at_the_takeover_deadline() {
        let source = TimedMenu::default();
        let target = ProcessGrant {
            bundle_identity: "test.app".into(),
            pid: 41,
            process_generation_evidence: "123".into(),
        };
        let left = Duration::from_millis(200);
        let deadline = Instant::now() + left;
        assert_eq!(
            pointer_target_check_until(&source, &target, (10.0, 20.0), WINDOW, deadline),
            Ok(())
        );
        let reads = source.0.lock().unwrap().clone();
        assert_eq!(reads.len(), 1);
        assert!(reads[0].is_some_and(|wait| wait <= left), "{reads:?}");
        assert_eq!(ax_budget::remaining(), None);
    }
}
