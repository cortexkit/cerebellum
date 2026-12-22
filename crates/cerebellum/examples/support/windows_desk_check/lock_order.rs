//! The rules of the `--lock-screen` phase that need no Windows: who may lock
//! the session, which rows the phase owes in which order, and what counts as
//! a right answer before, during and after the lock.
//!
//! While the screen is locked every served computer call answers
//! `screen_locked`, `list_apps` and `wait` included. The product reads the
//! session's lock state in one place that every call passes
//! (`ComputerPlane::serve`), after a queued call gets its turn and before any
//! application is resolved, asked about or touched. The computer guide says
//! the same of desktop actions: "While the screen is locked, desktop actions
//! refuse with `screen_locked`."

use serde_json::{json, Value};
use std::time::Duration;

pub(super) const FLAG: &str = "--lock-screen";
/// How long Windows may take to report the lock the probe asked for.
pub(super) const LOCK_BOUND: Duration = Duration::from_secs(20);
/// How long the unlock from outside the machine may take.
pub(super) const UNLOCK_BOUND: Duration = Duration::from_secs(180);
/// How long after starting the `wait` the probe locks the session, so the
/// wait has already read the fixture once.
pub(super) const LOCK_DELAY: Duration = Duration::from_secs(3);
/// Longer than the lock may take, so the `wait` is still running when the
/// lock is reported. The product allows at most 30 seconds.
pub(super) const IN_FLIGHT_WAIT: Duration = Duration::from_secs(25);

/// The fixture shows this text only once Windows tells it the session is
/// locked. A `wait` that finds it has read the app behind the lock screen.
pub(super) const LOCKED_LABEL: &str = "CK DESK SCREEN LOCKED";
/// The text the phase types when the build advertises typing.
pub(super) const TYPED: &str = "ckdesk";

/// Permission to lock the session. The probe's only call to LockWorkStation
/// takes one, and it exists only for an approved run whose sole argument asks
/// for this phase.
pub(super) struct LockPermit(());

impl LockPermit {
    pub(super) fn from_run(arguments: &[String], approved: bool) -> Option<Self> {
        (approved && matches!(arguments, [only] if only == FLAG)).then_some(Self(()))
    }
}

/// The input actions this build offers beyond the element actions.
#[derive(Clone, Copy, Default)]
pub(super) struct Advertised {
    pub(super) typing: bool,
    pub(super) pointer: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Call {
    Read,
    Picture,
    Press,
    Write,
    Type,
    Pointer,
    OpenApp,
    ListApps,
    Wait,
}

impl Call {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Read | Self::Picture => "computer.read_state",
            Self::Press => "computer.press_element",
            Self::Write => "computer.write_text",
            Self::Type => "computer.type",
            Self::Pointer => "computer.takeover_click",
            Self::OpenApp => "computer.open_app",
            Self::ListApps => "computer.list_apps",
            Self::Wait => "computer.wait",
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Picture => "picture",
            Self::Press => "press",
            Self::Write => "write",
            Self::Type => "type",
            Self::Pointer => "pointer",
            Self::OpenApp => "open_app",
            Self::ListApps => "list_apps",
            Self::Wait => "wait",
        }
    }

    /// What one successful call adds to the fixture's own counters. The
    /// fixture counts a new value of its text field, so each typed character
    /// is one edit.
    fn effect(self) -> Counts {
        let mut effect = Counts::default();
        match self {
            Self::Press => effect.presses = 1,
            Self::Write => effect.edits = 1,
            Self::Type => effect.edits = TYPED.len(),
            Self::Pointer => effect.pointers = 1,
            _ => {}
        }
        effect
    }
}

/// The calls that must succeed before the lock and again after the unlock.
pub(super) fn unlocked_calls(advertised: Advertised) -> Vec<Call> {
    let mut calls = vec![Call::Read, Call::Picture, Call::Press, Call::Write];
    calls.extend(advertised.typing.then_some(Call::Type));
    calls.extend(advertised.pointer.then_some(Call::Pointer));
    calls
}

