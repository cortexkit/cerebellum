//! Which mouse event at the hook is the move or wheel turn we just sent.
//!
//! Our events carry a private tag. Parallels, and perhaps other virtual
//! machines, puts a tag of its own on every injected mouse event. Without its
//! tag our own move looks like the person's hand on the mouse, and the action
//! stops itself. So one event without our tag may count as ours, when nothing
//! about it differs from what we sent and it comes at the only moment at which
//! ours can come. Anything else is the person.
//!
//! A person's event can't hide behind this. Hardware isn't marked as injected.
//! A program that repeats a person's mouse as injected input would have to hit
//! the same pixel, with the same wheel amount, between our event and the marker
//! behind it in the same `SendInput` call. Should it still take the place of
//! ours, then ours comes second and counts as the person, which stops us.

pub(super) const WM_MOUSEMOVE: u32 = 0x0200;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_MOUSEHWHEEL: u32 = 0x020E;

/// The event we are about to send, as the hook will show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PointerEcho {
    pub(super) message: u32,
    pub(super) point: (i32, i32),
    /// How far the wheel turns; `None` for anything but the wheel.
    pub(super) wheel: Option<i32>,
    pub(super) release: bool,
}

/// A mouse event at the hook that doesn't carry our tag.
#[derive(Clone, Copy, Debug)]
pub(super) struct Untagged {
    pub(super) message: u32,
    pub(super) point: (i32, i32),
    /// The hook's `mouseData`, whose high word is the wheel amount.
    pub(super) data: u32,
    pub(super) injected: bool,
    /// The person has already used the keyboard or mouse in this sequence.
    pub(super) after_person: bool,
}

/// The one event that is on its way, for one observer.
#[derive(Debug, Default)]
pub(super) struct PointerSlot {
    expected: Option<PointerEcho>,
    tags_are_replaced: bool,
}

impl PointerSlot {
    /// This observer's own heartbeat came back without its tag. An earlier
    /// observer's says nothing: the program that replaces tags may be gone.
    pub(super) fn tags_are_replaced(&mut self) {
        self.tags_are_replaced = true;
    }

    pub(super) fn expect(&mut self, echo: PointerEcho) {
        self.expected = Some(echo);
    }

    /// Whether an event of ours is on its way.
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    pub(super) fn awaits(&self) -> bool {
        self.expected.is_some()
    }

    /// The marker behind our event has come, so our event can't come any more.
    pub(super) fn close(&mut self) {
        self.expected = None;
    }

    /// An event with our tag has come. It uses the slot up.
    pub(super) fn take_tagged(&mut self) -> Option<PointerEcho> {
        self.expected.take()
    }

    /// Take `event` for ours, once, or leave it to the person.
    pub(super) fn take_untagged(&mut self, event: Untagged) -> Option<PointerEcho> {
        let expected = self.expected?;
        let same_kind = match event.message {
            // A button is never taken without its tag: a press or release that
            // isn't ours would be lost, or ours would stay down.
            WM_MOUSEMOVE => expected.wheel.is_none(),
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                expected.wheel == Some(i32::from((event.data >> 16) as u16 as i16))
            }
            _ => false,
        };
        let ours = self.tags_are_replaced
            && event.injected
            && !event.after_person
            && same_kind
            && event.message == expected.message
            && event.point == expected.point;
        ours.then(|| self.expected.take()).flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POINT: (i32, i32) = (700, -40);
    const MOVE: PointerEcho = PointerEcho {
        message: WM_MOUSEMOVE,
        point: POINT,
        wheel: None,
        release: false,
    };
    const TURN: PointerEcho = PointerEcho {
        message: WM_MOUSEWHEEL,
        wheel: Some(-360),
        ..MOVE
    };

    /// `echo` as the hook shows it on a machine that replaces tags.
    fn seen(echo: PointerEcho) -> Untagged {
        Untagged {
            message: echo.message,
            point: echo.point,
            data: u32::from(echo.wheel.unwrap_or(0) as i16 as u16) << 16,
            injected: true,
            after_person: false,
        }
    }

    fn slot(echo: PointerEcho) -> PointerSlot {
        let mut slot = PointerSlot::default();
        slot.tags_are_replaced();
        slot.expect(echo);
        slot
    }

    #[test]
    fn windows_our_own_move_and_wheel_turn_are_ours_without_their_tag_once() {
        let sideways = PointerEcho {
            message: WM_MOUSEHWHEEL,
            wheel: Some(120),
            ..MOVE
        };
        for echo in [MOVE, TURN, sideways] {
            let mut slot = slot(echo);
            assert_eq!(slot.take_untagged(seen(echo)), Some(echo));
            // The same event at the same pixel again is someone else's.
            assert_eq!(slot.take_untagged(seen(echo)), None);
            assert_eq!(slot.take_tagged(), None);
        }
    }

    #[test]
    fn windows_untagged_event_that_differs_in_anything_is_the_person() {
        for (what, sent, event) in [
            (
                "another pixel",
                MOVE,
                Untagged {
                    point: (POINT.0, POINT.1 + 1),
                    ..seen(MOVE)
                },
            ),
            (
                "hardware",
                MOVE,
                Untagged {
                    injected: false,
                    ..seen(MOVE)
                },
            ),
            (
                "the person came just before",
                MOVE,
                Untagged {
                    after_person: true,
                    ..seen(MOVE)
                },
            ),
            (
                "another wheel amount",
                TURN,
                seen(PointerEcho {
                    wheel: Some(-120),
                    ..TURN
                }),
            ),
            (
                "the other wheel",
                TURN,
                seen(PointerEcho {
                    message: WM_MOUSEHWHEEL,
                    ..TURN
                }),
            ),
            ("a move while the wheel is awaited", TURN, seen(MOVE)),
            ("a turn while a move is awaited", MOVE, seen(TURN)),
        ] {
            let mut slot = slot(sent);
            assert_eq!(slot.take_untagged(event), None, "{what}");
            // It doesn't use up the slot either: ours is still on its way.
            assert_eq!(slot.take_untagged(seen(sent)), Some(sent), "{what}");
        }
    }

    #[test]
    fn windows_untagged_event_is_ours_only_between_our_event_and_its_marker() {
        let mut slot = PointerSlot::default();
        slot.tags_are_replaced();
        assert_eq!(slot.take_untagged(seen(MOVE)), None, "before our post");
        slot.expect(MOVE);
        slot.close();
        assert_eq!(slot.take_untagged(seen(MOVE)), None, "after our marker");
    }

    #[test]
    fn windows_untagged_event_is_the_person_where_tags_are_kept() {
        let mut slot = PointerSlot::default();
        slot.expect(MOVE);
        assert_eq!(slot.take_untagged(seen(MOVE)), None);
        assert_eq!(slot.take_tagged(), Some(MOVE));
    }

    #[test]
    fn windows_button_is_never_ours_without_its_tag() {
        // Left, right, middle and side buttons, down and up.
        for message in [
            0x0201, 0x0202, 0x0204, 0x0205, 0x0207, 0x0208, 0x020B, 0x020C,
        ] {
            let button = PointerEcho {
                message,
                release: message % 3 == 2,
                ..MOVE
            };
            let mut slot = slot(button);
            assert_eq!(slot.take_untagged(seen(button)), None, "{message:#x}");
            assert_eq!(slot.take_tagged(), Some(button));
        }
    }
}
