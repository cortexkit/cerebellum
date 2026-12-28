//! Windows input planning, recipient checks, and the held-key release lane.

use super::{desktop_safe, foreground_safe, now_ms, Binding, NativeObserver};
use crate::app_state::source::ElementHandle;
use crate::dispatch::{CutoffGate, ObservedUnit, UnitPosted};
use crate::platform::blocked_chord::{
    blocked_chord, windows_app_chord_supported, windows_chord_leaves_app, BlockedChordPlatform,
};
use crate::platform::process_event::{
    HeldStateDisposition, ProcessEventRefusal, SequencePostFailure,
};
use crate::platform::synthetic::{SyntheticAction, SyntheticKey, SyntheticKeyModifiers};
use crate::platform::windows::app_state::{input_focus, FocusRead, InputFocus, ReadError};
use crate::platform::windows::front_focus::{self, known_field, wait_for_focus, FrontedApp};
use crate::platform::windows::held_keys::{
    held_after_batch, release_late, release_until_up, SessionKeys, UnlockLooks,
};
use crate::platform::windows::person_input::{
    note_unseen_input, post_own, process_input_tag, PUMP_LAG,
};
pub use crate::platform::windows::typed_text::text_typable;
use crate::platform::windows::typed_text::{
    check_text, split_text, text_releases, without_waiting, Keyboard, LayoutKeys, Stroke,
};
use crate::platform::{BookedRelease, DriverError, IdleReading};
use cerebellum_windows::{
    async_key_down, caps_lock_on, gui_thread_windows, key_character, language_input_methods,
    layout_key, post_input, raw_input_key_down, raw_input_unlock_without_press,
    thread_keyboard_layout, window_owner, HotKey, RawInputPost,
};
use std::cell::Cell;
use std::time::{Duration, Instant};

// Provisional until posting and caret reads are measured inside the bracket.
// An unreviewed build must not advertise these rows.
pub(super) const WINDOWS_CARET_READ_MAX_UTF16: u32 = 4096;
/// Why a shortcut isn't sent that a program has registered since it was allowed
/// as one that stays inside the app.
pub const SHORTCUT_LEAVES_APP: &str = "modifier_chord_needs_foreground";
/// How long Windows may take to count our own keys as up.
const RELEASE_WAIT: Duration = Duration::from_millis(50);
/// How long the caret may take to show a part of a character. An app can keep
/// the first half of an emoji to itself until it has the second, and then the
/// caret never shows it. Such an app gets the further halves of the piece after
/// [`HIDDEN_PART_WAIT`], so that the longest emoji is still done before the app
/// has to go back.
const PART_WAIT: Duration = Duration::from_millis(200);
const HIDDEN_PART_WAIT: Duration = Duration::from_millis(40);
/// A batch already seen by the hook can take longer to reach the field. For a
/// front that needs restoring, this shifts both the restore reserve and its
/// deadline by the same amount: confirmation still ends before the reserve.
const PIECE_CONFIRMATION_EXTRA: Duration = Duration::from_millis(1_500);
const CALL_CONFIRMATION_EXTRA: Duration = Duration::from_secs(10);
/// The virtual key that Windows reports for typed Unicode text.
const VK_PACKET: u8 = 0xE7;

/// What one call to Windows sends.
#[derive(Clone)]
struct Step {
    events: Vec<RawInputPost>,
    /// How far it moves the caret, not counting a line break.
    units: usize,
    /// The next step continues the same character.
    unfinished: bool,
    /// Where in the text it begins, in bytes.
    from: usize,
    batched: bool,
}

/// What is sent after one look at the field, while the app is in front once.
/// The next step goes out when the app has shown the one before.
#[derive(Clone)]
struct Piece {
    steps: Vec<Step>,
    /// It ends with Return.
    newline: bool,
}

#[derive(Clone, Copy)]
struct TextLength {
    body: usize,
    newline: bool,
}

/// What one action sends, before anyone knows where it goes. How a text is sent
/// depends on the keyboard of the field, so it has no pieces yet.
pub(super) struct Plan {
    pieces: Vec<Piece>,
    text: Option<String>,
}

/// The pieces of an action together with the focused element they go to. It
/// can't be made without reading that element with [`read_focus`], which
/// refuses password fields, and nothing but a sequence can post a key.
pub(super) struct Sequence {
    pieces: Vec<Piece>,
    text: Option<String>,
    /// The keyboard that the pieces still to be sent were cut for.
    keyboard: Option<Keyboard>,
    focus: InputFocus,
    confirmed_caret: Option<usize>,
    newline_width: Option<usize>,
    confirmation_extra_left: Duration,
    pub(super) confirmed: usize,
    pub(super) unverified: usize,
    pub(super) uncertain: Option<usize>,
    pub(super) batched: bool,
}

