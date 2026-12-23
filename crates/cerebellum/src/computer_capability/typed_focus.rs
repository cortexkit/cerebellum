//! Where the focus is after a control character in typed text.
//!
//! Text is posted to the process, which gives each character to the element
//! that has the focus. A Tab moves the focus to the next field, and a line break
//! can open a dialog. So the reading before the first character says nothing
//! about the characters behind a Tab.
//!
//! An application handles a key some time after it was posted. Until then its
//! focus is still the old one, so a focus that hasn't moved is read again for a
//! while before the text goes on.
//!
//! Not covered: a field that passes the focus on by itself after an ordinary
//! character.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cerebellum_computer::app_state::source::{AppStateSource, ElementHandle, ReadBounds};
use cerebellum_computer::fronting_clock;
use cerebellum_computer::platform::{ProcessGrant, TypedTextGuard};

use super::keystrokes::{ordinary_focus, FocusRefusal, TypedPart};

/// How long an application may take to move its focus after a Tab. Measured on
/// macOS 27: native fields named the new focus after 5 to 19 ms, and Safari in
/// front after 8 to 46 ms, but twice in 20 Tabs only after 176 and 181 ms.
/// Safari behind other windows names no focused element at all.
///
/// Where a Tab stays in the text, as in TextEdit, or where the focus doesn't
/// follow this Tab, as in Chrome and Electron, each Tab costs all of it.
pub(super) const FOCUS_MOVE_WAIT: Duration = Duration::from_millis(500);
pub(super) const FOCUS_MOVE_POLL: Duration = Duration::from_millis(10);

/// Why and where the text stopped, once it did.
pub(super) type Stop = Arc<Mutex<Option<(FocusRefusal, TypedPart)>>>;

pub(super) struct TypedFocus {
    pub(super) source: Arc<dyn AppStateSource>,
    pub(super) grant: ProcessGrant,
    /// The element that got the characters so far, at first the one that was
    /// checked before the text. `None` when the application named none.
    pub(super) field: Option<ElementHandle>,
    pub(super) total: usize,
    pub(super) stop: Stop,
}

impl TypedFocus {
    fn settle(
        &mut self,
        line_break: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), FocusRefusal> {
        let start = fronting_clock::now();
        let end = start + FOCUS_MOVE_WAIT;
        let mut now = start;
        while !cancelled() {
            let focused = {
                // An application that hangs costs no more than this wait.
                #[cfg(target_os = "macos")]
                let _messages = cerebellum_macos::ax_budget::bound_messages_until(end);
                self.source.focused_element(&self.grant).ok().flatten()
            };
            let moved = focused.as_ref().is_some_and(|focused| {
                !self
                    .field
                    .as_ref()
                    .is_some_and(|field| field.same_element(focused.as_ref()))
            });
            if let Some(handle) = focused
                .as_ref()
                .filter(|_| moved || (line_break && now == start))
            {
                let facts = self
                    .source
                    .element_facts(handle)
                    .map_err(|_| FocusRefusal::Unreadable)?;
                if facts.is_secure() {
                    return Err(FocusRefusal::Secure);
                }
                self.field = focused.clone();
                // A line break stays in a field with several lines, and long
                // texts are full of them. A Tab leaves such a field on a page.
                if moved || facts.role.as_deref() == Some("AXTextArea") {
                    return Ok(());
                }
            }
            if now >= end {
                if focused.is_none() {
                    // The application names no focused element, so look through
                    // all of it, as before the first character. Neither this nor
                    // the facts above notice a cancel before they end. Nothing
                    // is posted meanwhile, and the call answers without them.
                    let bounds = ReadBounds::default();
                    self.field = ordinary_focus(self.source.as_ref(), &self.grant, bounds)?;
                }
                break;
            }
            pause(FOCUS_MOVE_POLL);
            now = fronting_clock::now();
        }
        Ok(())
    }
}

impl TypedTextGuard for TypedFocus {
    fn before_next(
        &mut self,
        previous: char,
        typed: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), &'static str> {
        if !previous.is_control() {
            return Ok(());
        }
        let total = self.total;
        self.settle(matches!(previous, '\n' | '\r'), cancelled)
            .map_err(|refusal| {
                let stopped = Some((refusal, TypedPart { typed, total }));
                *self.stop.lock().unwrap_or_else(PoisonError::into_inner) = stopped;
                refusal.reason()
            })
    }
}

fn pause(time: Duration) {
    #[cfg(test)]
    if fronting_clock::advance(time) {
        return;
    }
    std::thread::sleep(time);
}
