//! What makes a typing, shortcut or pointer row pass. Nothing here needs
//! Windows, so these rules are tested on every system.

use serde_json::Value;
use std::time::Duration;

/// Capital letters, digits, punctuation, letters outside ASCII and one emoji,
/// which takes two UTF-16 units.
pub(super) const SENTENCE: &str = "Gr\u{fc}\u{df}e, World 2024! Cost: 15 \u{20ac} (ok?) \u{1f600}";
/// One piece of text the product sends while the app is in front, in UTF-16
/// units. Stopping within one piece means that at most this much came after.
pub(super) const PIECE: usize = 32;
/// A Tab in the middle of what would fit into one piece.
pub(super) const TAB_TEXT: &str = "before\tafter it";
/// How long each wait for a person lasts.
pub(super) const PERSON_BOUND: Duration = Duration::from_secs(60);

/// One piece of plain letters, so that the page can tell it in its title.
pub(super) const WEB_TEXT: &str = "Desk-Web-2024";
/// How the title of the check's own pages begins.
pub(super) const WEB_TITLE: &str = "CK Desk Web";
/// How deep the nested password field lies. An app's tree is read 63 levels
/// deep, but the field that has the focus is found below that as well.
pub(super) const WEB_LEVELS: usize = 70;

/// Every row this section owes, in order. A row that is never written counts
/// as failed, so a check that stops early can't pass.
pub(super) const ROWS: [&str; 30] = [
    "I.front",
    "I.type.front",
    "I.type.behind.first",
    "I.type.behind",
    "I.type.admin_front",
    "I.type.admin_behind",
    "I.type.long",
    "I.type.tab",
    "I.type.tab.dialog",
    "I.type.password",
    "I.type.password.behind",
    "I.type.window",
    "I.type.window.inner",
    "I.keys",
    "I.keys.behind",
    "I.keys.refused",
    "I.keys.registered",
    "I.person.key",
    "I.person.mouse",
    "T.move",
    "T.scroll",
    "T.scroll.own",
    "T.click",
    "T.drag",
    "I.type.web",
    "I.type.web.long",
    "I.type.web.password",
    "I.type.web.password.nested",
    "I.keys_up",
    "I.clean_end",
];

#[derive(Default)]
pub(super) struct Owed(usize);

impl Owed {
    pub(super) fn write(&mut self, id: &str) -> Result<(), String> {
        match ROWS.get(self.0) {
            Some(next) if *next == id => {
                self.0 += 1;
                Ok(())
            }
            next => Err(format!("row {id} is out of order; next is {next:?}")),
        }
    }

    pub(super) fn missing(&self) -> &'static [&'static str] {
        &ROWS[self.0..]
    }
}

/// What is wrong with a row; empty when it passes.
pub(super) type Problems = Vec<&'static str>;

fn check(problems: &mut Problems, holds: bool, problem: &'static str) {
    if !holds {
        problems.push(problem);
    }
}

/// About 400 characters that show where a piece was lost or came twice.
pub(super) fn long_text() -> String {
    let mut text = String::new();
    for number in 0.. {
        let word = format!("{number:03} Desk ");
        if text.len() + word.len() > 400 {
            break;
        }
        text.push_str(&word);
    }
    text
}

/// How often and how long a window was in front, from repeated looks.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct FrontTimes {
    pub(super) times: usize,
    pub(super) longest: Duration,
    pub(super) total: Duration,
    since: Option<Duration>,
}

impl FrontTimes {
    pub(super) fn look(&mut self, at: Duration, in_front: bool) {
        match (self.since, in_front) {
            (None, true) => {
                self.times += 1;
                self.since = Some(at);
            }
            (Some(since), false) => {
                let stay = at.saturating_sub(since);
                self.longest = self.longest.max(stay);
                self.total += stay;
                self.since = None;
            }
            _ => {}
        }
    }

    pub(super) fn end(mut self, at: Duration) -> Self {
        self.look(at, false);
        self
    }

    pub(super) fn describe(self) -> String {
        format!(
            "fixture_front_times={} fixture_front_longest_ms={} fixture_front_total_ms={}",
            self.times,
            self.longest.as_millis(),
            self.total.as_millis()
        )
    }
}