/// The time in front was over before the first key of a piece. Nothing was sent.
const TOO_LATE: &str = "front_time_over";

/// Whether this is a piece that came too late to send anything.
pub(super) fn came_too_late(failure: &SequencePostFailure) -> bool {
    failure.posts_returned == 0
        && matches!(
            &failure.refusal,
            ProcessEventRefusal::WindowServerUnreadable { reason } if reason == TOO_LATE
        )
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

fn post_for(stroke: Stroke) -> RawInputPost {
    match stroke {
        Stroke::Key { key, up } => vk(key.into(), up, false),
        Stroke::Unit { unit, up } => RawInputPost::Unicode { unit, up },
    }
}

/// `paced` says that the field shows its caret, so that each step can wait for
/// the one before.
fn text_pieces(
    text: &str,
    from: usize,
    keyboard: Keyboard,
    paced: bool,
    keys: &impl LayoutKeys,
) -> Vec<Piece> {
    split_text(text, from, keyboard, keys)
        .into_iter()
        .map(|piece| {
            let steps = if paced {
                piece.steps
            } else {
                without_waiting(piece.steps)
            };
            let steps = steps.into_iter().map(|step| Step {
                events: step.strokes.into_iter().map(post_for).collect(),
                units: step.units,
                unfinished: step.unfinished,
                from: step.from,
                batched: step.batched,
            });
            Piece {
                steps: steps.collect(),
                newline: piece.newline,
            }
        })
        .collect()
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

/// Whether this chord acts outside the app that is in front, so that the app's
/// own permission doesn't cover it. Asks Windows again on every call.
pub fn chord_leaves_app(key: SyntheticKey, modifiers: SyntheticKeyModifiers) -> bool {
    windows_chord_leaves_app(modifiers, key, || {
        let Some(hot_key) = chord_events(key, modifiers).as_deref().and_then(hot_key) else {
            return false;
        };
        let reading = cerebellum_windows::try_hot_key(hot_key);
        cerebellum_windows::desk_note!("input_chord.registered", "{hot_key:?} free={reading:?}");
        // 1409 says that a program has it. With any other error it isn't known,
        // which is no reason to send it.
        reading.is_ok()
    })
}

/// The shortcut that Windows would see in these events.
fn hot_key(events: &[RawInputPost]) -> Option<HotKey> {
    let mut hot_key = HotKey {
        key: 0,
        control: false,
        alt: false,
        shift: false,
    };
    for event in events {
        match *event {
            RawInputPost::VirtualKey { key, up: false, .. } => match key {
                0xA2 => hot_key.control = true,
                0xA4 => hot_key.alt = true,
                0xA0 => hot_key.shift = true,
                _ => hot_key.key = key,
            },
            RawInputPost::VirtualKey { up: true, .. } => {}
            _ => return None,
        }
    }
    (hot_key.key != 0).then_some(hot_key)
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
    Ok(one_step(events))
}

/// A piece that is sent in one call and doesn't move a caret.
fn one_step(events: Vec<RawInputPost>) -> Piece {
    Piece {
        steps: vec![Step {
            events,
            units: 0,
            unfinished: false,
            from: 0,
            batched: false,
        }],
        newline: false,
    }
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

/// The keys `action` may have pressed, with the release of each. Text names
/// every key that text is typed with, because the keyboard layout that decided
/// can be another one by now.
fn paired_releases(action: &SyntheticAction) -> Result<Vec<(u8, RawInputPost)>, DriverError> {
    let events: Vec<RawInputPost> = match action {
        SyntheticAction::TypeText { .. } => {
            Some(text_releases().into_iter().map(post_for).collect())
        }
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
/// holds a key of a shortcut right now, it is released too. For text that would
/// be any letter they are typing, and their Shift, so those are left to them.
pub(in crate::platform::windows) fn release_held(
    action: &SyntheticAction,
) -> Result<u64, DriverError> {
    let releases = paired_releases(action)?;
    // This also gives the Raw Input thread time to record the person's keys.
    note_unseen_input(PUMP_LAG);
    let text = matches!(action, SyntheticAction::TypeText { .. });
    let keys: Vec<u8> = releases
        .iter()
        .map(|(key, _)| *key)
        .filter(|key| !(text && raw_input_key_down(*key)))
        .collect();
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

/// What the focus is read for before input.
#[derive(Clone, Copy, Debug)]
struct FocusNeed {
    /// Where the caret is.
    caret: bool,
    /// See [`FocusRead::enters_text`].
    enters_text: bool,
}

/// Only that something in the window has the focus, and that it isn't a password
/// field.
const ANY_FOCUS: FocusNeed = FocusNeed {
    caret: false,
    enters_text: false,
};

/// Whether a shortcut can put characters into a field.
fn enters_text(piece: &Piece) -> bool {
    const V: u16 = 0x56;
    const INSERT: u16 = 0x2D;
    const CLEAR: u16 = 0x0C;
    let Some(chord) = piece.steps.first().and_then(|step| hot_key(&step.events)) else {
        return true;
    };
    if chord.shift && !chord.alt && chord.key == INSERT {
        // The older shortcut for pasting. No key name sends it today.
        return true;
    }
    match (chord.control, chord.alt) {
        // Windows sees AltGr as Control and Alt, and it makes characters.
        (false, false) | (true, true) => {
            matches!(chord.key, 0x20 | 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F)
        }
        (true, false) => chord.key == V,
        // Alt with a number of the keypad enters the character with that code when
        // Alt goes up. Without Num Lock, Clear is the 5 there.
        (false, true) => matches!(chord.key, CLEAR | 0x60..=0x69),
    }
}

fn read_focus(target: &Binding, need: FocusNeed, end: Instant) -> Result<InputFocus, &'static str> {
    read_focus_while(target, need, end, None)
}

fn read_focus_while(
    target: &Binding,
    need: FocusNeed,
    end: Instant,
    stop: Option<&dyn Fn() -> bool>,
) -> Result<InputFocus, &'static str> {
    let _began = Instant::now();
    let recheck = stop.map(|_| {
        let target = target.clone();
        Box::new(move || recipient(&target, end).is_ok()) as Box<dyn FnOnce() -> bool + Send>
    });
    let focus = input_focus(
        target.pid(),
        target.target_start,
        target.number,
        target.proof.clone(),
        FocusRead {
            caret_limit: need.caret.then_some(WINDOWS_CARET_READ_MAX_UTF16),
            enters_text: need.enters_text,
            recheck,
        },
        end,
        stop,
    );
    cerebellum_windows::desk_note!(
        "input_focus.read",
        "took={:?} left={:?} with_caret={} error={:?}",
        _began.elapsed(),
        end.saturating_duration_since(Instant::now()),
        need.caret,
        focus.as_ref().err()
    );
    focus.map_err(|error| match error {
        ReadError::Unsupported => "secure_field_focused",
        ReadError::Bound => "caret_too_long",
        ReadError::NotInspectable if stop.is_some() => "foreground_changed",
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
        match action {
            SyntheticAction::TypeText { text } => {
                check_text(text)?;
                Ok(Self {
                    pieces: Vec::new(),
                    text: Some(text.clone()),
                })
            }
            SyntheticAction::KeyCombination { key, modifiers } => Ok(Self {
                pieces: vec![chord_piece(*key, *modifiers, desk)?],
                text: None,
            }),
            _ => Err("input_unsupported"),
        }
    }

    fn need(&self) -> FocusNeed {
        focus_need(self.text.is_some(), &self.pieces)
    }

    /// Aim at the element that has the focus now.
    fn aim(self, target: &Binding, end: Instant) -> Result<Sequence, &'static str> {
        let focus = read_focus(target, self.need(), end)?;
        Ok(self.aimed_at(focus))
    }

    fn aimed_at(self, focus: InputFocus) -> Sequence {
        Sequence {
            pieces: self.pieces,
            text: self.text,
            keyboard: None,
            focus,
            confirmed_caret: None,
            newline_width: None,
            confirmation_extra_left: CALL_CONFIRMATION_EXTRA,
            confirmed: 0,
            unverified: 0,
            uncertain: None,
            batched: false,
        }
    }
}

fn focus_need(text: bool, pieces: &[Piece]) -> FocusNeed {
    FocusNeed {
        caret: text,
        enters_text: text || pieces.iter().any(enters_text),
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

    /// How many pieces there are, as far as that is known. A text has at least
    /// one, and the first look at its field's keyboard shows the others.
    pub(super) fn pieces(&self) -> usize {
        self.sequence
            .as_ref()
            .map_or(1, |sequence| sequence.pieces.len().max(1))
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
            self.sequence = Some(plan.aimed_at(focus));
        } else if self.comes_forward {
            wait_for_focus(app, end).map_err(|refusal| self.refused(refusal))?;
        }
        Ok(())
    }

    pub(super) fn post<T>(
        &mut self,
        index: usize,
        target: &Binding,
        observer: &NativeObserver,
        observed: ObservedUnit<'_, T>,
    ) -> Result<UnitPosted, SequencePostFailure> {
        let bound = PostBound::new(observed.deadline_ms, observed.cutoff, observed.cancelled);
        let app = InFront {
            target,
            observer,
            bound: &bound,
            need: self.waiting.as_ref().map_or(ANY_FOCUS, Plan::need),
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
            .deliver(
                index,
                &NativeDesk {
                    target,
                    observer,
                    bound,
                },
                observed.confirmation_wait_ms,
            )
    }
}

/// The app that has just come forward, for [`known_field`].
struct InFront<'a> {
    target: &'a Binding,
    observer: &'a NativeObserver,
    bound: &'a PostBound<'a>,
    need: FocusNeed,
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
        let focus = read_focus(self.target, self.need, self.bound.end)?;
        Ok((focus.element.clone(), focus))
    }
}

impl Sequence {
    fn read_same_focus(
        &self,
        desk: &impl PieceDesk,
        caret: bool,
        confirm_until: Option<Instant>,
    ) -> Result<InputFocus, &'static str> {
        let need = FocusNeed {
            caret,
            ..focus_need(self.text.is_some(), &self.pieces)
        };
        let focus = match confirm_until {
            Some(end) => desk.read_confirmation(need, end),
            None => desk.read_focus(need),
        }?;
        if !self.focus.element.same_element(focus.element.as_ref()) {
            return Err("focus_changed");
        }
        Ok(focus)
    }
}

pub(super) fn query(target: &Binding, end: Instant) -> bool {
    target.is_foreground(end)
        && read_focus(target, ANY_FOCUS, end).is_ok()
        && target.is_foreground(end)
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

/// What sending a piece asks of the desk, and what it sends there.
trait PieceDesk: LayoutKeys {
    /// The app is in front, on a desktop that takes input, and has no more
    /// rights than we have.
    fn recipient(&self) -> Result<(), &'static str>;
    /// The focused element, with its caret when `text` is to follow.
    fn read_focus(&self, need: FocusNeed) -> Result<InputFocus, &'static str>;
    fn read_confirmation(&self, need: FocusNeed, end: Instant) -> Result<InputFocus, &'static str>;
    fn window_changed(&self) -> bool;
    fn now(&self) -> Instant;
    fn pause(&self);
    fn post_end(&self) -> Instant;
    fn begin_confirmation(&self, extra: Duration) -> bool;
    fn confirmation_refusal(&self) -> Option<&'static str> {
        if self.person() || self.touched() {
            Some("person_active")
        } else if self.route_changed() || self.window_changed() || self.cancelled() || self.lost() {
            Some("piece_uncertain")
        } else {
            None
        }
    }
    /// The keyboard of the thread that has the focus now.
    fn keyboard(&self) -> Keyboard;
    fn person(&self) -> bool;
    fn touched(&self) -> bool;
    fn held(&self) -> bool;
    fn lost(&self) -> bool;
    fn cancelled(&self) -> bool;
    /// The time for posting is over.
    fn late(&self) -> bool {
        self.now() >= self.post_end()
    }
    /// Whether something that takes `step` would still be done in time.
    fn has_time_for(&self, step: Duration) -> bool;
    /// Commit the front to a press. False once the front has to end.
    fn begin_post(&self) -> bool;
    /// Notice every change of the window in front or of the app's focus from
    /// here on.
    fn track_route(&self);
    fn route_changed(&self) -> bool;
    fn stop_tracking_route(&self);
    fn counts(&self) -> (usize, usize);
    fn post(&self, events: &[RawInputPost]) -> usize;
    /// Wait until our hooks have seen `posted` events since `before`.
    fn fence(&self, before: (usize, usize), posted: usize) -> bool;
    /// Whether our hooks let this key down and not up again.
    fn holds(&self, key: u8) -> bool;
    fn holds_any(&self) -> bool;
    /// Whether Windows counts all of these as up.
    fn counted_up(&self, keys: &[u8]) -> bool;
}

struct NativeDesk<'a> {
    target: &'a Binding,
    observer: &'a NativeObserver,
    bound: PostBound<'a>,
}

/// Whether a layout is an input method of the kind that came before text
/// services. `ImmIsIME` says yes for every layout, also for US English.
fn is_old_input_method(layout: usize) -> bool {
    (layout >> 28) & 0xF == 0xE
}

impl LayoutKeys for NativeDesk<'_> {
    fn key_for(&self, layout: usize, unit: u16) -> Option<(u8, u8)> {
        layout_key(layout, unit).map(|found| (found.key, found.modifiers))
    }
    fn character(&self, layout: usize, key: u8) -> Option<u16> {
        key_character(layout, key)
    }
}

