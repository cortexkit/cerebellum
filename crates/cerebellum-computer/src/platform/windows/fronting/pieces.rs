//! Windows input planning, recipient checks, and the held-key release lane.

use super::{desktop_safe, foreground_safe, now_ms, Binding, NativeObserver};
use crate::app_state::source::ElementHandle;
use crate::dispatch::{CutoffGate, UnitPosted};
use crate::platform::blocked_chord::{
    blocked_chord, windows_app_chord_supported, BlockedChordPlatform,
};
use crate::platform::process_event::{
    HeldStateDisposition, ProcessEventRefusal, SequencePostFailure,
};
use crate::platform::synthetic::{SyntheticAction, SyntheticKey, SyntheticKeyModifiers};
use crate::platform::windows::app_state::{input_focus, InputFocus, ReadError};
use crate::platform::windows::front_focus::{self, known_field, wait_for_focus, FrontedApp};
use crate::platform::windows::held_keys::{
    held_after_batch, release_late, release_until_up, SessionKeys, UnlockLooks,
};
use crate::platform::windows::person_input::{
    note_unseen_input, post_own, process_input_tag, PUMP_LAG,
};
use crate::platform::{BookedRelease, DriverError, IdleReading};
use cerebellum_windows::{
    async_key_down, post_input, raw_input_key_down, raw_input_unlock_without_press, RawInputPost,
};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

// Provisional until posting and caret reads are measured inside the bracket.
// An unreviewed build must not advertise these rows.
pub(super) const WINDOWS_PIECE_MAX_UTF16: usize = 32;
pub(super) const WINDOWS_CARET_READ_MAX_UTF16: u32 = 4096;
/// How long Windows may take to count our own keys as up.
const RELEASE_WAIT: Duration = Duration::from_millis(50);
/// The virtual key that Windows reports for typed Unicode text.
const VK_PACKET: u8 = 0xE7;

pub(super) struct Piece {
    events: Vec<RawInputPost>,
    text: Option<TextLength>,
}

#[derive(Clone, Copy)]
struct TextLength {
    body: usize,
    newline: bool,
}

/// What one action sends, before anyone knows where it goes.
pub(super) struct Plan {
    pieces: Vec<Piece>,
    text: bool,
}

/// The pieces of an action together with the focused element they go to. It
/// can't be made without reading that element with [`read_focus`], which
/// refuses password fields, and nothing but a sequence can post a key.
pub(super) struct Sequence {
    pieces: Vec<Piece>,
    focus: InputFocus,
    confirmed_caret: Option<usize>,
    newline_width: Option<usize>,
    pub(super) confirmed: usize,
    pub(super) unverified: usize,
    pub(super) uncertain: Option<usize>,
}

pub(super) fn failure(reason: &'static str) -> SequencePostFailure {
    SequencePostFailure {
        refusal: ProcessEventRefusal::WindowServerUnreadable {
            reason: reason.into(),
        },
        posts_returned: 0,
        held_state: HeldStateDisposition::NoneHeld,
    }
}

fn vk(key: u16, up: bool, extended: bool) -> RawInputPost {
    RawInputPost::VirtualKey { key, up, extended }
}

fn text_piece(text: &str) -> Piece {
    let newline = text.ends_with('\n');
    let body = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    let mut events: Vec<_> = body
        .encode_utf16()
        .flat_map(|unit| {
            [
                RawInputPost::Unicode { unit, up: false },
                RawInputPost::Unicode { unit, up: true },
            ]
        })
        .collect();
    if newline {
        // Both EDIT and RichEdit insert their native line ending on Return.
        events.extend([vk(0x0D, false, false), vk(0x0D, true, false)]);
    }
    Piece {
        events,
        text: Some(TextLength {
            body: body.encode_utf16().count(),
            newline,
        }),
    }
}

fn split_text(text: &str) -> Result<Vec<Piece>, &'static str> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut units = 0;
    for (index, grapheme) in text.grapheme_indices(true) {
        let length = grapheme.encode_utf16().count();
        if length > WINDOWS_PIECE_MAX_UTF16 {
            return Err("grapheme_too_long");
        }
        if units + length > WINDOWS_PIECE_MAX_UTF16 {
            pieces.push(text_piece(&text[start..index]));
            start = index;
            units = 0;
        }
        units += length;
        // An app can take a Tab as a move to its next field, which may be a
        // password field. The focus is read before each piece, so nothing that
        // follows the Tab is sent before the field was looked at again.
        if grapheme.ends_with(['\n', '\t']) {
            let end = index + grapheme.len();
            pieces.push(text_piece(&text[start..end]));
            start = end;
            units = 0;
        }
    }
    if start < text.len() {
        pieces.push(text_piece(&text[start..]));
    }
    if pieces.is_empty() {
        Err("input_empty")
    } else {
        Ok(pieces)
    }
}