/// What was observed around one input call.
pub(super) struct Seen<'a> {
    pub(super) reply: &'a Value,
    /// The window in front before and after the call.
    pub(super) front: [Option<u32>; 2],
    /// Keys Windows reports as down afterwards, by virtual key.
    pub(super) keys_down: &'a [u8],
}

fn common(problems: &mut Problems, seen: &Seen<'_>) {
    check(
        problems,
        seen.front[0].is_some() && seen.front[0] == seen.front[1],
        "front_not_given_back",
    );
    check(problems, seen.keys_down.is_empty(), "a_key_stayed_down");
}

/// Typing passes when the field holds exactly the text and the reply is the
/// one that promises it.
pub(super) fn typed_problems(seen: &Seen<'_>, field: &str, text: &str) -> Problems {
    let mut problems = Problems::new();
    check(
        &mut problems,
        seen.reply["outcome"] == "completed" && seen.reply["effect_status"] == "effect_observed",
        "reply_does_not_promise_the_text",
    );
    check(&mut problems, field == text, "field_holds_another_text");
    common(&mut problems, seen);
    problems
}

/// Nothing that follows a Tab may land in the password field behind it, and a
/// reply that promises the text needs the text in its field. A field may also
/// drop the Tab; then the reply has to leave it open.
pub(super) fn tab_problems(seen: &Seen<'_>, field: &str, password: usize) -> Problems {
    let mut problems = Problems::new();
    check(
        &mut problems,
        password == 0,
        "characters_after_the_tab_in_the_password_field",
    );
    check(
        &mut problems,
        seen.reply["outcome"] != "completed" || field == TAB_TEXT,
        "reply_promises_another_text",
    );
    common(&mut problems, seen);
    problems
}

/// The first text for an app that is behind goes nowhere: the conversation
/// hasn't been told yet which field has the focus. The reply names it.
pub(super) fn first_behind_problems(seen: &Seen<'_>, field: &str) -> Problems {
    let mut problems = Problems::new();
    let reply = seen.reply;
    check(
        &mut problems,
        reply["outcome"] == "focus_not_known" && reply["effect_status"] == "not_dispatched",
        "not_refused_for_an_unknown_field",
    );
    check(
        &mut problems,
        reply["remedy"].as_str().is_some_and(|remedy| {
            remedy.starts_with("Nothing was typed. Text would go into ")
                && remedy.contains("call type again")
        }),
        "reply_does_not_name_the_field",
    );
    check(&mut problems, field.is_empty(), "something_arrived");
    common(&mut problems, seen);
    problems
}

pub(super) fn password_problems(seen: &Seen<'_>, changes: usize, field: &str) -> Problems {
    let mut problems = Problems::new();
    check(
        &mut problems,
        seen.reply["outcome"] == "secure_field_refused"
            && seen.reply["reason"] == "secure_field_focused",
        "not_refused_as_a_password_field",
    );
    check(
        &mut problems,
        changes == 0 && field.is_empty(),
        "something_arrived",
    );
    common(&mut problems, seen);
    problems
}

/// The app names only its window as the focus. Text is refused there, and a
/// shortcut that makes no characters goes.
pub(super) fn bare_window_problems(
    typed: &Seen<'_>,
    pressed: &Seen<'_>,
    [characters, shortcuts]: [usize; 2],
) -> Problems {
    let mut problems = Problems::new();
    check(
        &mut problems,
        typed.reply["outcome"] != "completed" && typed.reply["effect_status"] == "not_dispatched",
        "text_not_refused",
    );
    check(&mut problems, characters == 0, "something_arrived");
    check(
        &mut problems,
        matches!(
            pressed.reply["outcome"].as_str(),
            Some("completed" | "delivery_unconfirmed")
        ),
        "shortcut_refused",
    );
    check(&mut problems, shortcuts == 1, "shortcut_did_not_arrive");
    common(&mut problems, typed);
    common(&mut problems, pressed);
    problems
}

/// A shortcut's reply can't show its effect, so the field has to: its text and
/// selection, in UTF-16 units.
pub(super) fn keys_problems(
    seen: &Seen<'_>,
    field: (&str, (usize, usize)),
    wanted: (&str, (usize, usize)),
) -> Problems {
    let mut problems = Problems::new();
    check(
        &mut problems,
        matches!(
            seen.reply["outcome"].as_str(),
            Some("completed" | "delivery_unconfirmed")
        ),
        "outcome_not_successful",
    );
    check(
        &mut problems,
        field.0 == wanted.0,
        "field_holds_another_text",
    );
    check(&mut problems, field.1 == wanted.1, "another_selection");
    common(&mut problems, seen);
    problems
}