impl PieceDesk for NativeDesk<'_> {
    fn recipient(&self) -> Result<(), &'static str> {
        recipient(self.target, self.bound.deadline)
    }
    fn read_focus(&self, need: FocusNeed) -> Result<InputFocus, &'static str> {
        read_focus(self.target, need, self.bound.end)
    }
    fn read_confirmation(&self, need: FocusNeed, end: Instant) -> Result<InputFocus, &'static str> {
        read_focus_while(
            self.target,
            need,
            end,
            Some(&|| self.confirmation_refusal().is_some()),
        )
    }
    fn window_changed(&self) -> bool {
        super::foreground_window_number() != Some(self.target.number)
    }
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn pause(&self) {
        std::thread::sleep(Duration::from_millis(1));
    }
    fn post_end(&self) -> Instant {
        self.bound.end
    }
    fn begin_confirmation(&self, extra: Duration) -> bool {
        self.bound
            .cutoff
            .is_none_or(|gate| gate.begin_windows_confirmation(extra))
    }
    fn keyboard(&self) -> Keyboard {
        let (_, thread) = self.target.proof.content_window_and_thread();
        // The focused window can belong to another thread than the one around it.
        let layout = gui_thread_windows(thread)
            .ok()
            .and_then(|windows| window_owner(windows.focus?).ok())
            .and_then(|(_, thread)| thread_keyboard_layout(thread));
        Keyboard {
            layout,
            // Which of the newer methods is in use, Windows tells only to the
            // app.
            input_method: layout.is_some_and(|layout| {
                is_old_input_method(layout) || language_input_methods(layout) != Some(0)
            }),
            caps_lock: caps_lock_on(),
        }
    }
    fn person(&self) -> bool {
        self.observer.person()
    }
    fn touched(&self) -> bool {
        self.observer.touched()
    }
    fn held(&self) -> bool {
        self.observer.held()
    }
    fn lost(&self) -> bool {
        self.observer.lost()
    }
    fn cancelled(&self) -> bool {
        (self.bound.cancelled)()
    }
    fn has_time_for(&self, step: Duration) -> bool {
        self.now() + step < self.post_end()
    }
    fn begin_post(&self) -> bool {
        self.bound.cutoff.is_none_or(|gate| gate.begin_post(true))
    }
    fn track_route(&self) {
        self.observer.track_route(self.target.number);
    }
    fn route_changed(&self) -> bool {
        self.observer.route_changed()
    }
    fn stop_tracking_route(&self) {
        self.observer.stop_tracking_route();
    }
    fn counts(&self) -> (usize, usize) {
        self.observer.counts()
    }
    fn post(&self, events: &[RawInputPost]) -> usize {
        self.observer.post(events)
    }
    fn fence(&self, before: (usize, usize), posted: usize) -> bool {
        self.observer.fence(before, posted, self.bound.deadline_ms)
    }
    fn holds(&self, key: u8) -> bool {
        self.observer.automation_held().holds(key)
    }
    fn holds_any(&self) -> bool {
        self.observer.automation_held().any()
    }
    fn counted_up(&self, keys: &[u8]) -> bool {
        let session = SessionKeyboard {
            end: (Instant::now() + RELEASE_WAIT).min(self.bound.deadline),
        };
        release_until_up(&session, keys, |_| false).is_some()
    }
}