fn key_code(key: SyntheticKey) -> Option<(u16, bool)> {
    use SyntheticKey::*;
    let ordinary = match key {
        A => 0x41,
        B => 0x42,
        C => 0x43,
        D => 0x44,
        E => 0x45,
        F => 0x46,
        G => 0x47,
        H => 0x48,
        I => 0x49,
        J => 0x4A,
        K => 0x4B,
        L => 0x4C,
        M => 0x4D,
        N => 0x4E,
        O => 0x4F,
        P => 0x50,
        Q => 0x51,
        R => 0x52,
        S => 0x53,
        T => 0x54,
        U => 0x55,
        V => 0x56,
        W => 0x57,
        X => 0x58,
        Y => 0x59,
        Z => 0x5A,
        Digit0 => 0x30,
        Digit1 => 0x31,
        Digit2 => 0x32,
        Digit3 => 0x33,
        Digit4 => 0x34,
        Digit5 => 0x35,
        Digit6 => 0x36,
        Digit7 => 0x37,
        Digit8 => 0x38,
        Digit9 => 0x39,
        F1 => 0x70,
        F2 => 0x71,
        F3 => 0x72,
        F4 => 0x73,
        F5 => 0x74,
        F6 => 0x75,
        F7 => 0x76,
        F8 => 0x77,
        F9 => 0x78,
        F10 => 0x79,
        F11 => 0x7A,
        F12 => 0x7B,
        F13 => 0x7C,
        F14 => 0x7D,
        F15 => 0x7E,
        F16 => 0x7F,
        F17 => 0x80,
        F18 => 0x81,
        F19 => 0x82,
        F20 => 0x83,
        Keypad0 => 0x60,
        Keypad1 => 0x61,
        Keypad2 => 0x62,
        Keypad3 => 0x63,
        Keypad4 => 0x64,
        Keypad5 => 0x65,
        Keypad6 => 0x66,
        Keypad7 => 0x67,
        Keypad8 => 0x68,
        Keypad9 => 0x69,
        KeypadMultiply => 0x6A,
        KeypadPlus => 0x6B,
        KeypadMinus => 0x6D,
        KeypadDecimal => 0x6E,
        Backspace => 0x08,
        Tab => 0x09,
        KeypadClear => 0x0C,
        Return => 0x0D,
        Escape => 0x1B,
        Space => 0x20,
        Help => 0x2F,
        KeypadDivide => return Some((0x6F, true)),
        KeypadEnter => return Some((0x0D, true)),
        PageUp => return Some((0x21, true)),
        PageDown => return Some((0x22, true)),
        End => return Some((0x23, true)),
        Home => return Some((0x24, true)),
        LeftArrow => return Some((0x25, true)),
        UpArrow => return Some((0x26, true)),
        RightArrow => return Some((0x27, true)),
        DownArrow => return Some((0x28, true)),
        ForwardDelete => return Some((0x2E, true)),
        // OEM keys vary with the layout. Do not guess which key was meant.
        Section | Equal | Minus | RightBracket | LeftBracket | Quote | Semicolon | Backslash
        | Comma | Slash | Period | Grave | KeypadEqual => return None,
    };
    Some((ordinary, false))
}

pub fn chord_supported(key: SyntheticKey, modifiers: SyntheticKeyModifiers) -> bool {
    blocked_chord(modifiers, key, BlockedChordPlatform::Windows).is_none()
        && windows_app_chord_supported(modifiers, key, false)
        && key_code(key).is_some()
}

fn chord_piece(
    key: SyntheticKey,
    mods: SyntheticKeyModifiers,
    desk: bool,
) -> Result<Piece, &'static str> {
    if !chord_supported(key, mods) || !windows_app_chord_supported(mods, key, desk) {
        return Err("key_unsupported");
    }
    let events = chord_events(key, mods).ok_or("key_unsupported")?;
    Ok(Piece { events, text: None })
}

fn chord_events(key: SyntheticKey, mods: SyntheticKeyModifiers) -> Option<Vec<RawInputPost>> {
    let (key, extended) = key_code(key)?;
    let modifiers = [
        (mods.control, 0xA2),
        (mods.option, 0xA4),
        (mods.shift, 0xA0),
    ];
    let mut events: Vec<_> = modifiers
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, key)| vk(*key, false, false))
        .collect();
    events.extend([vk(key, false, extended), vk(key, true, extended)]);
    events.extend(
        modifiers
            .iter()
            .rev()
            .filter(|(on, _)| *on)
            .map(|(_, key)| vk(*key, true, false)),
    );
    Some(events)
}

/// The last release of each key in `events`, by the virtual key that Windows
/// reports for it.
fn key_releases(events: &[RawInputPost]) -> Vec<(u8, RawInputPost)> {
    let mut releases: Vec<(u8, RawInputPost)> = Vec::new();
    for event in events {
        let key = match *event {
            RawInputPost::VirtualKey { key, up: true, .. } => key as u8,
            RawInputPost::Unicode { up: true, .. } => VK_PACKET,
            _ => continue,
        };
        releases.retain(|(known, _)| *known != key);
        releases.push((key, *event));
    }
    releases
}