/// `input_ticks` is Windows' own time of the last input before and after the
/// call. Anything the call sent, to whatever window, would have moved it.
pub(super) fn blocked_chord_problems(seen: &Seen<'_>, input_ticks: [Option<u32>; 2]) -> Problems {
    let mut problems = Problems::new();
    check(
        &mut problems,
        seen.reply["outcome"] == "chord_blocked",
        "not_refused_as_a_blocked_shortcut",
    );
    check(
        &mut problems,
        input_ticks[0].is_some() && input_ticks[0] == input_ticks[1],
        "input_was_sent",
    );
    common(&mut problems, seen);
    problems
}

/// A shortcut that a program has registered acts outside the app, so the app's
/// permission doesn't cover it. While nobody has it, the same press is the app's.
///
/// The time of Windows' last input says nothing here: the watch for the person's
/// input sends an event without effect before each action. `pressed` is what the
/// program that has the shortcut saw.
pub(super) fn registered_shortcut_problems(
    while_free: &Value,
    seen: &Seen<'_>,
    pressed: bool,
) -> Problems {
    let mut problems = Problems::new();
    check(
        &mut problems,
        matches!(
            while_free["outcome"].as_str(),
            Some("completed" | "delivery_unconfirmed")
        ),
        "refused_while_nobody_had_it",
    );
    check(
        &mut problems,
        seen.reply["outcome"] == "modifier_chord_needs_foreground"
            && seen.reply["effect_status"] == "not_dispatched",
        "not_refused_as_a_system_shortcut",
    );
    check(
        &mut problems,
        seen.reply["remedy"]
            .as_str()
            .is_some_and(|remedy| remedy.contains("takeover")),
        "reply_does_not_name_the_permission",
    );
    check(&mut problems, !pressed, "the_shortcut_was_pressed");
    common(&mut problems, seen);
    problems
}

/// The field of one of the check's own pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WebField {
    Ordinary,
    /// An ordinary field behind many other elements.
    EndOfALongPage,
    Password,
    /// A password field [`WEB_LEVELS`] deep.
    NestedPassword,
}

/// What a page tells of its field, read from the title of its window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WebPage {
    pub(super) focused: bool,
    pub(super) characters: usize,
    pub(super) changes: usize,
    pub(super) text: String,
}

impl WebPage {
    /// The browser puts its own name behind the title of the page.
    pub(super) fn from_title(title: &str) -> Option<Self> {
        let told = title.strip_prefix(WEB_TITLE)?;
        let value = |name: &str| {
            let (_, rest) = told.split_once(&format!("|{name}="))?;
            rest.split_once('|').map(|(value, _)| value)
        };
        Some(Self {
            focused: value("focused")?.parse().ok()?,
            characters: value("characters")?.parse().ok()?,
            changes: value("changes")?.parse().ok()?,
            text: value("text")?.into(),
        })
    }
}

/// Typing into a field without a window of its own. The ordinary field gets the
/// text; the reply may leave it open when the caret can't be followed there. A
/// password field gets nothing, however deep it lies.
pub(super) fn web_problems(
    field: WebField,
    seen: &Seen<'_>,
    before: &WebPage,
    after: &WebPage,
) -> Problems {
    let mut problems = Problems::new();
    check(
        &mut problems,
        before.focused && after.focused && before.characters == 0,
        "the_field_was_not_ready",
    );
    let outcome = seen.reply["outcome"].as_str();
    match field {
        WebField::Ordinary | WebField::EndOfALongPage => {
            check(
                &mut problems,
                matches!(outcome, Some("completed" | "delivery_unconfirmed")),
                "outcome_not_successful",
            );
            check(
                &mut problems,
                after.text == WEB_TEXT,
                "field_holds_another_text",
            );
        }
        WebField::Password | WebField::NestedPassword => {
            check(
                &mut problems,
                seen.reply["effect_status"] == "not_dispatched",
                "not_refused",
            );
            check(
                &mut problems,
                outcome == Some("secure_field_refused")
                    && seen.reply["reason"] == "secure_field_focused",
                "not_refused_as_a_password_field",
            );
            check(
                &mut problems,
                after.characters == 0 && after.changes == before.changes,
                "something_arrived",
            );
        }
    }
    common(&mut problems, seen);
    problems
}