struct Confirmation {
    post_end: Instant,
    until: Instant,
    extended: bool,
    extra_used: Duration,
    late_wait: Duration,
}

impl Confirmation {
    fn new(desk: &impl PieceDesk, extra_left: Duration) -> Self {
        let post_end = desk.post_end();
        Self {
            post_end,
            until: post_end + extra_left.min(PIECE_CONFIRMATION_EXTRA),
            extended: false,
            extra_used: Duration::ZERO,
            late_wait: Duration::ZERO,
        }
    }

    fn read_until(&mut self, desk: &impl PieceDesk) -> Option<Instant> {
        let now = desk.now();
        if now < self.post_end {
            return Some(self.post_end);
        }
        if now >= self.until {
            return None;
        }
        if !self.extended {
            self.extended = desk.begin_confirmation(self.until.duration_since(self.post_end));
        }
        self.extended.then_some(self.until)
    }

    fn finished_waiting(&mut self, began: Instant, now: Instant) {
        let until = now.min(self.until);
        if self.extended {
            self.extra_used = until.saturating_duration_since(self.post_end);
            // Count only time after the posting cutoff against the call's
            // extra time, but none of this wait predicts the next post cost.
            self.late_wait = until.saturating_duration_since(began);
        }
    }
}

impl Sequence {
    fn deliver(
        &mut self,
        index: usize,
        desk: &impl PieceDesk,
        confirmation_wait_ms: &Cell<u64>,
    ) -> Result<UnitPosted, SequencePostFailure> {
        let start = self.last_look(index, desk).inspect_err(|_| {
            desk.stop_tracking_route();
        })?;
        let mut confirmation = Confirmation::new(desk, self.confirmation_extra_left);
        let result = self.send(index, start, desk, &mut confirmation);
        self.confirmation_extra_left -= confirmation.extra_used;
        confirmation_wait_ms.set(confirmation.late_wait.as_millis() as u64);
        result
    }