/// The keyboard of this session, asked until `end`.
struct SessionKeyboard {
    end: Instant,
}

impl SessionKeys for SessionKeyboard {
    fn readable(&self) -> bool {
        desktop_safe() && foreground_safe()
    }
    fn down(&self, key: u8) -> bool {
        async_key_down(key)
    }
    fn person_holds(&self, key: u8) -> bool {
        raw_input_key_down(key)
    }
    fn idle(&self) -> IdleReading {
        super::observer::input_idle()
    }
    fn unlock_without_press(&self) -> Option<u64> {
        raw_input_unlock_without_press()
    }
    fn wait(&self) -> bool {
        std::thread::sleep(Duration::from_millis(1));
        Instant::now() < self.end
    }
}

/// The keys `action` presses, with the release of each.
fn paired_releases(action: &SyntheticAction) -> Result<Vec<(u8, RawInputPost)>, DriverError> {
    let events: Vec<RawInputPost> = match action {
        SyntheticAction::TypeText { text } => split_text(text)
            .ok()
            .map(|pieces| pieces.into_iter().flat_map(|piece| piece.events).collect()),
        SyntheticAction::KeyCombination { key, modifiers } => chord_events(*key, *modifiers),
        _ => None,
    }
    .ok_or(DriverError::Unsupported("paired release of held input"))?;
    Ok(key_releases(&events))
}

fn post_release(releases: &[(u8, RawInputPost)], key: u8) -> bool {
    releases
        .iter()
        .find(|(released, _)| *released == key)
        .is_some_and(|(_, up)| post_own(|| post_input(process_input_tag() as usize, &[*up])) == 1)
}

/// Release the keys `action` may have left down, and check that Windows counts
/// them as up. The call that pressed them runs this as it ends. If the person
/// holds the same key right now, it is released too.
pub(in crate::platform::windows) fn release_held(
    action: &SyntheticAction,
) -> Result<u64, DriverError> {
    let releases = paired_releases(action)?;
    let keys: Vec<u8> = releases.iter().map(|(key, _)| *key).collect();
    note_unseen_input(PUMP_LAG);
    let session = SessionKeyboard {
        end: Instant::now() + RELEASE_WAIT,
    };
    release_until_up(&session, &keys, |key| post_release(&releases, key)).ok_or(
        DriverError::Unsupported("Windows did not confirm the held keys as released"),
    )
}

/// End the booking of the keys `action` may have left down, any time after the
/// call that pressed them.
pub(in crate::platform::windows) fn release_booked(action: &SyntheticAction) -> BookedRelease {
    static LOOKS: UnlockLooks = UnlockLooks::new();
    let Ok(releases) = paired_releases(action) else {
        return BookedRelease::Unconfirmed;
    };
    let keys: Vec<u8> = releases.iter().map(|(key, _)| *key).collect();
    // This also gives the Raw Input thread time to record the person's keys.
    note_unseen_input(PUMP_LAG);
    let session = SessionKeyboard {
        end: Instant::now() + RELEASE_WAIT,
    };
    release_late(&session, &LOOKS, &keys, |key| post_release(&releases, key))
}

/// Press the keys of a shortcut and don't release them, as a call does that
/// ends between the two. The desk check uses it to see the clean-up work.
#[cfg(all(feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub fn desk_leave_down(action: &SyntheticAction) -> bool {
    let SyntheticAction::KeyCombination { key, modifiers } = action else {
        return false;
    };
    let downs: Vec<RawInputPost> = chord_events(*key, *modifiers)
        .unwrap_or_default()
        .into_iter()
        .filter(|event| matches!(event, RawInputPost::VirtualKey { up: false, .. }))
        .collect();
    !downs.is_empty()
        && post_own(|| post_input(process_input_tag() as usize, &downs)) == downs.len()
}

fn read_focus(target: &Binding, text: bool, end: Instant) -> Result<InputFocus, &'static str> {
    let _began = Instant::now();
    let focus = input_focus(
        target.pid(),
        target.target_start,
        target.number,
        target.proof.clone(),
        text.then_some(WINDOWS_CARET_READ_MAX_UTF16),
        end,
    );
    cerebellum_windows::desk_note!(
        "input_focus.read",
        "took={:?} left={:?} with_caret={text} error={:?}",
        _began.elapsed(),
        end.saturating_duration_since(Instant::now()),
        focus.as_ref().err()
    );
    focus.map_err(|error| match error {
        ReadError::Unsupported => "secure_field_focused",
        ReadError::Bound => "caret_too_long",
        _ => "focus_unreadable",
    })
}

/// Proof that the driver reads the focus itself, in front, before every key.
/// It holds because of how [`Sequence`] is made, and nothing outside this
/// module can create one.
#[derive(Debug, Clone, Copy)]
pub struct FocusCheckedInFront(());