/// The calls that must be refused while the session is locked.
pub(super) fn locked_calls(advertised: Advertised) -> Vec<Call> {
    let mut calls = unlocked_calls(advertised);
    calls.extend([Call::OpenApp, Call::ListApps, Call::Wait]);
    calls
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Stage {
    Before,
    Locked,
    After,
}

pub(super) fn row_id(stage: Stage, call: Call) -> String {
    let stage = match stage {
        Stage::Before => "before",
        Stage::Locked => "locked",
        Stage::After => "after",
    };
    format!("K.{stage}.{}", call.word())
}

pub(super) const LOCK_ROW: &str = "K.lock";
pub(super) const IN_FLIGHT_WAIT_ROW: &str = "K.in_flight.wait";
pub(super) const IN_FLIGHT_PRESS_ROW: &str = "K.in_flight.queued_press";
pub(super) const UNLOCK_ROW: &str = "K.unlock";
pub(super) const TOTALS_ROW: &str = "K.after.counters";
pub(super) const CLOSED_APP_ROW: &str = "K.after.app_still_closed";

/// The rows the phase owes, in order, and the ones it has written. A row out
/// of turn is refused and a row never written counts as failed, so a run that
/// stops early or skips the lock cannot pass.
pub(super) struct Report {
    owed: Vec<String>,
    results: Vec<bool>,
}

impl Report {
    pub(super) fn new(advertised: Advertised) -> Self {
        let rows = |stage, calls: Vec<Call>| calls.into_iter().map(move |call| row_id(stage, call));
        let mut owed: Vec<_> = rows(Stage::Before, unlocked_calls(advertised)).collect();
        owed.extend([LOCK_ROW, IN_FLIGHT_WAIT_ROW, IN_FLIGHT_PRESS_ROW].map(str::to_owned));
        owed.extend(rows(Stage::Locked, locked_calls(advertised)));
        owed.push(UNLOCK_ROW.to_owned());
        owed.extend(rows(Stage::After, unlocked_calls(advertised)));
        owed.extend([TOTALS_ROW, CLOSED_APP_ROW].map(str::to_owned));
        Self {
            owed,
            results: Vec::new(),
        }
    }

    pub(super) fn record(&mut self, id: &str, pass: bool) -> Result<(), String> {
        match self.owed.get(self.results.len()) {
            Some(next) if next == id => {
                self.results.push(pass);
                Ok(())
            }
            next => Err(format!("row {id} is out of order; next is {next:?}")),
        }
    }

    pub(super) fn missing(&self) -> &[String] {
        &self.owed[self.results.len()..]
    }

    pub(super) fn passed(&self) -> bool {
        self.missing().is_empty() && self.results.iter().all(|pass| *pass)
    }

    pub(super) fn summary(&self) -> String {
        let passed = self.results.iter().filter(|pass| **pass).count();
        format!(
            "lock-screen summary: result={} rows={} passed={passed} failed={} not_reached={}",
            if self.passed() { "PASS" } else { "FAIL" },
            self.owed.len(),
            self.results.len() - passed,
            self.missing().len(),
        )
    }
}

/// What the fixture itself has seen, counted in its own window procedure.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Counts {
    pub(super) presses: usize,
    pub(super) edits: usize,
    pub(super) pointers: usize,
    /// Any of the above that arrived between the lock and the unlock notice.
    pub(super) while_locked: usize,
}

impl Counts {
    fn plus(self, more: Self) -> Self {
        Self {
            presses: self.presses + more.presses,
            edits: self.edits + more.edits,
            pointers: self.pointers + more.pointers,
            while_locked: self.while_locked + more.while_locked,
        }
    }

    /// The counters one unlocked call must leave behind.
    pub(super) fn after(self, call: Call) -> Self {
        self.plus(call.effect())
    }
}

