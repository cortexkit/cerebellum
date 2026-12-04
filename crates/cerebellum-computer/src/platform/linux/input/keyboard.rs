//! Plan every XTEST post against one read-only XKB snapshot.

use std::collections::BTreeSet;

use cerebellum_linux::x11::{KeyLevel, KeyboardMap, KeyboardState};
use xkeysym::Keysym;

use crate::platform::blocked_chord::{
    linux_blocked_chord, LinuxChordInput, LinuxFloorKeysym, LinuxResolvedKey,
};
use crate::platform::synthetic::{SyntheticAction, SyntheticKey, SyntheticKeyModifiers};

use super::{ancestors, KeyboardPivot, Sample, Seat};

mod shortcuts;
pub use shortcuts::{read_shortcuts, Shortcuts};

pub const MAP: &str = "keymap_changed";
pub const LOCK_REASON: &str = "lock";
const UNTYPABLE: &str = "character_not_typable";
const GRABBED: &str = "key_grabbed_elsewhere";
const BINDINGS: &str = "shortcut_bindings_unreadable";
const SHIFT: u8 = 1;
const CAPS: u8 = 2;
const CTRL: u8 = 4;
const ALT: u8 = 8;
const SUPER: u8 = 64;

pub struct Plan {
    units: Vec<Vec<Step>>,
    sample: Sample,
    start: KeyboardState,
    lock_variants: u8,
    map: KeyboardMap,
    slave: u16,
    master: u16,
}

#[derive(Clone, Copy)]
pub(super) struct Step {
    code: u8,
    down: bool,
    own_mods: u8,
}

impl Step {
    pub(super) fn code(self) -> u8 {
        self.code
    }

    pub(super) fn down(self) -> bool {
        self.down
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Reason(&'static str),
    Blocked(&'static str),
}

impl From<&'static str> for Refusal {
    fn from(reason: &'static str) -> Self {
        Self::Reason(reason)
    }
}

impl Plan {
    pub(super) fn units(&self) -> impl ExactSizeIterator<Item = &[Step]> {
        self.units.iter().map(Vec::as_slice)
    }

    pub(super) fn sample(&self) -> Sample {
        self.sample
    }

    pub fn preflight(
        seat: &Seat,
        action: &SyntheticAction,
        shortcuts: &Shortcuts,
    ) -> Result<Self, Refusal> {
        let _operation = cerebellum_linux::x11::operation_scope();
        let sample = seat.sample()?;
        let x = &seat.connection;
        let (slave, master) = seat.keyboards()?;
        // XTEST sends from the slave. The master can still carry the map
        // of the keyboard the person used most recently.
        let map = x.keyboard_map_for(slave).map_err(|_| MAP)?;
        let start = x.keyboard_state().map_err(|_| MAP)?;
        let pressed = x.keymap_pressed().map_err(|_| MAP)?;
        if start.latched != 0 || start.latched_group != 0 || seat.sample()?.map != sample.map {
            return Err(MAP.into());
        }
        let keys = Planner {
            map: &map,
            start,
            pressed,
            shortcuts,
        };
        let lock_variants = map
            .codes()
            .filter_map(|code| {
                (map.level(code, start.group, 0)?.keysym == 0xff7f)
                    .then(|| map.modmap(code))
                    .flatten()
            })
            .fold(CAPS, |mask, num| mask | num);
        let units = match action {
            SyntheticAction::TypeText { text } => text
                .chars()
                .map(|ch| keys.text(ch))
                .collect::<Result<_, _>>()?,
            SyntheticAction::KeyCombination { key, modifiers } => {
                vec![keys.chord(*key, *modifiers)?]
            }
            _ => return Err(UNTYPABLE.into()),
        };
        Ok(Self {
            units,
            sample,
            start,
            lock_variants,
            map,
            slave,
            master,
        })
    }

    pub fn probe(
        &self,
        seat: &Seat,
        target: u32,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(), &'static str> {
        let _operation = cerebellum_linux::x11::operation_scope();
        let x = &seat.connection;
        if stopped() {
            return Err("cancelled");
        }
        x.probe_active_keyboard().map_err(|_| GRABBED)?;
        let mut windows = ancestors(x, target).map_err(|_| GRABBED)?;
        // An active client can have focus on its own child, where a passive
        // grab can also intercept the key.
        if let Some(focus) = x.input_focus().map_err(|_| GRABBED)? {
            let chain = ancestors(x, focus).map_err(|_| GRABBED)?;
            if let Some(index) = chain.iter().position(|id| *id == target) {
                windows.extend_from_slice(&chain[..index]);
            }
        }
        let mut keys = BTreeSet::new();
        for step in self.units.iter().flatten() {
            let base = (self.start.effective | step.own_mods) & !self.lock_variants;
            let mut variant = self.lock_variants;
            loop {
                keys.insert((step.code, base | variant));
                if variant == 0 {
                    break;
                }
                variant = (variant - 1) & self.lock_variants;
            }
        }
        for window in windows {
            for &(key, modifiers) in &keys {
                if stopped() {
                    return Err("cancelled");
                }
                x.probe_passive_key(window, key, modifiers)
                    .map_err(|_| GRABBED)?;
            }
        }
        Ok(())
    }

    pub(super) fn check(&self, seat: &Seat, step: Step, posted: bool) -> Result<(), &'static str> {
        let mut expect = self.start;
        expect.base |= step.own_mods;
        expect.effective |= step.own_mods;
        let x = &seat.connection;
        let maps_match = x.keyboard_device_map_matches(self.slave, &self.map) == Ok(true)
            && (!posted || x.keyboard_device_map_matches(self.master, &self.map) == Ok(true));
        let state = x.keyboard_state();
        self.sample.unchanged(seat.sample()?)?;
        if !maps_match || state != Ok(expect) {
            return Err(MAP);
        }
        Ok(())
    }

    pub(super) fn post(
        &self,
        seat: &Seat,
        step: Step,
        pivot: &mut KeyboardPivot,
    ) -> Result<Result<(), &'static str>, cerebellum_linux::x11::Error> {
        seat.post_planned_key(step.code, step.down, &self.map, pivot)
    }
}