    /// Everything that has to hold for this piece, ending right before it is
    /// sent. Returns where the caret is, for text.
    ///
    /// The app can move its own focus at any moment, for example from a name to
    /// a password. So its focus events are followed from before the last look at
    /// the field, and the last thing asked is whether one came. What can't be
    /// prevented is a move after that: the piece goes to Windows in one call,
    /// and letters that are queued by then reach the field that has the focus
    /// when the app takes them. The hook drops the presses that come after the
    /// event, and nothing more is sent, so it is at most this one piece.
    fn last_look(
        &mut self,
        index: usize,
        desk: &impl PieceDesk,
    ) -> Result<Option<usize>, SequencePostFailure> {
        let text = self.text.is_some();
        desk.recipient().map_err(failure)?;
        self.read_same_focus(desk, false, None).map_err(failure)?;
        if desk.person() {
            return Err(failure("person_active"));
        }
        if desk.held() {
            return Err(failure("held_input_unconfirmed"));
        }
        if desk.lost() {
            return Err(failure("observer_lost"));
        }
        desk.track_route();
        let focus = self.read_same_focus(desk, text, None).map_err(failure)?;
        let start = if text {
            if index > 0 && focus.caret != self.confirmed_caret.map(|start| (start, 0)) {
                return Err(failure("caret_changed"));
            }
            if self.focus.caret.is_some() != focus.caret.is_some() {
                return Err(failure("caret_unavailable"));
            }
            self.cut_for(desk.keyboard(), index, focus.caret.is_some(), desk);
            if self.pieces.len() > 1 && focus.caret.is_none() {
                return Err(failure("caret_unavailable"));
            }
            focus.caret.map(|(start, _)| start)
        } else {
            None
        };
        desk.recipient().map_err(failure)?;
        if desk.person() || desk.touched() {
            return Err(failure("person_active"));
        }
        if desk.cancelled() {
            return Err(SequencePostFailure {
                refusal: ProcessEventRefusal::Cancelled,
                ..failure("cancelled")
            });
        }
        if desk.late() || !desk.begin_post() {
            return Err(failure(TOO_LATE));
        }
        if desk.route_changed() {
            return Err(failure("focus_changed"));
        }
        Ok(start)
    }