/// The counters a whole passing run must end with: the unlocked calls twice,
/// and nothing from the locked part.
pub(super) fn run_totals(advertised: Advertised) -> Counts {
    let once = unlocked_calls(advertised)
        .into_iter()
        .fold(Counts::default(), Counts::after);
    once.plus(once)
}

/// How many lock and unlock notices Windows has sent the fixture.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Session {
    pub(super) locks: usize,
    pub(super) unlocks: usize,
}

impl Session {
    pub(super) fn locked(self) -> bool {
        self.locks > self.unlocks
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Waited {
    Reached,
    Pending,
    Expired,
}

/// Whether the session has reached the wanted lock state. A state that
/// arrives at the bound still counts, because it was read before the clock.
pub(super) fn session_wait(
    session: Session,
    want_locked: bool,
    waited: Duration,
    bound: Duration,
) -> Waited {
    if session.locks > 0 && session.locked() == want_locked {
        Waited::Reached
    } else if waited < bound {
        Waited::Pending
    } else {
        Waited::Expired
    }
}

/// What is wrong with an answer; empty when the row passes.
pub(super) type Problems = Vec<&'static str>;

fn check(problems: &mut Problems, holds: bool, problem: &'static str) {
    if !holds {
        problems.push(problem);
    }
}

/// Judge a call made on the unlocked desktop. `picture` says whether the
/// reply carried a picture of the fixture's exact window.
pub(super) fn unlocked_problems(
    call: Call,
    reply: &Value,
    picture: bool,
    before: Counts,
    after: Counts,
) -> Problems {
    let mut problems = Problems::new();
    // Typing can be delivered without the product seeing its effect, which it
    // reports as its own outcome. The fixture's count proves the delivery.
    let succeeded = reply["outcome"] == "completed"
        || (call == Call::Type && reply["outcome"] == "delivery_unconfirmed");
    check(&mut problems, succeeded, "outcome_not_successful");
    check(
        &mut problems,
        call != Call::Picture || picture,
        "no_picture_of_the_fixture",
    );
    check(
        &mut problems,
        after == before.after(call),
        "fixture_counters_not_as_expected",
    );
    problems
}

/// What was observed around one call made while the session was locked.
pub(super) struct LockedCall<'a> {
    pub(super) call: Call,
    pub(super) reply: &'a Value,
    pub(super) cards: usize,
    /// Whether the product created a process for this call.
    pub(super) launched: bool,
    pub(super) counts: [Counts; 2],
    /// Whether the session was locked just before and just after the call.
    pub(super) locked: [bool; 2],
}

pub(super) fn locked_problems(seen: &LockedCall<'_>) -> Problems {
    let mut problems = Problems::new();
    let LockedCall { reply, .. } = seen;
    check(
        &mut problems,
        seen.locked == [true, true],
        "session_not_locked_throughout",
    );
    check(
        &mut problems,
        reply["outcome"] == "screen_locked" && reply["reason"] == "screen_locked",
        "not_refused_as_screen_locked",
    );
    check(
        &mut problems,
        seen.call != Call::Type
            || (reply["effect_status"] == "not_dispatched" && reply["posts_returned"] == 0),
        "typing_not_reported_as_unsent",
    );
    check(&mut problems, seen.cards == 0, "asked_a_question");
    check(&mut problems, !seen.launched, "started_a_process");
    check(
        &mut problems,
        seen.counts[0] == seen.counts[1],
        "fixture_received_input",
    );
    problems
}

/// Judge the `wait` that was running when the lock came. The lock check is
/// made when a call starts, and the wait's own polling has none, so the
/// expected answer is `predicate_satisfied`: it goes on reading the fixture
/// and finds the text shown only after the lock. The three answers that show
/// no such read are accepted too. None of them is an input action, so the
/// fixture must not have received any.
pub(super) fn in_flight_wait_problems(reply: &Value, counts: [Counts; 2]) -> Problems {
    let mut problems = Problems::new();
    check(
        &mut problems,
        matches!(
            reply["outcome"].as_str(),
            Some("predicate_satisfied" | "timeout" | "indeterminate" | "screen_locked")
        ),
        "unexpected_wait_outcome",
    );
    check(
        &mut problems,
        counts[0] == counts[1],
        "fixture_received_input",
    );
    problems
}

pub(super) fn read_behind_the_lock(reply: &Value) -> bool {
    reply["outcome"] == "predicate_satisfied"
}

/// A `wait` for the text the fixture shows once the session is locked. The
/// typed form is used because this role name holds a colon, which the text
/// form splits on.
pub(super) fn wait_arguments(target: &str, timeout: Duration) -> Value {
    json!({
        "app": target,
        "predicate": {
            "kind": "element_present",
            // 50020 is the UI Automation Text control type.
            "element": {"RoleAndTitle": {"role": "uia_control_type:50020", "title": LOCKED_LABEL}},
        },
        "timeout_ms": timeout.as_millis() as u64,
    })
}

/// A point on the fixture's bare background: its controls fill the upper part
/// of the window, and nothing there reacts to a click but the counter.
pub(super) fn background_point(reply: &Value) -> Option<(u64, u64)> {
    let size = |field: &str| reply["image"][field].as_u64().filter(|size| *size > 0);
    Some((size("width_px")? / 2, size("height_px")? * 9 / 10))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Advertised = Advertised {
        typing: true,
        pointer: true,
    };

    fn refusal() -> Value {
        json!({"outcome": "screen_locked", "reason": "screen_locked"})
    }

    fn seen(call: Call, reply: &Value) -> LockedCall<'_> {
        LockedCall {
            call,
            reply,
            cards: 0,
            launched: false,
            counts: [Counts::default(); 2],
            locked: [true, true],
        }
    }

