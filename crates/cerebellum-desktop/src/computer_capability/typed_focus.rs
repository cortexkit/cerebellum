//! Where the focus is after a control character in typed text.
//!
//! Text is posted to the process, which gives each character to the element
//! that has the focus. A Tab moves the focus to the next field, and a line break
//! can open a dialog. So the reading before the first character says nothing
//! about the characters behind a Tab.
//!
//! An application handles a key some time after it was posted. Until then its
//! focus is still the old one, so a focus that hasn't moved is read again for a
//! while before the text goes on. Which one is the old one is read right before
//! the Tab: the reading before the text can be of another field, or of none.
//!
//! Not covered: a field that passes the focus on by itself after an ordinary
//! character.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use cerebellum_computer::app_state::source::{AppStateSource, ElementHandle, ReadBounds};
use cerebellum_computer::platform::{ProcessGrant, TypedTextGuard};

use super::keystrokes::{ordinary_focus, FocusRefusal, TypedPart};
use super::quarantine::CallWork;
use crate::computer_capability::restore::fronting_now;

/// How long an application may take to move its focus after a Tab. Measured on
/// macOS 27: native fields named the new focus after 5 to 19 ms, and Safari in
/// front after 8 to 46 ms, but twice in 20 Tabs only after 176 and 181 ms.
/// Safari behind other windows names no focused element at all.
///
/// Where a Tab stays in the text, as in TextEdit, each Tab costs all of it. In a
/// field of one line the text ends there: Chrome and Electron ignore this Tab,
/// and a slower application could still move to a password field.
pub(super) const FOCUS_MOVE_WAIT: Duration = Duration::from_millis(500);
pub(super) const FOCUS_MOVE_POLL: Duration = Duration::from_millis(10);

/// Why and where the text stopped, once it did.
pub(super) type Stop = Arc<Mutex<Option<(FocusRefusal, TypedPart)>>>;

#[derive(PartialEq)]
enum Field {
    Lines,
    OneLine,
    /// For example a cell of a table, where the same element can stay focused
    /// although a Tab moved on.
    Other,
}

pub(super) struct TypedFocus {
    pub(super) source: Arc<dyn AppStateSource>,
    pub(super) grant: ProcessGrant,
    /// The element that had the focus at the last reading, at first the one that
    /// was checked before the text. `None` when the application named none.
    pub(super) field: Option<ElementHandle>,
    pub(super) total: usize,
    pub(super) work: CallWork,
    /// When the time for posting is over, known from the first character on.
    pub(super) posting_end: Option<Instant>,
    pub(super) stop: Stop,
}

impl TypedFocus {
    /// The element that the application names, if it answers before `end`.
    fn named(&self, end: Instant) -> Option<ElementHandle> {
        #[cfg(target_os = "macos")]
        let _messages = cerebellum_macos::ax_budget::bound_messages_until(end);
        #[cfg(not(target_os = "macos"))]
        let _ = end;
        self.source.focused_element(&self.grant).ok().flatten()
    }

    fn is_field(&self, element: &ElementHandle) -> bool {
        self.field
            .as_ref()
            .is_some_and(|field| field.same_element(element.as_ref()))
    }

    /// Take `element` for the field from now on, unless it is a secure one, and
    /// say what kind of field it is.
    fn enter(&mut self, element: &ElementHandle) -> Result<Field, FocusRefusal> {
        let facts = self
            .source
            .element_facts(element)
            .map_err(|_| FocusRefusal::Unreadable)?;
        if facts.is_secure() {
            return Err(FocusRefusal::Secure);
        }
        self.field = Some(element.clone());
        Ok(match facts.role.as_deref() {
            Some("AXTextArea") => Field::Lines,
            Some("AXTextField") => Field::OneLine,
            _ => Field::Other,
        })
    }

    /// Read where the focus is before a character that can move it. A secure
    /// field here got part of the text already, and a Tab would leave it as if
    /// nothing had happened.
    fn before_move(&mut self) -> Result<(), FocusRefusal> {
        match self.named(fronting_now() + FOCUS_MOVE_WAIT) {
            Some(element) if self.is_field(&element) => {}
            Some(element) => {
                self.enter(&element)?;
            }
            None => self.field = None,
        }
        Ok(())
    }

    /// Wait until it is known where the focus is after a control character.
    fn settle(
        &mut self,
        line_break: bool,
        posting_end: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), FocusRefusal> {
        let start = fronting_now();
        let end = start + FOCUS_MOVE_WAIT;
        let mut now = start;
        let known_before = self.field.is_some();
        while !cancelled() {
            // An application that hangs costs no more than this wait.
            let focused = self.named(end);
            if let Some(element) = &focused {
                let moved = !self.is_field(element);
                // Without a field to compare with, the first one that is named
                // can still be the one that the Tab is about to leave.
                let first = self.field.is_none();
                if moved || (line_break && now == start) {
                    // A line break stays in a field with several lines, and long
                    // texts are full of them. A Tab leaves such a field on a page.
                    let field = self.enter(element)?;
                    if (moved && !first) || (line_break && field == Field::Lines) {
                        return Ok(());
                    }
                }
            }
            if now >= end {
                if let Some(element) = &focused {
                    // Still the field that the Tab should have left.
                    let stayed = !line_break && known_before;
                    if stayed && self.enter(element)? == Field::OneLine {
                        return Err(FocusRefusal::TabStayed);
                    }
                } else {
                    // The application names no focused element, so look through
                    // all of it, as before the first character. Neither this nor
                    // the facts above notice a cancel before they end. Nothing
                    // is posted meanwhile, and the call answers without them.
                    let bounds = ReadBounds::default();
                    self.field = ordinary_focus(self.source.as_ref(), &self.grant, bounds)?;
                }
                break;
            }
            // Each Tab can cost the whole wait, so a text with many of them
            // would hold the call long after its caller gave up. This stops the
            // call as its own deadline does, and `cancelled` says so from here on.
            if now >= posting_end {
                if let Some(terminal) = &self.work.terminal {
                    terminal.stop(cerebellum_core::call::TerminalCause::Deadline);
                }
            }
            pause(FOCUS_MOVE_POLL);
            now = fronting_now();
        }
        Ok(())
    }
}

impl TypedTextGuard for TypedFocus {
    fn before_next(
        &mut self,
        previous: Option<char>,
        next: char,
        typed: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), &'static str> {
        let posting_end = *self.posting_end.get_or_insert_with(|| {
            let phase =
                Duration::from_millis(crate::computer_capability::budgets::TYPE_POST_PHASE_MS);
            (fronting_now() + phase).min(self.work.dispatch_deadline())
        });
        let total = self.total;
        let settled = match previous.filter(|previous| previous.is_control()) {
            Some(previous) => self.settle(matches!(previous, '\n' | '\r'), posting_end, cancelled),
            None => Ok(()),
        };
        settled
            .and_then(|()| {
                // Nothing is typed after the last character.
                let moves = next.is_control() && typed + 1 < total && !cancelled();
                if moves {
                    self.before_move()
                } else {
                    Ok(())
                }
            })
            .map_err(|refusal| {
                let stopped = Some((refusal, TypedPart { typed, total }));
                *self.stop.lock().unwrap_or_else(PoisonError::into_inner) = stopped;
                refusal.reason()
            })
    }
}

fn pause(time: Duration) {
    #[cfg(any(test, desktop_fixtures))]
    if cerebellum_computer::fronting_clock::advance(time) {
        return;
    }
    std::thread::sleep(time);
}
