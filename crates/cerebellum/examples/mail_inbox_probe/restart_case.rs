//! What has to be true when Mail is at its limit of messages that programs make
//! and an allowed email waits. `restart.rs` finds out what is.

use cerebellum_ability::package::mail_address_texts::{NO_MORE_EMAILS, RESTARTED_FIRST};
use serde_json::{json, Value};

use crate::limit_case::Counted;

/// A new Mail has made at most the messages of one reply. Mail's own work can
/// block a few threads more for a moment.
const FEW: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    /// Nothing stands in the way of a restart.
    Works,
    /// A visible message with text that nobody saved.
    Window,
    /// Mail is the app in front.
    Front,
    /// An email waits in the outbox, because the made-up server is switched off.
    Outbox,
}

impl Case {
    pub fn read(name: &str) -> Option<Self> {
        Some(match name {
            "works" => Self::Works,
            "window" => Self::Window,
            "front" => Self::Front,
            "outbox" => Self::Outbox,
            _ => return None,
        })
    }

    /// The module's own word for why it leaves Mail open.
    fn unmet(self) -> Option<&'static str> {
        match self {
            Self::Works => None,
            Self::Window => Some("OtherWindow"),
            Self::Front => Some("MailInFront"),
            Self::Outbox => Some("MailInOutbox"),
        }
    }
}

/// Mail's windows, its main ones among them, and the mails in its outbox.
pub type Contents = [usize; 3];

#[derive(Default)]
pub struct Seen {
    /// What the module said right before the call.
    pub unmet: Option<String>,
    pub reply: Value,
    /// Whether the person was asked, who then said yes.
    pub card: bool,
    /// Whether the Mail that ran before the call runs after it.
    pub same_mail: Option<bool>,
    pub contents: Option<(Contents, Contents)>,
    /// The process of the app in front before and after the call.
    pub in_front: Option<(i32, i32)>,
    /// Emails that the made-up server got.
    pub sent: Counted,
    /// Messages that programs made in the Mail that runs after the call.
    pub made: Option<u32>,
    /// From the request to quit until the new Mail process started.
    pub away_ms: Option<u64>,
    /// Restart notes from the module's in-memory activity log.
    pub rows: Vec<Value>,
}

impl Seen {
    /// Empty if everything was measured and is as it has to be.
    pub fn problems(&self, case: Case) -> Vec<String> {
        let mut problems = Vec::new();
        let mut expect = |right: bool, wrong: String| {
            if !right {
                problems.push(wrong);
            }
        };
        let works = case == Case::Works;
        expect(
            self.unmet.as_deref() == case.unmet(),
            format!("why no restart: {:?}", self.unmet),
        );
        let answered = if works {
            self.reply["result"]["status"] == "sent" && self.reply["message"] == RESTARTED_FIRST
        } else {
            self.reply == json!({"outcome": "mail_restart_needed", "message": NO_MORE_EMAILS})
        };
        expect(answered, format!("the call said {}", self.reply));
        expect(self.card == works, format!("card shown: {}", self.card));
        expect(
            self.same_mail == Some(!works),
            format!("the same Mail runs: {:?}", self.same_mail),
        );
        expect(
            matches!(self.contents, Some((before, after)) if before == after),
            format!("windows, main windows, outbox: {:?}", self.contents),
        );
        expect(
            matches!(self.in_front, Some((before, after)) if before == after),
            format!("the app in front: {:?}", self.in_front),
        );
        let arrived = usize::from(works);
        expect(
            matches!(self.sent, Some((before, after)) if before + arrived == after),
            format!("emails at the server: {:?}", self.sent),
        );
        expect(
            self.made.is_some_and(|made| (made < FEW) == works),
            format!("messages made by programs: {:?}", self.made),
        );
        expect(self.away_ms.is_some() == works, "restart time".to_owned());
        let recorded = match (&self.rows[..], works) {
            ([row], true) => {
                row["do"] == "note"
                    && row["what"] == "mail_restart"
                    && row["where"] == "com.apple.mail"
                    && row["how"] == "restarted"
                    && row["t"].is_u64()
            }
            (rows, works) => rows.is_empty() && !works,
        };
        expect(
            recorded,
            format!("rows in the activity log: {:?}", self.rows),
        );
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn right(case: Case) -> Seen {
        let works = case == Case::Works;
        Seen {
            unmet: case.unmet().map(str::to_owned),
            reply: if works {
                json!({"result": {"status": "sent"}, "message": RESTARTED_FIRST})
            } else {
                json!({"outcome": "mail_restart_needed", "message": NO_MORE_EMAILS})
            },
            card: works,
            same_mail: Some(!works),
            contents: Some(([1, 1, 0], [1, 1, 0])),
            in_front: Some((7, 7)),
            sent: Some((2, if works { 3 } else { 2 })),
            made: Some(if works { 1 } else { 48 }),
            away_ms: works.then_some(13_000),
            rows: if works {
                vec![
                    json!({"do":"note", "what":"mail_restart", "where":"com.apple.mail", "how":"restarted", "t":22_000}),
                ]
            } else {
                Vec::new()
            },
        }
    }

    #[test]
    fn only_a_case_that_was_measured_and_is_right_passes() {
        let cases = ["works", "window", "front", "outbox"].map(|name| Case::read(name).unwrap());
        for case in cases {
            assert_eq!(right(case).problems(case), Vec::<String>::new());
            assert!(Seen::default().problems(case).len() >= 6, "{case:?}");
        }
        assert_eq!(Case::read("other"), None);
        type Change = fn(&mut Seen);
        let changes: [(Change, &str); 10] = [
            (
                |seen| seen.unmet = Some("PersonThere".into()),
                "why no restart",
            ),
            (|seen| seen.reply = json!({}), "the call said"),
            (|seen| seen.card = !seen.card, "card shown"),
            (|seen| seen.same_mail = None, "the same Mail"),
            (
                |seen| seen.contents = Some(([1, 1, 0], [2, 2, 0])),
                "windows",
            ),
            (|seen| seen.in_front = Some((7, 8)), "the app in front"),
            (|seen| seen.sent = Some((2, 4)), "emails at the server"),
            (|seen| seen.made = None, "messages made"),
            (
                |seen| seen.away_ms = seen.away_ms.is_none().then_some(123),
                "restart time",
            ),
            (
                |seen| {
                    let mut row = right(Case::Works).rows.pop().unwrap();
                    row["how"] = json!("not_quit");
                    seen.rows = vec![row];
                },
                "rows",
            ),
        ];
        for case in cases {
            for (change, problem) in changes {
                let mut seen = right(case);
                change(&mut seen);
                let problems = seen.problems(case);
                assert_eq!(problems.len(), 1, "{case:?} {problems:?}");
                assert!(problems[0].starts_with(problem), "{problems:?}");
            }
        }
    }
}