    #[test]
    fn windows_desk_lock_needs_the_flag_alone_and_an_approved_run() {
        let arguments = |words: &[&str]| words.iter().map(|word| word.to_string()).collect();
        let permitted = |words: &[&str], approved| {
            let arguments: Vec<String> = arguments(words);
            LockPermit::from_run(&arguments, approved).is_some()
        };
        assert!(permitted(&[FLAG], true));
        assert!(!permitted(&[FLAG], false));
        assert!(!permitted(&[], true));
        assert!(!permitted(&["--packaged-apps"], true));
        assert!(!permitted(&[FLAG, "--packaged-apps"], true));
        assert!(!permitted(&["--packaged-apps", FLAG], true));
    }

    #[test]
    fn windows_desk_lock_rows_come_in_order_and_all_of_them_are_owed() {
        let mut report = Report::new(Advertised::default());
        let owed = report.missing().to_vec();
        assert_eq!(
            owed,
            [
                "K.before.read",
                "K.before.picture",
                "K.before.press",
                "K.before.write",
                "K.lock",
                "K.in_flight.wait",
                "K.in_flight.queued_press",
                "K.locked.read",
                "K.locked.picture",
                "K.locked.press",
                "K.locked.write",
                "K.locked.open_app",
                "K.locked.list_apps",
                "K.locked.wait",
                "K.unlock",
                "K.after.read",
                "K.after.picture",
                "K.after.press",
                "K.after.write",
                "K.after.counters",
                "K.after.app_still_closed",
            ]
        );
        assert!(!report.passed(), "a run with no rows proves nothing");
        for (index, id) in owed.iter().enumerate() {
            if let Some(later) = owed.get(index + 1) {
                assert!(report.record(later, true).is_err(), "{later} came early");
            }
            assert!(!report.passed(), "{id} is still owed");
            report.record(id, true).unwrap();
        }
        assert!(report.passed());
        assert!(report.record("K.after.read", true).is_err());
        assert_eq!(
            report.summary(),
            "lock-screen summary: result=PASS rows=21 passed=21 failed=0 not_reached=0"
        );

        let mut early = Report::new(ALL);
        assert!(early.missing().iter().any(|id| id == "K.locked.type"));
        assert!(early.missing().iter().any(|id| id == "K.after.pointer"));
        early.record("K.before.read", true).unwrap();
        early.record("K.before.picture", false).unwrap();
        assert!(!early.passed());
        assert_eq!(
            early.summary(),
            "lock-screen summary: result=FAIL rows=27 passed=1 failed=1 not_reached=25"
        );
    }