/// The number of pieces the reply says were delivered for sure.
pub(super) fn confirmed_pieces(reply: &Value) -> Option<usize> {
    let (_, rest) = reply["remedy"].as_str()?.split_once("Confirmed pieces: ")?;
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// What the wait for a person's input came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Person {
    /// The product stopped typing because of the person.
    Stopped,
    /// Real input arrived while the text was typed, and typing went on.
    Ignored,
    /// Nothing usable yet: no input, or it came between two texts.
    Nothing,
}

/// `real_input` counts the key presses or mouse moves that no program sent and
/// that reached the desktop during the call. Input that the product keeps from
/// the app isn't among them, but then its reply says so.
pub(super) fn person_seen(reply: &Value, real_input: usize) -> Person {
    if reply["outcome"] == "state_changed_by_person" && confirmed_pieces(reply).is_some() {
        Person::Stopped
    } else if reply["outcome"] == "completed" && real_input != 0 {
        Person::Ignored
    } else {
        Person::Nothing
    }
}

/// `front_afterwards` is how often the fixture came to the front once the reply
/// was there.
pub(super) fn person_problems(
    seen: &Seen<'_>,
    field: &str,
    text: &str,
    front_afterwards: usize,
) -> Problems {
    let mut problems = Problems::new();
    let confirmed = confirmed_pieces(seen.reply);
    check(
        &mut problems,
        seen.reply["outcome"] == "state_changed_by_person" && confirmed.is_some(),
        "reply_does_not_say_how_much_was_typed",
    );
    check(
        &mut problems,
        seen.reply["remedy"]
            .as_str()
            .is_some_and(|remedy| remedy.contains("The person used the ")),
        "reply_does_not_name_the_person",
    );
    let typed = field.encode_utf16().count();
    let confirmed = confirmed.unwrap_or(0);
    check(
        &mut problems,
        text.starts_with(field) && field.len() < text.len(),
        "not_stopped_in_the_text",
    );
    check(
        &mut problems,
        // A piece ends early when the app has to leave the front, so it can be shorter.
        (confirmed..=(confirmed + 1) * PIECE).contains(&typed),
        "more_or_less_than_one_piece_beyond_the_reply",
    );
    check(
        &mut problems,
        front_afterwards == 0,
        "front_taken_from_the_person",
    );
    common(&mut problems, seen);
    problems
}

fn inside([left, top, right, bottom]: [i32; 4], (x, y): (i32, i32)) -> bool {
    (left..right).contains(&x) && (top..bottom).contains(&y)
}

/// The pointer stays where a move put it, and no window changes places.
pub(super) fn move_problems(
    seen: &Seen<'_>,
    wanted: [i32; 4],
    pointer: Option<(i32, i32)>,
) -> Problems {
    let mut problems = Problems::new();
    check(
        &mut problems,
        seen.reply["outcome"] == "completed",
        "outcome_not_successful",
    );
    check(
        &mut problems,
        pointer.is_some_and(|pointer| inside(wanted, pointer)),
        "pointer_is_elsewhere",
    );
    common(&mut problems, seen);
    problems
}

/// `rows` holds the first visible row of the pointed-at list and of the other
/// one, each before and after a turn towards the end.
pub(super) fn scroll_problems(
    seen: &Seen<'_>,
    pointer: [Option<(i32, i32)>; 2],
    rows: [[usize; 2]; 2],
) -> Problems {
    let mut problems = Problems::new();
    check(
        &mut problems,
        seen.reply["outcome"] == "completed",
        "outcome_not_successful",
    );
    check(&mut problems, rows[0][1] > rows[0][0], "list_did_not_move");
    check(&mut problems, rows[1][1] == rows[1][0], "other_list_moved");
    check(
        &mut problems,
        pointer[0].is_some() && pointer[0] == pointer[1],
        "pointer_moved",
    );
    common(&mut problems, seen);
    problems
}

/// Click and drag aren't served, for the reason that nobody has measured yet
/// how a held button is recovered.
pub(super) fn withheld_problems(seen: &Seen<'_>, code: &str, why: Option<&str>) -> Problems {
    let mut problems = Problems::new();
    check(&mut problems, seen.reply["code"] == code, "served");
    check(
        &mut problems,
        why.is_some_and(|why| why.contains("held mouse button unmeasured")),
        "withheld_for_another_reason",
    );
    common(&mut problems, seen);
    problems
}