impl FocusCheckedInFront {
    pub(in crate::platform::windows) const BY_THE_DRIVER: Self = Self(());
}

impl Plan {
    pub(super) fn new(action: &SyntheticAction, desk: bool) -> Result<Self, &'static str> {
        let (pieces, text) = match action {
            SyntheticAction::TypeText { text } => (split_text(text)?, true),
            SyntheticAction::KeyCombination { key, modifiers } => {
                (vec![chord_piece(*key, *modifiers, desk)?], false)
            }
            _ => return Err("input_unsupported"),
        };
        Ok(Self { pieces, text })
    }

    pub(super) fn len(&self) -> usize {
        self.pieces.len()
    }

    /// Aim at the element that has the focus now.
    fn aim(self, target: &Binding, end: Instant) -> Result<Sequence, &'static str> {
        let focus = read_focus(target, self.text, end)?;
        self.aimed_at(focus)
    }

    fn aimed_at(self, focus: InputFocus) -> Result<Sequence, &'static str> {
        if self.pieces.len() > 1 && focus.caret.is_none() {
            return Err("caret_unavailable");
        }
        Ok(Sequence {
            pieces: self.pieces,
            focus,
            confirmed_caret: None,
            newline_width: None,
            confirmed: 0,
            unverified: 0,
            uncertain: None,
        })
    }
}

/// The input of one action. An app that is already in front has its focus read
/// before the first bracket. One that is behind shows none, so it is read
/// inside the first bracket, before the first key.
pub(super) struct Input {
    /// The app comes forward for each piece and goes back after it.
    comes_forward: bool,
    waiting: Option<Plan>,
    sequence: Option<Sequence>,
    /// See [`crate::platform::FrontedDispatchHooks::known_input_fields`].
    known: Option<Vec<ElementHandle>>,
    /// The field found in front of an app that was behind.
    pub(super) found: Option<ElementHandle>,
}

impl Input {
    pub(super) fn in_front(
        plan: Plan,
        target: &Binding,
        end: Instant,
    ) -> Result<Self, &'static str> {
        Ok(Self {
            comes_forward: false,
            waiting: None,
            sequence: Some(plan.aim(target, end)?),
            known: None,
            found: None,
        })
    }

    pub(super) fn behind(plan: Plan, known: Option<Vec<ElementHandle>>) -> Self {
        Self {
            comes_forward: true,
            waiting: Some(plan),
            sequence: None,
            known,
            found: None,
        }
    }

    pub(super) fn sent(&self) -> Option<&Sequence> {
        self.sequence.as_ref()
    }

    /// Why this piece isn't sent. A field that the conversation doesn't know is
    /// kept for the reply.
    fn refused(&mut self, refusal: front_focus::Refusal) -> SequencePostFailure {
        match refusal {
            front_focus::Refusal::Failed(reason) => failure(reason),
            front_focus::Refusal::Cancelled => SequencePostFailure {
                refusal: ProcessEventRefusal::Cancelled,
                ..failure("cancelled")
            },
            front_focus::Refusal::NotKnown(element) => {
                self.found = Some(element);
                failure("focus_not_known")
            }
        }
    }

    /// Look at the focus of an app that has just come forward, before anything
    /// is sent to it. The first piece finds the field that all of them go to. A
    /// later one only waits: Windows cleared the focus when the app went back,
    /// and the field is compared once more right before the sending.
    fn find_focus<A>(&mut self, app: &A, end: Instant) -> Result<(), SequencePostFailure>
    where
        A: FrontedApp<Reading = InputFocus>,
    {
        if let Some(plan) = self.waiting.take() {
            let (element, focus) = known_field(app, self.known.as_deref(), end)
                .map_err(|refusal| self.refused(refusal))?;
            self.found = Some(element);
            self.sequence = Some(plan.aimed_at(focus).map_err(failure)?);
        } else if self.comes_forward {
            wait_for_focus(app, end).map_err(|refusal| self.refused(refusal))?;
        }
        Ok(())
    }

    pub(super) fn post(
        &mut self,
        index: usize,
        target: &Binding,
        observer: &NativeObserver,
        deadline_ms: u64,
        cutoff: Option<&CutoffGate>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<UnitPosted, SequencePostFailure> {
        let bound = PostBound::new(deadline_ms, cutoff, cancelled);
        let app = InFront {
            target,
            observer,
            bound: &bound,
            text: self.waiting.as_ref().is_some_and(|plan| plan.text),
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            desk: DeskLooks::default(),
        };
        let found = self.find_focus(&app, bound.end);
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        app.desk
            .note(self.known.as_ref().map(Vec::len), found.as_ref().err());
        found?;
        self.sequence
            .as_mut()
            .ok_or_else(|| failure("focus_unreadable"))?
            .deliver(index, target, observer, bound)
    }
}

/// The app that has just come forward, for [`known_field`].
struct InFront<'a> {
    target: &'a Binding,
    observer: &'a NativeObserver,
    bound: &'a PostBound<'a>,
    text: bool,
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    desk: DeskLooks,
}