    /// Cut what is left of the text, from piece `index` on, into pieces for this
    /// keyboard. Nothing changes if it is the one that they were cut for.
    fn cut_for(&mut self, keyboard: Keyboard, index: usize, paced: bool, keys: &impl LayoutKeys) {
        if self.keyboard == Some(keyboard) {
            return;
        }
        let from = self
            .pieces
            .get(index)
            .and_then(|piece| piece.steps.first())
            .map_or(0, |step| step.from);
        self.cut_rest(keyboard, index, from, paced, keys);
    }

    /// Put the text from byte `from` on into pieces that follow the first
    /// `kept` ones.
    fn cut_rest(
        &mut self,
        keyboard: Keyboard,
        kept: usize,
        from: usize,
        paced: bool,
        keys: &impl LayoutKeys,
    ) {
        let Some(text) = self.text.as_deref() else {
            return;
        };
        let rest = text_pieces(text, from, keyboard, paced, keys);
        cerebellum_windows::desk_note!(
            "input_pieces.cut",
            "kept={kept} further={} {keyboard:x?}",
            rest.len()
        );
        self.pieces.truncate(kept);
        self.pieces.extend(rest);
        self.keyboard = Some(keyboard);
    }

    fn send(
        &mut self,
        index: usize,
        start: Option<usize>,
        desk: &impl PieceDesk,
        confirmation: &mut Confirmation,
    ) -> Result<UnitPosted, SequencePostFailure> {
        let _sending = Instant::now();
        let mut posts_returned = 0;
        let mut held_state = HeldStateDisposition::NoneHeld;
        let result = self.send_steps(index, start, desk, confirmation, |batch| {
            posts_returned += batch.payload as u64;
            held_state = batch.held_state;
        });
        let result = result.map_err(|reason| SequencePostFailure {
            posts_returned,
            held_state,
            ..failure(reason)
        });
        cerebellum_windows::desk_note!(
            "input_piece.end",
            "piece={index} all_since_sending={:?} late={} route_changed={} confirmed={} refused={:?}",
            _sending.elapsed(),
            desk.late(),
            desk.route_changed(),
            self.confirmed,
            result.as_ref().err().map(|failure| &failure.refusal)
        );
        desk.stop_tracking_route();
        if result.is_err() && posts_returned != 0 {
            self.uncertain = Some(index + 1);
        }
        result.map(|()| UnitPosted {
            posts_returned,
            generation_verifications: posts_returned,
        })
    }