/// Where in a window's picture the middle of `inner` is. The picture shows the
/// window's visible frame `outer` and can be smaller than it.
pub(super) fn picture_point(
    reply: &Value,
    outer: [i32; 4],
    [left, top, right, bottom]: [i32; 4],
) -> Option<(u64, u64)> {
    let scale = |middle: i32, low: i32, high: i32, field: &str| {
        let pixels = reply["image"][field].as_u64().filter(|size| *size > 0)?;
        let offset = u64::try_from(middle - low).ok()?;
        let size = u64::try_from(high - low).ok().filter(|size| *size > 0)?;
        (offset < size).then_some(offset * pixels / size)
    };
    Some((
        scale((left + right) / 2, outer[0], outer[2], "width_px")?,
        scale((top + bottom) / 2, outer[1], outer[3], "height_px")?,
    ))
}

/// What was seen of the key left down before the screen lock.
#[derive(Clone, Copy, Debug)]
pub(super) struct HeldKey {
    pub(super) down_before_lock: bool,
    /// The clean-up still had it to do while the screen was locked.
    pub(super) booked_while_locked: bool,
    /// How long after the unlock notice the key was up and its booking ended.
    pub(super) up_after: Option<Duration>,
}

pub(super) const HELD_KEY_BOUND: Duration = Duration::from_secs(3);