/// The looks at the focus of an app that has just come forward.
#[cfg(all(feature = "desk-probe", debug_assertions))]
struct DeskLooks {
    began: Instant,
    looks: std::cell::Cell<usize>,
    without_focus: std::cell::Cell<usize>,
    changes: std::cell::Cell<usize>,
    last: std::cell::Cell<Option<u32>>,
    last_change: std::cell::Cell<Option<Duration>>,
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
impl Default for DeskLooks {
    fn default() -> Self {
        Self {
            began: Instant::now(),
            looks: Default::default(),
            without_focus: Default::default(),
            changes: Default::default(),
            last: Default::default(),
            last_change: Default::default(),
        }
    }
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
impl DeskLooks {
    fn look(&self, focus: Option<u32>) {
        self.looks.set(self.looks.get() + 1);
        if focus.is_none() {
            self.without_focus.set(self.without_focus.get() + 1);
        }
        if self.last.replace(focus) != focus {
            self.changes.set(self.changes.get() + 1);
            self.last_change.set(Some(self.began.elapsed()));
        }
    }

    fn note(&self, known: Option<usize>, refused: Option<&SequencePostFailure>) {
        // An app that stays in front isn't asked again.
        if self.looks.get() == 0 && refused.is_none() {
            return;
        }
        let refused = refused.map(|failure| &failure.refusal);
        cerebellum_windows::desk_note!(
            "input_focus.in_front",
            "took={:?} looks={} without_focus={} changes={} last_change_at={:?} known_fields={known:?} refused={refused:?}",
            self.began.elapsed(),
            self.looks.get(),
            self.without_focus.get(),
            self.changes.get(),
            self.last_change.get()
        );
    }
}

impl FrontedApp for InFront<'_> {
    type Reading = InputFocus;

    fn now(&self) -> Instant {
        Instant::now()
    }
    fn pause(&self) {
        std::thread::sleep(Duration::from_millis(1));
    }
    fn undisturbed(&self) -> Result<(), front_focus::Refusal> {
        let failed = |reason| Err(front_focus::Refusal::Failed(reason));
        if (self.bound.cancelled)() {
            Err(front_focus::Refusal::Cancelled)
        } else if let Err(reason) = recipient(self.target, self.bound.deadline) {
            failed(reason)
        } else if self.observer.person() || self.observer.touched() {
            failed("person_active")
        } else if self.observer.held() {
            failed("held_input_unconfirmed")
        } else if self.observer.lost() {
            failed("observer_lost")
        } else {
            Ok(())
        }
    }
    fn focus_window(&self) -> Option<u32> {
        let (_, thread) = self.target.proof.content_window_and_thread();
        let focus = cerebellum_windows::gui_thread_windows(thread).ok()?.focus;
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        self.desk.look(focus);
        focus
    }
    fn read(&self) -> Result<(ElementHandle, InputFocus), &'static str> {
        let focus = read_focus(self.target, self.text, self.bound.end)?;
        Ok((focus.element.clone(), focus))
    }
}

impl Sequence {
    fn read_same_focus(
        &self,
        target: &Binding,
        text: bool,
        end: Instant,
    ) -> Result<InputFocus, &'static str> {
        let focus = read_focus(target, text, end)?;
        if !self.focus.element.same_element(focus.element.as_ref()) {
            return Err("focus_changed");
        }
        Ok(focus)
    }
}

pub(super) fn query(target: &Binding, end: Instant) -> bool {
    target.is_foreground(end) && read_focus(target, false, end).is_ok() && target.is_foreground(end)
}

#[derive(Clone, Copy)]
struct PostBound<'a> {
    /// When to stop posting, which leaves time to restore the person's window.
    end: Instant,
    /// `deadline_ms` as an `Instant`. The recipient is still checked between
    /// `end` and this, to say whether the last piece went to it.
    deadline: Instant,
    deadline_ms: u64,
    cutoff: Option<&'a CutoffGate>,
    cancelled: &'a dyn Fn() -> bool,
}

impl<'a> PostBound<'a> {
    fn new(
        deadline_ms: u64,
        cutoff: Option<&'a CutoffGate>,
        cancelled: &'a dyn Fn() -> bool,
    ) -> Self {
        let deadline = Instant::now() + Duration::from_millis(deadline_ms.saturating_sub(now_ms()));
        let end = cutoff
            .and_then(CutoffGate::reserve_start)
            .map_or(deadline, |reserve| reserve.min(deadline));
        Self {
            end,
            deadline,
            deadline_ms,
            cutoff,
            cancelled,
        }
    }
}

fn recipient(target: &Binding, deadline: Instant) -> Result<(), &'static str> {
    if !desktop_safe() || !target.is_foreground(deadline) {
        return Err("foreground_changed");
    }
    if !target.safe_integrity() {
        return Err("target_elevated");
    }
    Ok(())
}