trait PlanMap {
    fn codes(&self) -> impl Iterator<Item = u8> + '_;
    fn level(&self, code: u8, group: u8, modifiers: u8) -> Option<KeyLevel>;
}

impl PlanMap for KeyboardMap {
    fn codes(&self) -> impl Iterator<Item = u8> + '_ {
        KeyboardMap::codes(self)
    }

    fn level(&self, code: u8, group: u8, modifiers: u8) -> Option<KeyLevel> {
        KeyboardMap::level(self, code, group, modifiers)
    }
}

struct Planner<'a, M> {
    map: &'a M,
    start: KeyboardState,
    pressed: [u8; 32],
    shortcuts: &'a Shortcuts,
}

pub fn is_down(pressed: &[u8; 32], code: u8) -> bool {
    pressed[usize::from(code / 8)] & (1 << (code % 8)) != 0
}

impl<M: PlanMap> Planner<'_, M> {
    fn text(&self, ch: char) -> Result<Vec<Step>, Refusal> {
        let matches_text = |sym| match ch {
            '\n' | '\r' => sym == 0xff0d,
            '\t' => sym == 0xff09,
            ch => !ch.is_control() && exact_keysym_char(sym) == Some(ch),
        };
        let level3 = self
            .map
            .codes()
            .find_map(|code| {
                let resolved = self
                    .map
                    .level(code, self.start.group, self.start.effective)?;
                (resolved.keysym == 0xfe03)
                    .then_some(resolved.sets_modifiers?)
                    .filter(|bit| {
                        bit.count_ones() == 1 && *bit & (SHIFT | CAPS | CTRL | ALT | SUPER) == 0
                    })
            })
            .unwrap_or(0);
        for mods in [0, SHIFT, level3, SHIFT | level3] {
            let Ok(mut unit) = self.modifiers(mods, level3) else {
                continue;
            };
            let effective = self.start.effective | unit.held;
            let Some((code, sym)) = self.map.codes().find_map(|code| {
                let resolved = self.map.level(code, self.start.group, effective)?;
                (matches_text(resolved.keysym) && !is_down(&self.pressed, code))
                    .then_some((code, resolved))
            }) else {
                continue;
            };
            self.floor(code, sym.keysym, effective, level3)?;
            if sym.sets_modifiers != Some(0) {
                continue;
            }
            return Ok(unit.tap(code));
        }
        Err(UNTYPABLE.into())
    }

    fn chord(&self, key: SyntheticKey, mods: SyntheticKeyModifiers) -> Result<Vec<Step>, Refusal> {
        if mods.windows {
            return Err(UNTYPABLE.into());
        }
        let mask = (if mods.command { SUPER } else { 0 })
            | (if mods.control { CTRL } else { 0 })
            | (if mods.option { ALT } else { 0 })
            | (if mods.shift { SHIFT } else { 0 });
        let mut unit = self.modifiers(mask, 0)?;
        let effective = self.start.effective | unit.held;
        let wanted = keysym(key);
        let (code, level) = self
            .map
            .codes()
            .find_map(|code| {
                let normal = self.map.level(code, self.start.group, 0)?.keysym;
                let actual = self.map.level(code, self.start.group, effective)?;
                ((normal == wanted || actual.keysym == wanted) && !is_down(&self.pressed, code))
                    .then_some((code, actual))
            })
            .ok_or(UNTYPABLE)?;
        self.floor(code, level.keysym, effective, 0)?;
        if level.sets_modifiers != Some(0) {
            return Err(UNTYPABLE.into());
        }
        Ok(unit.tap(code))
    }

    fn modifiers(&self, mask: u8, level3: u8) -> Result<Unit, Refusal> {
        let mut unit = Unit::default();
        for (bit, names) in [
            (SHIFT, [0xffe1, 0xffe2]),
            (CTRL, [0xffe3, 0xffe4]),
            (ALT, [0xffe9, 0xffea]),
            (SUPER, [0xffeb, 0xffec]),
            (level3, [0xfe03, 0xfe03]),
        ] {
            if bit & mask == 0 || bit & self.start.effective != 0 {
                continue;
            }
            let current = self.start.effective | unit.held;
            let code = self
                .map
                .codes()
                .find(|&code| {
                    self.map
                        .level(code, self.start.group, current)
                        .is_some_and(|level| {
                            names.contains(&level.keysym)
                                && level.sets_modifiers == Some(bit)
                                && (!level.clears_locks || self.start.locked & bit == 0)
                                && !is_down(&self.pressed, code)
                        })
                })
                .ok_or(UNTYPABLE)?;
            unit.push(code, bit);
        }
        Ok(unit)
    }

    fn floor(&self, code: u8, sym: u32, effective: u8, level3: u8) -> Result<(), Refusal> {
        let base = self
            .map
            .level(code, self.start.group, 0)
            .map_or(sym, |level| level.keysym);
        let mut meta = false;
        let mut sysrq = false;
        for held in self.map.codes().filter(|&key| is_down(&self.pressed, key)) {
            if let Some(level) = self.map.level(held, self.start.group, effective) {
                meta |= matches!(level.keysym, 0xffe7 | 0xffe8 | 0xffeb..=0xffee);
                sysrq |= level.keysym == 0xff15;
            }
        }
        check_floor(
            sym,
            base,
            effective,
            self.start,
            level3,
            meta,
            sysrq,
            self.shortcuts,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn check_floor(
    sym: u32,
    base: u32,
    effective: u8,
    start: KeyboardState,
    level3: u8,
    meta: bool,
    sysrq: bool,
    shortcuts: &Shortcuts,
) -> Result<(), Refusal> {
    let modifiers = SyntheticKeyModifiers {
        command: effective & SUPER != 0 || meta,
        control: effective & CTRL != 0,
        option: effective & ALT != 0,
        shift: effective & SHIFT != 0,
        windows: false,
    };
    let super_tap = matches!(sym, 0xffe7 | 0xffe8 | 0xffeb..=0xffee);
    for key in [sym, base] {
        let input = if super_tap {
            LinuxChordInput::SuperTap
        } else {
            LinuxChordInput::Key {
                modifiers,
                key: floor_key(key),
                sysrq_held: sysrq,
            }
        };
        if let Some(blocked) = linux_blocked_chord(Some(input)).map_err(|_| MAP)? {
            return Err(Refusal::Blocked(blocked.reason));
        }
        if let Some(reason) = shortcuts.blocked(key, modifiers) {
            return Err(Refusal::Blocked(reason));
        }
    }
    let other_base = start.base & !(SHIFT | level3) != 0;
    if !shortcuts.readable()
        && (modifiers.command
            || modifiers.control
            || modifiers.option
            || other_base
            || !printable(sym))
    {
        return Err(BINDINGS.into());
    }
    Ok(())
}

fn exact_keysym_char(sym: u32) -> Option<char> {
    match sym {
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(sym),
        0x0100_0000..=0x0110_ffff => char::from_u32(sym - 0x0100_0000),
        // These xkeysym 0.2.1 legacy mappings lack an exact U+ annotation in
        // xorgproto-2025.1's keysymdef.h (parentheses mark approximations).
        // Recheck the table against keysymdef.h before updating xkeysym.
        0x08a2..=0x08a3
        | 0x08a6
        | 0x0aac
        | 0x0abc..=0x0abe
        | 0x0aca
        | 0x0acc..=0x0acf
        | 0x0adb..=0x0aeb
        | 0x0ba3
        | 0x0ba6
        | 0x0ba8..=0x0ba9
        | 0x0bc0
        | 0x0bc3
        | 0x0bc6
        | 0x0bd6
        | 0x0bd8
        | 0x0bda
        | 0x0dde
        | 0x0eff => None,
        // Only consult the legacy table. The special-key translations outside
        // this range include keypad aliases, which must not type ordinary text.
        0x0100..=0x20ff => Keysym::new(sym).key_char(),
        _ => None,
    }
}

fn printable(sym: u32) -> bool {
    matches!(sym, 0x20..=0x7e | 0xa0..=0xff)
        || (sym >> 24 == 1 && char::from_u32(sym & 0xff_ffff).is_some_and(|ch| !ch.is_control()))
}

fn floor_key(sym: u32) -> LinuxResolvedKey {
    use LinuxFloorKeysym as F;
    use SyntheticKey as K;
    let special = match sym {
        0xff15 => F::SysRq,
        0x1008ff21 => F::PowerOff,
        0x1008ff2f => F::Sleep,
        0x1008ffa7 => F::Suspend,
        0x1008ffa8 => F::Hibernate,
        0x1008ff61 => F::LogOff,
        0x1008ff2d => F::ScreenSaver,
        _ => {
            return match sym {
                0x4c | 0x6c => LinuxResolvedKey::Synthetic(K::L),
                0xffff => LinuxResolvedKey::Synthetic(K::ForwardDelete),
                0xff08 => LinuxResolvedKey::Synthetic(K::Backspace),
                0xffbe..=0xffc9 => {
                    LinuxResolvedKey::Synthetic(FUNCTION_KEYS[(sym - 0xffbe) as usize])
                }
                _ => LinuxResolvedKey::Other,
            }
        }
    };
    LinuxResolvedKey::Keysym(special)
}

#[derive(Default)]
struct Unit {
    steps: Vec<Step>,
    modifiers: Vec<(u8, u8)>,
    held: u8,
}

impl Unit {
    fn push(&mut self, code: u8, bit: u8) {
        self.steps.push(Step {
            code,
            down: true,
            own_mods: self.held,
        });
        self.modifiers.push((code, bit));
        self.held |= bit;
    }

    fn tap(&mut self, code: u8) -> Vec<Step> {
        self.steps.extend([true, false].map(|down| Step {
            code,
            down,
            own_mods: self.held,
        }));
        for (code, bit) in self.modifiers.drain(..).rev() {
            self.steps.push(Step {
                code,
                down: false,
                own_mods: self.held,
            });
            self.held &= !bit;
        }
        std::mem::take(&mut self.steps)
    }
}

const FUNCTION_KEYS: [SyntheticKey; 20] = {
    use SyntheticKey::*;
    [
        F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20,
    ]
};

fn keysym(key: SyntheticKey) -> u32 {
    use SyntheticKey::*;
    match key {
        A => 0x61,
        B => 0x62,
        C => 0x63,
        D => 0x64,
        E => 0x65,
        F => 0x66,
        G => 0x67,
        H => 0x68,
        I => 0x69,
        J => 0x6a,
        K => 0x6b,
        L => 0x6c,
        M => 0x6d,
        N => 0x6e,
        O => 0x6f,
        P => 0x70,
        Q => 0x71,
        R => 0x72,
        S => 0x73,
        T => 0x74,
        U => 0x75,
        V => 0x76,
        W => 0x77,
        X => 0x78,
        Y => 0x79,
        Z => 0x7a,
        Section => 0xa7,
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
        Equal => 0x3d,
        Minus => 0x2d,
        RightBracket => 0x5d,
        LeftBracket => 0x5b,
        Return => 0xff0d,
        Quote => 0x27,
        Semicolon => 0x3b,
        Backslash => 0x5c,
        Comma => 0x2c,
        Slash => 0x2f,
        Period => 0x2e,
        Tab => 0xff09,
        Space => 0x20,
        Grave => 0x60,
        Backspace => 0xff08,
        Escape => 0xff1b,
        KeypadDecimal => 0xffae,
        KeypadMultiply => 0xffaa,
        KeypadPlus => 0xffab,
        KeypadClear => 0xff9d,
        KeypadDivide => 0xffaf,
        KeypadEnter => 0xff8d,
        KeypadMinus => 0xffad,
        KeypadEqual => 0xffbd,
        Keypad0 => 0xffb0,
        Keypad1 => 0xffb1,
        Keypad2 => 0xffb2,
        Keypad3 => 0xffb3,
        Keypad4 => 0xffb4,
        Keypad5 => 0xffb5,
        Keypad6 => 0xffb6,
        Keypad7 => 0xffb7,
        Keypad8 => 0xffb8,
        Keypad9 => 0xffb9,
        Help => 0xff6a,
        Home => 0xff50,
        PageUp => 0xff55,
        ForwardDelete => 0xffff,
        End => 0xff57,
        PageDown => 0xff56,
        LeftArrow => 0xff51,
        RightArrow => 0xff53,
        DownArrow => 0xff54,
        UpArrow => 0xff52,
        F1 | F2 | F3 | F4 | F5 | F6 | F7 | F8 | F9 | F10 | F11 | F12 | F13 | F14 | F15 | F16
        | F17 | F18 | F19 | F20 => {
            0xffbe
                + FUNCTION_KEYS
                    .iter()
                    .position(|k| *k == key)
                    .expect("listed function key") as u32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SingleKey(u32);

    impl PlanMap for SingleKey {
        fn codes(&self) -> impl Iterator<Item = u8> + '_ {
            [42].into_iter()
        }

        fn level(&self, code: u8, group: u8, modifiers: u8) -> Option<KeyLevel> {
            (code == 42 && group == 0 && modifiers == 0).then_some(KeyLevel {
                keysym: self.0,
                sets_modifiers: Some(0),
                clears_locks: false,
            })
        }
    }

    fn plan_char(keysym: u32, ch: char) -> Result<Vec<(u8, bool, u8)>, Refusal> {
        Planner {
            map: &SingleKey(keysym),
            start: KeyboardState {
                group: 0,
                locked_group: 0,
                base_group: 0,
                latched_group: 0,
                effective: 0,
                base: 0,
                latched: 0,
                locked: 0,
            },
            pressed: [0; 32],
            shortcuts: &Shortcuts::with_no_bindings(),
        }
        .text(ch)
        .map(|steps| {
            steps
                .into_iter()
                .map(|s| (s.code, s.down, s.own_mods))
                .collect()
        })
    }

    #[test]
    fn typing_plan_accepts_legacy_and_unicode_keysyms() {
        for (ch, legacy, unicode) in [('€', 0x20ac, 0x0100_20ac), ('Ł', 0x01a3, 0x0100_0141)] {
            for keysym in [unicode, legacy] {
                assert_eq!(
                    plan_char(keysym, ch).unwrap(),
                    [(42, true, 0), (42, false, 0)]
                );
            }
        }
    }

    #[test]
    fn typing_plan_refuses_a_character_not_in_the_map() {
        assert_eq!(plan_char(0x20ac, '雪'), Err(Refusal::Reason(UNTYPABLE)));
    }

    #[test]
    fn typing_plan_refuses_an_approximate_technical_keysym() {
        // topleftradical is only an approximation for U+250C.
        assert_eq!(plan_char(0x08a2, '┌'), Err(Refusal::Reason(UNTYPABLE)));
    }

    #[test]
    fn typing_plan_refuses_a_printable_keypad_alias() {
        assert_eq!(plan_char(0xffb1, '1'), Err(Refusal::Reason(UNTYPABLE)));
    }

    #[test]
    fn typing_plan_refuses_an_unmapped_keysym() {
        assert_eq!(plan_char(0x0100, 'a'), Err(Refusal::Reason(UNTYPABLE)));
    }

    #[test]
    fn typing_plan_requires_explicit_return_and_tab_keysyms() {
        for (ch, keysym, keypad) in [
            ('\n', 0xff0d, 0xff8d),
            ('\r', 0xff0d, 0xff8d),
            ('\t', 0xff09, 0xff89),
        ] {
            assert_eq!(
                plan_char(keysym, ch).unwrap(),
                [(42, true, 0), (42, false, 0)]
            );
            assert_eq!(plan_char(keypad, ch), Err(Refusal::Reason(UNTYPABLE)));
        }
    }
}