pub(super) fn held_key_problems(seen: HeldKey) -> Problems {
    let mut problems = Problems::new();
    check(&mut problems, seen.down_before_lock, "key_was_never_down");
    check(
        &mut problems,
        seen.booked_while_locked,
        "clean_up_ended_before_the_unlock",
    );
    check(
        &mut problems,
        seen.up_after.is_some_and(|after| after <= HELD_KEY_BOUND),
        "key_not_released_after_the_unlock",
    );
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn seen(reply: &Value) -> Seen<'_> {
        Seen {
            reply,
            front: [Some(7), Some(7)],
            keys_down: &[],
        }
    }

    #[test]
    fn windows_desk_input_rows_are_owed_in_order() {
        let mut owed = Owed::default();
        assert!(owed.write("I.type.front").is_err());
        for (index, id) in ROWS.iter().enumerate() {
            assert_eq!(owed.missing().len(), ROWS.len() - index);
            owed.write(id).unwrap();
        }
        assert!(owed.missing().is_empty());
        assert!(owed.write("I.front").is_err());
    }

    #[test]
    fn windows_desk_input_texts_cover_what_the_rows_claim() {
        for needed in ['G', '2', '!', '\u{fc}', '\u{20ac}', '\u{1f600}'] {
            assert!(SENTENCE.contains(needed));
        }
        let long = long_text();
        assert!(
            (390..=400).contains(&long.chars().count()),
            "{}",
            long.len()
        );
        assert!(long.is_ascii());
        assert!(PERSON_BOUND <= Duration::from_secs(60));
    }

    #[test]
    fn windows_desk_front_times_count_each_stay() {
        let ms = Duration::from_millis;
        let mut times = FrontTimes::default();
        for (at, in_front) in [
            (0, false),
            (10, true),
            (20, true),
            (40, false),
            (50, true),
            (60, false),
            (90, true),
        ] {
            times.look(ms(at), in_front);
        }
        let times = times.end(ms(95));
        assert_eq!(
            (times.times, times.longest, times.total),
            (3, ms(30), ms(45))
        );
        assert_eq!(
            times.describe(),
            "fixture_front_times=3 fixture_front_longest_ms=30 fixture_front_total_ms=45"
        );
    }

    #[test]
    fn windows_desk_typed_text_needs_the_exact_field_and_the_promise() {
        let done = json!({"outcome": "completed", "effect_status": "effect_observed"});
        assert!(typed_problems(&seen(&done), SENTENCE, SENTENCE).is_empty());
        assert_eq!(
            typed_problems(&seen(&done), "Gr", SENTENCE),
            ["field_holds_another_text"]
        );
        for weak in [
            json!({"outcome": "completed", "effect_status": "effect_indeterminate"}),
            json!({"outcome": "delivery_unconfirmed", "effect_status": "effect_indeterminate"}),
            Value::Null,
        ] {
            assert_eq!(
                typed_problems(&seen(&weak), SENTENCE, SENTENCE),
                ["reply_does_not_promise_the_text"]
            );
        }
        for front in [[Some(7), Some(8)], [Some(7), None], [None, None]] {
            let mut away = seen(&done);
            away.front = front;
            assert_eq!(
                typed_problems(&away, SENTENCE, SENTENCE),
                ["front_not_given_back"]
            );
        }
        let mut stuck = seen(&done);
        stuck.keys_down = &[0xA0];
        assert_eq!(
            typed_problems(&stuck, SENTENCE, SENTENCE),
            ["a_key_stayed_down"]
        );
    }

    #[test]
    fn windows_desk_first_text_behind_must_only_name_the_field() {
        let mut reply = json!({
            "outcome": "focus_not_known",
            "effect_status": "not_dispatched",
            "remedy": "Nothing was typed. Text would go into ab12, text field. If that's the right field, call type again. If not, use write_text with the field's element ID.",
        });
        assert!(first_behind_problems(&seen(&reply), "").is_empty());
        assert_eq!(
            first_behind_problems(&seen(&reply), "G"),
            ["something_arrived"]
        );
        let mut away = seen(&reply);
        away.front = [Some(7), Some(8)];
        assert_eq!(first_behind_problems(&away, ""), ["front_not_given_back"]);
        reply["effect_status"] = json!("effect_indeterminate");
        assert_eq!(
            first_behind_problems(&seen(&reply), ""),
            ["not_refused_for_an_unknown_field"]
        );
        reply["effect_status"] = json!("not_dispatched");
        reply["remedy"] = json!("Call read_state.");
        assert_eq!(
            first_behind_problems(&seen(&reply), ""),
            ["reply_does_not_name_the_field"]
        );
    }

    #[test]
    fn windows_desk_tab_row_fails_on_anything_in_the_password_field() {
        assert!(TAB_TEXT.len() < PIECE && TAB_TEXT.contains('\t'));
        let (open, done) = (
            json!({"outcome": "dispatch_failed"}),
            json!({"outcome": "completed"}),
        );
        assert!(tab_problems(&seen(&open), "before", 0).is_empty());
        assert!(tab_problems(&seen(&done), TAB_TEXT, 0).is_empty());
        assert_eq!(
            tab_problems(&seen(&open), "before", 8),
            ["characters_after_the_tab_in_the_password_field"]
        );
        assert_eq!(
            tab_problems(&seen(&done), "before", 0),
            ["reply_promises_another_text"]
        );
    }

    #[test]
    fn windows_desk_password_row_needs_the_refusal_and_an_untouched_field() {
        let refused = json!({"outcome": "secure_field_refused", "reason": "secure_field_focused"});
        assert!(password_problems(&seen(&refused), 0, "").is_empty());
        assert_eq!(
            password_problems(&seen(&refused), 1, ""),
            ["something_arrived"]
        );
        assert_eq!(
            password_problems(&seen(&refused), 0, "x"),
            ["something_arrived"]
        );
        // A focus that can't be read refuses as well, but proves nothing here.
        let unread = json!({"outcome": "secure_field_refused", "reason": "focus_unreadable"});
        assert_eq!(
            password_problems(&seen(&unread), 0, ""),
            ["not_refused_as_a_password_field"]
        );
    }

    #[test]
    fn windows_desk_keys_row_reads_the_text_and_the_selection() {
        let sent = json!({"outcome": "delivery_unconfirmed"});
        let wanted = ("abcdef", (0, 2));
        assert!(keys_problems(&seen(&sent), wanted, wanted).is_empty());
        assert_eq!(
            keys_problems(&seen(&sent), ("abcdef", (0, 1)), wanted),
            ["another_selection"]
        );
        assert_eq!(
            keys_problems(&seen(&sent), ("", (0, 2)), wanted),
            ["field_holds_another_text"]
        );
        let refused = json!({"outcome": "dispatch_failed"});
        assert_eq!(
            keys_problems(&seen(&refused), wanted, wanted),
            ["outcome_not_successful"]
        );
    }

    #[test]
    fn windows_desk_blocked_shortcut_must_send_nothing_at_all() {
        let blocked = json!({"outcome": "chord_blocked"});
        assert!(blocked_chord_problems(&seen(&blocked), [Some(5), Some(5)]).is_empty());
        for ticks in [[Some(5), Some(6)], [None, None]] {
            assert_eq!(
                blocked_chord_problems(&seen(&blocked), ticks),
                ["input_was_sent"]
            );
        }
        let sent = json!({"outcome": "completed"});
        assert_eq!(
            blocked_chord_problems(&seen(&sent), [Some(5), Some(5)]),
            ["not_refused_as_a_blocked_shortcut"]
        );
    }

    #[test]
    fn windows_desk_registered_shortcut_row_needs_both_presses() {
        let sent = json!({"outcome": "delivery_unconfirmed"});
        let refused = json!({
            "outcome": "modifier_chord_needs_foreground",
            "effect_status": "not_dispatched",
            "remedy": "It needs the takeover permission.",
        });
        assert!(registered_shortcut_problems(&sent, &seen(&refused), false).is_empty());
        assert_eq!(
            registered_shortcut_problems(&refused, &seen(&refused), false),
            ["refused_while_nobody_had_it"]
        );
        assert_eq!(
            registered_shortcut_problems(&sent, &seen(&refused), true),
            ["the_shortcut_was_pressed"]
        );
        assert_eq!(
            registered_shortcut_problems(&sent, &seen(&sent), false),
            [
                "not_refused_as_a_system_shortcut",
                "reply_does_not_name_the_permission"
            ]
        );
    }

    #[test]
    fn windows_desk_web_rows_believe_the_page_and_not_the_reply() {
        let title = |characters: usize, changes: usize, text: &str| {
            format!(
                "{WEB_TITLE}|focused=true|characters={characters}|changes={changes}|text={text}| - Microsoft Edge"
            )
        };
        let page = |characters, changes, text: &str| {
            WebPage::from_title(&title(characters, changes, text)).unwrap()
        };
        assert!(WEB_TEXT.len() < PIECE);
        assert!(WEB_TEXT
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-'));
        assert_eq!(WebPage::from_title("CK Desk Web - Microsoft Edge"), None);
        assert_eq!(WebPage::from_title("New tab - Microsoft Edge"), None);

        let empty = page(0, 0, "");
        let full = page(WEB_TEXT.len(), WEB_TEXT.len(), WEB_TEXT);
        assert_eq!(full.text, WEB_TEXT);
        let done =
            json!({"outcome": "delivery_unconfirmed", "effect_status": "effect_indeterminate"});
        let ordinary = WebField::Ordinary;
        assert!(web_problems(ordinary, &seen(&done), &empty, &full).is_empty());
        assert_eq!(
            web_problems(ordinary, &seen(&done), &empty, &page(4, 4, "Desk")),
            ["field_holds_another_text"]
        );
        let mut away = empty.clone();
        away.focused = false;
        assert_eq!(
            web_problems(ordinary, &seen(&done), &away, &full),
            ["the_field_was_not_ready"]
        );

        let secure = json!({
            "outcome": "secure_field_refused",
            "reason": "secure_field_focused",
            "effect_status": "not_dispatched",
        });
        let mut unread = secure.clone();
        unread["reason"] = json!("focus_unreadable");
        for (field, reply, problems) in [
            (WebField::Password, &secure, vec![]),
            (
                WebField::Password,
                &unread,
                vec!["not_refused_as_a_password_field"],
            ),
            (WebField::NestedPassword, &secure, vec![]),
            (
                WebField::NestedPassword,
                &done,
                vec!["not_refused", "not_refused_as_a_password_field"],
            ),
        ] {
            assert_eq!(
                web_problems(field, &seen(reply), &empty, &empty),
                problems,
                "{field:?} {reply}"
            );
            // Typed and deleted again also counts.
            for arrived in [page(3, 3, ""), page(0, 2, "")] {
                assert!(web_problems(field, &seen(reply), &empty, &arrived)
                    .contains(&"something_arrived"));
            }
        }
    }

    #[test]
    fn windows_desk_person_row_needs_a_stop_within_one_piece() {
        let text = long_text();
        let stopped = |pieces: usize| {
            json!({
                "outcome": "state_changed_by_person",
                "remedy": format!("The person used the keyboard or mouse, so typing stopped. Confirmed pieces: {pieces}; unverified pieces: 0."),
            })
        };
        let reply = stopped(3);
        assert_eq!(confirmed_pieces(&reply), Some(3));
        assert_eq!(person_seen(&reply, 0), Person::Stopped);
        for typed in [3, 59, 96, 128] {
            assert!(person_problems(&seen(&reply), &text[..typed], &text, 0).is_empty());
        }
        for typed in [2, 129] {
            assert_eq!(
                person_problems(&seen(&reply), &text[..typed], &text, 0),
                ["more_or_less_than_one_piece_beyond_the_reply"]
            );
        }
        assert_eq!(
            person_problems(&seen(&reply), &text[..96], &text, 1),
            ["front_taken_from_the_person"]
        );
        assert_eq!(
            person_problems(&seen(&stopped(12)), &text, &text, 0),
            ["not_stopped_in_the_text"]
        );

        let done = json!({"outcome": "completed"});
        assert_eq!(person_seen(&done, 0), Person::Nothing);
        assert_eq!(person_seen(&done, 1), Person::Ignored);
        // Refused before it began: the input came between two texts.
        let early = json!({"outcome": "state_changed_by_person", "remedy": "Call read_state."});
        assert_eq!(person_seen(&early, 1), Person::Nothing);
    }

    #[test]
    fn windows_desk_pointer_rows_read_the_pointer_and_both_lists() {
        let done = json!({"outcome": "completed"});
        let button = [10, 20, 30, 40];
        assert!(move_problems(&seen(&done), button, Some((10, 39))).is_empty());
        for pointer in [None, Some((30, 30)), Some((9, 30))] {
            assert_eq!(
                move_problems(&seen(&done), button, pointer),
                ["pointer_is_elsewhere"]
            );
        }
        let still = [Some((5, 5)); 2];
        assert!(scroll_problems(&seen(&done), still, [[0, 9], [0, 0]]).is_empty());
        assert_eq!(
            scroll_problems(&seen(&done), still, [[9, 0], [0, 0]]),
            ["list_did_not_move"]
        );
        assert_eq!(
            scroll_problems(&seen(&done), still, [[0, 9], [0, 3]]),
            ["other_list_moved"]
        );
        assert_eq!(
            scroll_problems(&seen(&done), [Some((5, 5)), Some((6, 5))], [[0, 9], [0, 0]]),
            ["pointer_moved"]
        );
    }

    #[test]
    fn windows_desk_click_and_drag_rows_need_their_own_reason() {
        let refused = json!({"code": "capability_not_admitted"});
        let why = Some("windows recovery of a held mouse button unmeasured");
        let judge =
            |reply: &Value, why| withheld_problems(&seen(reply), "capability_not_admitted", why);
        assert!(judge(&refused, why).is_empty());
        assert_eq!(
            judge(&refused, Some("windows takeover review unbound")),
            ["withheld_for_another_reason"]
        );
        assert_eq!(judge(&refused, None), ["withheld_for_another_reason"]);
        assert_eq!(judge(&json!({"outcome": "completed"}), why), ["served"]);
    }

    #[test]
    fn windows_desk_picture_points_scale_with_the_picture() {
        let reply = json!({"image": {"width_px": 100, "height_px": 50}});
        assert_eq!(
            picture_point(&reply, [100, 200, 300, 400], [150, 250, 250, 350]),
            Some((50, 25))
        );
        assert_eq!(
            picture_point(&reply, [100, 200, 300, 400], [0, 0, 10, 10]),
            None
        );
        assert_eq!(
            picture_point(&Value::Null, [0, 0, 9, 9], [1, 1, 2, 2]),
            None
        );
    }

    #[test]
    fn windows_desk_held_key_must_be_down_before_and_up_soon_after() {
        let good = HeldKey {
            down_before_lock: true,
            booked_while_locked: true,
            up_after: Some(Duration::from_millis(40)),
        };
        assert!(held_key_problems(good).is_empty());
        for (wrong, problem) in [
            (
                HeldKey {
                    down_before_lock: false,
                    ..good
                },
                "key_was_never_down",
            ),
            (
                HeldKey {
                    booked_while_locked: false,
                    ..good
                },
                "clean_up_ended_before_the_unlock",
            ),
            (
                HeldKey {
                    up_after: None,
                    ..good
                },
                "key_not_released_after_the_unlock",
            ),
            (
                HeldKey {
                    up_after: Some(HELD_KEY_BOUND * 2),
                    ..good
                },
                "key_not_released_after_the_unlock",
            ),
        ] {
            assert_eq!(held_key_problems(wrong), [problem]);
        }
    }
}