    #[test]
    fn windows_desk_lock_one_failed_row_fails_the_run() {
        let mut report = Report::new(Advertised::default());
        for id in report.missing().to_vec() {
            report.record(&id, id != "K.locked.write").unwrap();
        }
        assert!(report.missing().is_empty());
        assert!(!report.passed());
    }

    #[test]
    fn windows_desk_lock_accepts_only_a_screen_locked_refusal_that_did_nothing() {
        let good = refusal();
        for call in locked_calls(Advertised::default()) {
            assert!(locked_problems(&seen(call, &good)).is_empty(), "{call:?}");
        }
        for wrong in [
            json!({"outcome": "completed", "reason": "screen_locked"}),
            json!({"outcome": "screen_locked"}),
            json!({"outcome": "consent_unavailable", "reason": "target_not_inspectable"}),
            json!({"outcome": "completed", "apps": []}),
            Value::Null,
        ] {
            assert_eq!(
                locked_problems(&seen(Call::ListApps, &wrong)),
                ["not_refused_as_screen_locked"]
            );
        }
        let mut asked = seen(Call::Press, &good);
        asked.cards = 1;
        assert_eq!(locked_problems(&asked), ["asked_a_question"]);
        let mut launched = seen(Call::OpenApp, &good);
        launched.launched = true;
        assert_eq!(locked_problems(&launched), ["started_a_process"]);
        let mut acted = seen(Call::Press, &good);
        acted.counts[1].presses = 1;
        assert_eq!(locked_problems(&acted), ["fixture_received_input"]);
        for locked in [[false, true], [true, false], [false, false]] {
            let mut unlocked = seen(Call::Read, &good);
            unlocked.locked = locked;
            assert_eq!(
                locked_problems(&unlocked),
                ["session_not_locked_throughout"]
            );
        }
    }

    #[test]
    fn windows_desk_lock_typing_refusal_must_say_nothing_was_sent() {
        let mut reply = refusal();
        assert_eq!(
            locked_problems(&seen(Call::Type, &reply)),
            ["typing_not_reported_as_unsent"]
        );
        reply["effect_status"] = json!("not_dispatched");
        reply["posts_returned"] = json!(0);
        assert!(locked_problems(&seen(Call::Type, &reply)).is_empty());
        reply["posts_returned"] = json!(1);
        assert!(!locked_problems(&seen(Call::Type, &reply)).is_empty());
    }

    #[test]
    fn windows_desk_lock_unlocked_calls_need_success_and_their_exact_effect() {
        let done = json!({"outcome": "completed"});
        let before = Counts {
            presses: 3,
            edits: 4,
            pointers: 5,
            while_locked: 0,
        };
        for call in unlocked_calls(ALL) {
            let after = before.after(call);
            assert!(unlocked_problems(call, &done, true, before, after).is_empty());
            assert!(!unlocked_problems(call, &refusal(), true, before, after).is_empty());
            let twice = after.after(Call::Press);
            assert_eq!(
                unlocked_problems(call, &done, true, before, twice),
                ["fixture_counters_not_as_expected"]
            );
            let late = Counts {
                while_locked: 1,
                ..after
            };
            assert!(!unlocked_problems(call, &done, true, before, late).is_empty());
        }
        assert_eq!(
            unlocked_problems(Call::Press, &done, true, before, before),
            ["fixture_counters_not_as_expected"],
            "a completed press that never arrived is not a success"
        );
        assert_eq!(
            unlocked_problems(Call::Picture, &done, false, before, before),
            ["no_picture_of_the_fixture"]
        );
        let unconfirmed = json!({"outcome": "delivery_unconfirmed"});
        for (call, accepted) in [(Call::Type, true), (Call::Press, false)] {
            assert_eq!(
                unlocked_problems(call, &unconfirmed, true, before, before.after(call)).is_empty(),
                accepted
            );
        }
    }