impl Sequence {
    fn deliver(
        &mut self,
        index: usize,
        target: &Binding,
        observer: &NativeObserver,
        bound: PostBound<'_>,
    ) -> Result<UnitPosted, SequencePostFailure> {
        use super::observer::MARKER;
        let piece = &self.pieces[index];
        recipient(target, bound.deadline).map_err(failure)?;
        self.read_same_focus(target, false, bound.end)
            .map_err(failure)?;
        if observer.person() {
            return Err(failure("person_active"));
        }
        if observer.held() {
            return Err(failure("held_input_unconfirmed"));
        }
        if observer.lost() {
            return Err(failure("observer_lost"));
        }
        let start = if piece.text.is_some() {
            let focus = self
                .read_same_focus(target, true, bound.end)
                .map_err(failure)?;
            if index > 0 && focus.caret != self.confirmed_caret.map(|start| (start, 0)) {
                return Err(failure("caret_changed"));
            }
            if self.focus.caret.is_some() != focus.caret.is_some() {
                return Err(failure("caret_unavailable"));
            }
            focus.caret.map(|(start, _)| start)
        } else {
            None
        };
        let mut events = piece.events.clone();
        // Inserting the sentinel at the tail of the same SendInput call also
        // fences a focus/foreground change during routing of that batch.
        events.push(MARKER);
        let counts = observer.counts();
        recipient(target, bound.deadline).map_err(failure)?;
        if observer.person() || observer.touched() {
            return Err(failure("person_active"));
        }
        if (bound.cancelled)()
            || Instant::now() >= bound.end
            || bound.cutoff.is_some_and(|gate| !gate.begin_post(true))
        {
            return Err(SequencePostFailure {
                refusal: ProcessEventRefusal::Cancelled,
                ..failure("cancelled")
            });
        }
        observer.track_route(target.number);
        let _sending = Instant::now();
        let sent = observer.post(&events);
        cerebellum_windows::desk_note!(
            "input_piece.sent",
            "piece={index} events={} accepted={sent} took={:?} echoes_at_return={:?} person={} left={:?}",
            events.len(),
            _sending.elapsed(),
            {
                let now = observer.counts();
                (now.0 - counts.0, now.1 - counts.1)
            },
            observer.person(),
            bound.end.saturating_duration_since(Instant::now())
        );
        let payload = sent.min(piece.events.len());
        let mut fenced_posts = payload;
        let mut marker_posted = sent == events.len();
        let mut releases_sent = 0;
        // Releases go out whichever window is in front by now. The hook lets
        // through only those of keys that it let down.
        let mut post_releases = |mut ups: Vec<RawInputPost>| {
            let count = ups.len();
            ups.push(MARKER);
            let posted = observer.post(&ups);
            releases_sent += posted.min(count);
            (posted.min(count), posted == ups.len())
        };
        if !marker_posted {
            let (posted, complete) = post_releases(releases(&events[..payload]));
            fenced_posts += posted;
            marker_posted = complete;
        }
        let mut fenced = observer.fence(counts, fenced_posts, bound.deadline_ms) && marker_posted;
        let keys = key_releases(&piece.events);
        let still_held: Vec<_> = keys
            .iter()
            .filter(|(key, _)| observer.automation_held().holds(*key))
            .map(|(_, up)| *up)
            .collect();
        if !still_held.is_empty() {
            let counts = observer.counts();
            let (posted, complete) = post_releases(still_held);
            fenced &= observer.fence(counts, posted, bound.deadline_ms) && complete;
        }
        let held_state = held_after_batch(
            payload,
            fenced,
            observer.automation_held().any(),
            releases_sent,
            || {
                // Our hook passed every release, but another program's hook
                // comes after it and could still have kept one back.
                let keys: Vec<u8> = keys.iter().map(|(key, _)| *key).collect();
                let session = SessionKeyboard {
                    end: (Instant::now() + RELEASE_WAIT).min(bound.deadline),
                };
                release_until_up(&session, &keys, |_| false).is_some()
            },
        );
        let uncertain = |reason| SequencePostFailure {
            posts_returned: payload as u64,
            held_state,
            ..failure(reason)
        };
        cerebellum_windows::desk_note!(
            "input_piece.fenced",
            "piece={index} fenced={fenced} all_since_sending={:?} held={held_state:?} route_changed={} person={} lost={}",
            _sending.elapsed(),
            observer.route_changed(),
            observer.person(),
            observer.lost()
        );
        // The person comes first: their input also keeps our echoes from
        // coming, and it is the reason that the reply has to name.
        let result = if observer.person() {
            Err(uncertain("person_active"))
        } else if !fenced {
            Err(uncertain("observer_lost"))
        } else if sent != events.len()
            || held_state == HeldStateDisposition::Unknown
            || observer.route_changed()
            || recipient(target, bound.deadline).is_err()
        {
            Err(uncertain("piece_uncertain"))
        } else {
            self.confirm_piece(target, observer, &bound, start, piece.text)
                .map_err(uncertain)
        };
        cerebellum_windows::desk_note!(
            "input_piece.end",
            "piece={index} all_since_sending={:?} left={:?} route_changed={} confirmed={} refused={:?}",
            _sending.elapsed(),
            bound.end.saturating_duration_since(Instant::now()),
            observer.route_changed(),
            self.confirmed,
            result.as_ref().err().map(|failure| &failure.refusal)
        );
        observer.stop_tracking_route();
        if result.is_err() && payload != 0 {
            self.uncertain = Some(index + 1);
        }
        result.map(|()| UnitPosted {
            posts_returned: payload as u64,
            generation_verifications: payload as u64,
        })
    }