    /// Send the steps of a piece, each after the app has shown the one before.
    /// If the time in front ends between two characters, the piece ends there
    /// and the rest of the text follows in new pieces.
    fn send_steps(
        &mut self,
        index: usize,
        start: Option<usize>,
        desk: &impl PieceDesk,
        confirmation: &mut Confirmation,
        mut sent: impl FnMut(&SentBatch),
    ) -> Result<(), &'static str> {
        let Piece { steps, newline } = self.pieces[index].clone();
        let mut caret = start;
        let mut length = TextLength {
            body: 0,
            newline: false,
        };
        let mut part_wait = PART_WAIT;
        let mut longest = Duration::ZERO;
        let mut batched = false;
        for (number, step) in steps.iter().enumerate() {
            let began = desk.now();
            if number != 0 {
                let goes_on = !desk.cancelled() && desk.has_time_for(longest) && desk.begin_post();
                if !goes_on {
                    let shown = start.is_some() && !steps[number - 1].unfinished;
                    let Some(keyboard) = self.keyboard.filter(|_| shown) else {
                        return Err("piece_uncertain");
                    };
                    self.cut_rest(keyboard, index + 1, step.from, true, desk);
                    self.pieces[index].steps.truncate(number);
                    self.pieces[index].newline = false;
                    break;
                }
            }
            let batch = send_batch(index, &step.events, desk);
            sent(&batch);
            batched |= step.batched && batch.payload != 0;
            self.batched |= batched;
            // The person comes first. Their input also keeps our hook from
            // seeing all of our own events, and then the reply has to name the
            // person as the reason, not the hook.
            if desk.person() {
                return Err("person_active");
            } else if !batch.fenced {
                return Err("observer_lost");
            } else if !batch.complete
                || batch.held_state == HeldStateDisposition::Unknown
                || desk.route_changed()
            {
                return Err("piece_uncertain");
            }
            let Some(start) = start else {
                // Without a caret, only the last batch waits for a field
                // read. Still recheck the recipient before another batch.
                if number + 1 < steps.len() && desk.recipient().is_err() {
                    return Err("piece_uncertain");
                }
                continue;
            };
            length.body += step.units;
            length.newline = newline && number + 1 == steps.len();
            if step.unfinished {
                if !self.part_shown(desk, confirmation, start + length.body, part_wait)? {
                    part_wait = HIDDEN_PART_WAIT;
                }
            } else {
                caret = Some(self.wait_for_caret(desk, confirmation, start, length)?);
            }
            longest = longest.max(desk.now().saturating_duration_since(began));
        }
        if start.is_none() {
            self.watch_field(desk, confirmation, false, |_| Some(()))?;
        } else {
            self.confirmed_caret = caret;
        }
        // A batch can advance the caret by the right amount and still have
        // entered the wrong characters.
        if start.is_none() || batched {
            self.unverified += 1;
        } else {
            self.confirmed += 1;
        }
        Ok(())
    }

    /// Whether the caret came to `caret` within `patience`, so that the app has
    /// shown the part of a character that was sent last.
    fn part_shown(
        &self,
        desk: &impl PieceDesk,
        confirmation: &mut Confirmation,
        caret: usize,
        patience: Duration,
    ) -> Result<bool, &'static str> {
        let end = desk.now() + patience;
        self.watch_field(desk, confirmation, true, |found| {
            if found == Some((caret, 0)) {
                Some(true)
            } else {
                (desk.now() >= end).then_some(false)
            }
        })
    }

    /// Look at the field until `arrived` is satisfied with its caret, and stop
    /// as soon as nothing may be sent or believed any more.
    fn watch_field<T>(
        &self,
        desk: &impl PieceDesk,
        confirmation: &mut Confirmation,
        caret: bool,
        arrived: impl FnMut(Option<(usize, usize)>) -> Option<T>,
    ) -> Result<T, &'static str> {
        let began = desk.now();
        let result = self.poll_field(desk, confirmation, caret, arrived);
        confirmation.finished_waiting(began, desk.now());
        result
    }

    fn poll_field<T>(
        &self,
        desk: &impl PieceDesk,
        confirmation: &mut Confirmation,
        caret: bool,
        mut arrived: impl FnMut(Option<(usize, usize)>) -> Option<T>,
    ) -> Result<T, &'static str> {
        let check = || desk.confirmation_refusal().map_or(Ok(()), Err);
        loop {
            check()?;
            let until = confirmation.read_until(desk).ok_or("piece_uncertain")?;
            let read = self.read_same_focus(desk, caret, Some(until));
            // Input or cancellation during a read wins over its result.
            check()?;
            if desk.now() >= until {
                continue;
            }
            let focused = match read {
                Ok(focused) => focused,
                // A web page changes while it takes the text, and a reading can
                // fail for that. Nothing more is sent before one succeeds.
                Err("focus_unreadable") => {
                    desk.pause();
                    continue;
                }
                Err(_) => return Err("piece_uncertain"),
            };
            if let Some(arrived) = arrived(focused.caret) {
                return Ok(arrived);
            }
            desk.pause();
        }
    }

    /// Wait until the caret has moved from `start` by `length`, and say where it
    /// is.
    fn wait_for_caret(
        &mut self,
        desk: &impl PieceDesk,
        confirmation: &mut Confirmation,
        start: usize,
        length: TextLength,
    ) -> Result<usize, &'static str> {
        let known = self.newline_width;
        let (cursor, width) = self.watch_field(desk, confirmation, true, |caret| {
            let (cursor, 0) = caret? else {
                return None;
            };
            matches_advance(cursor, start, length, known).map(|width| (cursor, width))
        })?;
        if length.newline {
            self.newline_width = Some(width);
        }
        Ok(cursor)
    }
}