    #[test]
    fn windows_desk_lock_totals_count_both_unlocked_rounds_and_nothing_between() {
        assert_eq!(
            run_totals(Advertised::default()),
            Counts {
                presses: 2,
                edits: 2,
                pointers: 0,
                while_locked: 0
            }
        );
        assert_eq!(
            run_totals(ALL),
            Counts {
                presses: 2,
                edits: 2 + 2 * TYPED.len(),
                pointers: 2,
                while_locked: 0
            }
        );
    }

    #[test]
    fn windows_desk_lock_waits_for_the_notice_and_expires_without_it() {
        let session = |locks, unlocks| Session { locks, unlocks };
        let wait = |session, want, waited| session_wait(session, want, waited, LOCK_BOUND);
        let early = Duration::from_secs(1);
        assert_eq!(wait(session(0, 0), true, early), Waited::Pending);
        assert_eq!(wait(session(1, 0), true, early), Waited::Reached);
        assert_eq!(wait(session(0, 0), true, LOCK_BOUND), Waited::Expired);
        assert_eq!(
            wait(session(0, 0), false, early),
            Waited::Pending,
            "an unlock can only follow a lock"
        );
        assert_eq!(wait(session(1, 0), false, UNLOCK_BOUND), Waited::Expired);
        assert_eq!(wait(session(1, 1), false, early), Waited::Reached);
        assert_eq!(wait(session(2, 1), false, early), Waited::Pending);
        assert!(session(2, 1).locked() && !session(1, 1).locked());
        // The wait must outlast the slowest lock the probe accepts.
        assert!(IN_FLIGHT_WAIT > LOCK_DELAY + LOCK_BOUND);
        assert!(IN_FLIGHT_WAIT <= Duration::from_secs(30));
    }

    #[test]
    fn windows_desk_lock_in_flight_wait_is_recorded_but_must_not_send_input() {
        let still = [Counts::default(); 2];
        for (outcome, behind) in [
            ("predicate_satisfied", true),
            ("timeout", false),
            ("indeterminate", false),
            ("screen_locked", false),
        ] {
            let reply = json!({"outcome": outcome});
            assert!(in_flight_wait_problems(&reply, still).is_empty());
            assert_eq!(read_behind_the_lock(&reply), behind);
        }
        for wrong in [json!({"outcome": "invalid_request"}), Value::Null] {
            assert_eq!(
                in_flight_wait_problems(&wrong, still),
                ["unexpected_wait_outcome"]
            );
        }
        let mut late = still;
        late[1].while_locked = 1;
        assert_eq!(
            in_flight_wait_problems(&json!({"outcome": "timeout"}), late),
            ["fixture_received_input"]
        );
    }

    #[test]
    fn windows_desk_lock_requests_name_the_locked_text_and_the_bare_background() {
        use cerebellum_computer::dispatch::post_condition::PostCondition;
        use cerebellum_computer::platform::AccessibilityElementName;

        let request = wait_arguments("fixture", Duration::from_secs(2));
        assert_eq!(request["app"], "fixture");
        assert_eq!(request["timeout_ms"], 2_000);
        assert_eq!(
            serde_json::from_value::<PostCondition>(request["predicate"].clone()).unwrap(),
            PostCondition::ElementPresent {
                element: AccessibilityElementName::RoleAndTitle {
                    role: "uia_control_type:50020".into(),
                    title: LOCKED_LABEL.into(),
                }
            }
        );
        let picture = json!({"image": {"width_px": 510, "height_px": 325}});
        assert_eq!(background_point(&picture), Some((255, 292)));
        assert_eq!(background_point(&json!({"image": null})), None);
        for call in locked_calls(ALL) {
            assert!(call.name().starts_with("computer."));
        }
    }
}