    fn confirm_piece(
        &mut self,
        target: &Binding,
        observer: &NativeObserver,
        bound: &PostBound<'_>,
        start: Option<usize>,
        text: Option<TextLength>,
    ) -> Result<(), &'static str> {
        loop {
            if observer.person() {
                return Err("person_active");
            }
            if observer.route_changed() || (bound.cancelled)() || Instant::now() >= bound.end {
                return Err("piece_uncertain");
            }
            let track = start.zip(text);
            let focused = self
                .read_same_focus(target, track.is_some(), bound.end)
                .map_err(|_| "piece_uncertain")?;
            if observer.route_changed()
                || recipient(target, bound.deadline).is_err()
                || Instant::now() >= bound.end
            {
                return Err("piece_uncertain");
            }
            if observer.person() {
                return Err("person_active");
            }
            let Some((start, text)) = track else {
                self.unverified += 1;
                return Ok(());
            };
            if let Some((cursor, 0)) = focused.caret {
                if let Some(width) = matches_advance(cursor, start, text, self.newline_width) {
                    if text.newline {
                        self.newline_width = Some(width);
                    }
                    self.confirmed_caret = Some(cursor);
                    self.confirmed += 1;
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn matches_advance(
    cursor: usize,
    start: usize,
    length: TextLength,
    newline_width: Option<usize>,
) -> Option<usize> {
    let width = cursor.checked_sub(start.checked_add(length.body)?)?;
    let matches = if length.newline {
        newline_width.map_or((1..=2).contains(&width), |known| known == width)
    } else {
        width == 0
    };
    matches.then_some(width)
}

/// Compute only the paired ups for the accepted prefix, in reverse order.
fn releases(prefix: &[RawInputPost]) -> Vec<RawInputPost> {
    let mut down = Vec::new();
    for event in prefix {
        match *event {
            RawInputPost::VirtualKey {
                key,
                up: false,
                extended,
            } => down.push(vk(key, true, extended)),
            RawInputPost::Unicode { unit, up: false } => {
                down.push(RawInputPost::Unicode { unit, up: true })
            }
            _ => {
                if down.last() == Some(event) {
                    down.pop();
                }
            }
        }
    }
    down.reverse();
    down
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grapheme_boundaries_keep_emoji_flags_and_combining_text_whole() {
        for (cluster, units) in [("👩‍💻", 5), ("🇳🇱", 4), ("e\u{301}", 2)] {
            let pieces = split_text(&format!("{}{cluster}z", "a".repeat(31))).unwrap();
            assert_eq!(pieces.len(), 2);
            assert_eq!(pieces[0].text.unwrap().body, 31);
            assert_eq!(pieces[1].text.unwrap().body, units + 1);
            assert_eq!(pieces[1].events.len(), (units + 1) * 2);
        }
    }

    #[test]
    fn overlong_grapheme_refuses_the_entire_text() {
        let text = format!("already a piece\nx{}", "\u{301}".repeat(32));
        assert_eq!(split_text(&text).err(), Some("grapheme_too_long"));
    }

    #[test]
    fn line_breaks_end_pieces_and_learn_cr_or_crlf() {
        let pieces = split_text("12\n34\r\n56").unwrap();
        assert_eq!(pieces.len(), 3);
        assert!(pieces[0].text.unwrap().newline && pieces[1].text.unwrap().newline);
        assert!(!pieces[2].text.unwrap().newline);
        for width in [1, 2] {
            let text = pieces[1].text.unwrap();
            assert_eq!(matches_advance(12 + width, 10, text, None), Some(width));
            assert_eq!(
                matches_advance(12 + width, 10, text, Some(width)),
                Some(width)
            );
            assert_eq!(matches_advance(15 - width, 10, text, Some(width)), None);
            assert_eq!(matches_advance(12, 10, text, None), None);
        }
    }

    /// An app that shows its focus only on the third look after it came forward.
    struct SlowApp {
        start: Instant,
        at: std::cell::Cell<u64>,
        shows_focus: bool,
        reads: std::cell::Cell<usize>,
    }

    impl SlowApp {
        fn come_forward(shows_focus: bool) -> Self {
            Self {
                start: Instant::now(),
                at: Default::default(),
                shows_focus,
                reads: Default::default(),
            }
        }

        /// How a piece finds the focus, and how long it waited for that.
        fn asked_by(&self, input: &mut Input) -> (Result<(), ProcessEventRefusal>, u64) {
            let found = input.find_focus(self, self.start + Duration::from_millis(400));
            (found.map_err(|failure| failure.refusal), self.at.get())
        }
    }

    impl FrontedApp for SlowApp {
        type Reading = InputFocus;

        fn now(&self) -> Instant {
            self.start + Duration::from_millis(self.at.get())
        }
        fn pause(&self) {
            self.at.set(self.at.get() + 1);
        }
        fn undisturbed(&self) -> Result<(), front_focus::Refusal> {
            Ok(())
        }
        fn focus_window(&self) -> Option<u32> {
            (self.shows_focus && self.at.get() >= 2).then_some(9)
        }
        fn read(&self) -> Result<(ElementHandle, InputFocus), &'static str> {
            self.reads.set(self.reads.get() + 1);
            let element = crate::app_state::source::RawElement::fixture(1, "AXTextField").handle;
            let caret = Some((0, 0));
            Ok((element.clone(), InputFocus { element, caret }))
        }
    }

    #[test]
    fn windows_later_piece_waits_for_the_focus_of_an_app_that_comes_forward_again() {
        let plan = |text: &str| Plan {
            pieces: split_text(text).unwrap(),
            text: true,
        };
        let text = "a".repeat(40);
        let mut input = Input::behind(plan(&text), None);
        let app = SlowApp::come_forward(true);
        assert_eq!(app.asked_by(&mut input), (Ok(()), 4));
        assert_eq!((app.reads.get(), input.sent().is_some()), (1, true));

        // The second piece: the app went back and comes forward once more.
        let app = SlowApp::come_forward(true);
        assert_eq!(app.asked_by(&mut input), (Ok(()), 4));
        assert_eq!(app.reads.get(), 0, "the field is chosen only once");
        let (found, _) = SlowApp::come_forward(false).asked_by(&mut input);
        assert_eq!(found, Err(failure("focus_unreadable").refusal));

        // An app that was in front stays there, so nothing cleared its focus.
        input.comes_forward = false;
        assert_eq!(
            SlowApp::come_forward(false).asked_by(&mut input),
            (Ok(()), 0)
        );
    }

    #[test]
    fn windows_tab_ends_its_piece_so_that_the_field_is_read_again() {
        let pieces = split_text("user\tsecret\t\tx").unwrap();
        let bodies: Vec<_> = pieces
            .iter()
            .map(|piece| piece.text.unwrap().body)
            .collect();
        assert_eq!(bodies, [5, 7, 1, 1]);
        assert!(pieces.iter().all(|piece| !piece.text.unwrap().newline));
        assert_eq!(
            pieces[0].events[8],
            RawInputPost::Unicode { unit: 9, up: false }
        );
    }

    #[test]
    fn each_key_of_an_action_has_one_release_with_the_code_windows_reports() {
        let chord = chord_events(
            SyntheticKey::KeypadEnter,
            SyntheticKeyModifiers {
                control: true,
                ..SyntheticKeyModifiers::NONE
            },
        )
        .unwrap();
        assert_eq!(
            key_releases(&chord),
            [(0x0D, vk(0x0D, true, true)), (0xA2, vk(0xA2, true, false))]
        );
        assert_eq!(
            key_releases(&split_text("ab\n").unwrap()[0].events),
            [
                (
                    VK_PACKET,
                    RawInputPost::Unicode {
                        unit: u16::from(b'b'),
                        up: true
                    }
                ),
                (0x0D, vk(0x0D, true, false)),
            ]
        );
    }

    #[test]
    fn a_release_is_refused_for_an_action_without_keys() {
        assert_eq!(
            release_held(&SyntheticAction::ClickPointer {
                point: crate::platform::SyntheticPoint { x: 1.0, y: 1.0 },
            }),
            Err(DriverError::Unsupported("paired release of held input"))
        );
        assert_eq!(
            release_booked(&SyntheticAction::ClickPointer {
                point: crate::platform::SyntheticPoint { x: 1.0, y: 1.0 },
            }),
            BookedRelease::Unconfirmed
        );
    }

    #[test]
    fn a_short_chord_post_releases_only_its_still_down_prefix() {
        let chord = chord_piece(
            SyntheticKey::A,
            SyntheticKeyModifiers {
                control: true,
                shift: true,
                ..SyntheticKeyModifiers::NONE
            },
            false,
        )
        .unwrap();
        assert_eq!(
            releases(&chord.events[..3]),
            [
                vk(0x41, true, false),
                vk(0xA0, true, false),
                vk(0xA2, true, false),
            ]
        );
        assert_eq!(
            releases(&chord.events[..4]),
            [vk(0xA0, true, false), vk(0xA2, true, false)]
        );
        assert!(releases(&chord.events).is_empty());
    }
}