/// What became of one batch.
struct SentBatch {
    /// How many of its events Windows took.
    payload: usize,
    /// Windows took all of them, and the marker behind them.
    complete: bool,
    /// Our hooks saw everything that was sent.
    fenced: bool,
    held_state: HeldStateDisposition,
}

/// Send `payload` in one call, and release what is still down of it if the call
/// was cut short.
fn send_batch(_index: usize, batch: &[RawInputPost], desk: &impl PieceDesk) -> SentBatch {
    use super::observer::MARKER;
    let mut events = batch.to_vec();
    // Inserting the sentinel at the tail of the same SendInput call also
    // fences a focus/foreground change during routing of that batch.
    events.push(MARKER);
    let counts = desk.counts();
    let _sending = Instant::now();
    let sent = desk.post(&events);
    cerebellum_windows::desk_note!(
        "input_piece.sent",
        "piece={_index} events={} accepted={sent} took={:?} echoes_at_return={:?} person={} late={}",
        events.len(),
        _sending.elapsed(),
        {
            let now = desk.counts();
            (now.0 - counts.0, now.1 - counts.1)
        },
        desk.person(),
        desk.late()
    );
    let payload = sent.min(batch.len());
    let mut fenced_posts = payload;
    let mut marker_posted = sent == events.len();
    let mut releases_sent = 0;
    // Releases go out whichever window is in front by now. The hook lets
    // through only those of keys that it let down.
    let mut post_releases = |mut ups: Vec<RawInputPost>| {
        let count = ups.len();
        ups.push(MARKER);
        let posted = desk.post(&ups);
        releases_sent += posted.min(count);
        (posted.min(count), posted == ups.len())
    };
    if !marker_posted {
        let (posted, complete) = post_releases(releases(&events[..payload]));
        fenced_posts += posted;
        marker_posted = complete;
    }
    let mut fenced = desk.fence(counts, fenced_posts) && marker_posted;
    let keys = key_releases(batch);
    let still_held: Vec<_> = keys
        .iter()
        .filter(|(key, _)| desk.holds(*key))
        .map(|(_, up)| *up)
        .collect();
    if !still_held.is_empty() {
        let counts = desk.counts();
        let (posted, complete) = post_releases(still_held);
        fenced &= desk.fence(counts, posted) && complete;
    }
    let held_state = held_after_batch(payload, fenced, desk.holds_any(), releases_sent, || {
        // Our hook passed every release, but another program's hook
        // comes after it and could still have kept one back.
        let keys: Vec<u8> = keys.iter().map(|(key, _)| *key).collect();
        desk.counted_up(&keys)
    });
    cerebellum_windows::desk_note!(
        "input_piece.fenced",
        "piece={_index} fenced={fenced} all_since_sending={:?} held={held_state:?} route_changed={} person={} lost={}",
        _sending.elapsed(),
        desk.route_changed(),
        desk.person(),
        desk.lost()
    );
    SentBatch {
        payload,
        complete: sent == events.len(),
        fenced,
        held_state,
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
mod tests;
