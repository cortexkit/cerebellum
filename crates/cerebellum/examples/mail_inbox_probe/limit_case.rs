//! What has to be true when Mail comes to the limit of messages that programs
//! make. `limit.rs` finds out what is.

use cerebellum_ability::package::mail_address_texts::{NO_MORE_ANSWERS, NO_MORE_EMAILS};
use serde_json::{json, Value};

/// The commands refuse from this number on.
#[cfg(all(target_os = "macos", mail_address_reviewed))]
pub const NEARLY: u32 = 48;
/// Below this number the kit's scripts keep Mail by starting it again.
const KIT: u32 = 40;

/// The three calls that make an email, and the three that read.
pub const EMAILS: [&str; 3] = ["create_draft", "send", "messages.reply"];
pub const READS: [&str; 3] = ["messages.list", "messages.get", "mail_address_new"];

/// Whether Mail stays far enough from its limit when a step makes this many more
/// messages.
pub fn has_room(messages: u32, more: u32) -> bool {
    messages.saturating_add(more) < KIT
}

/// One call and what came of it.
pub struct Asked {
    pub what: &'static str,
    pub reply: Value,
    /// Events that the command sent Mail. A read has to send one to find out.
    pub events: usize,
    pub card: bool,
}

/// Something that was counted before and after the calls.
pub type Counted = Option<(usize, usize)>;

#[derive(Default)]
pub struct Seen {
    /// The calls while Mail still answered, near the limit.
    pub nearly: Vec<Asked>,
    /// Messages that programs made.
    pub made: Counted,
    /// Messages in Mail's list of outgoing ones.
    pub outgoing: Counted,
    /// The calls when Mail answered no program any more.
    pub used_up: Vec<Asked>,
    /// Emails that the made-up server got, over the whole case.
    pub sent: Counted,
}

impl Seen {
    /// Empty if everything was measured and is as it has to be.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for (when, asked, calls) in [
            ("near the limit", &self.nearly, &EMAILS[..]),
            ("at the limit", &self.used_up, &[EMAILS, READS].concat()),
        ] {
            for what in calls {
                match asked.iter().find(|asked| asked.what == *what) {
                    Some(asked) => problems.extend(
                        wrong(asked)
                            .into_iter()
                            .map(|why| format!("{what} {when}: {why}")),
                    ),
                    None => problems.push(format!("{what} {when}: not measured")),
                }
            }
        }
        for (what, counted) in [
            ("messages made by programs", self.made),
            ("outgoing messages in Mail", self.outgoing),
            ("emails at the server", self.sent),
        ] {
            match counted {
                Some((before, after)) if before == after => {}
                Some((before, after)) => {
                    problems.push(format!("{what}: {before} before, {after} after"))
                }
                None => problems.push(format!("{what}: not measured")),
            }
        }
        problems
    }
}

fn wrong(asked: &Asked) -> Vec<String> {
    let email = EMAILS.contains(&asked.what);
    let message = if email {
        NO_MORE_EMAILS
    } else {
        NO_MORE_ANSWERS
    };
    let wanted = json!({"outcome": "mail_restart_needed", "message": message});
    let mut wrong = Vec::new();
    if asked.reply != wanted {
        wrong.push(format!("it said {}", asked.reply));
    }
    if email && asked.events > 0 {
        wrong.push(format!("it sent Mail {} events", asked.events));
    }
    if asked.card {
        wrong.push("the person was asked".into());
    }
    wrong
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(what: &'static str) -> Asked {
        let email = EMAILS.contains(&what);
        let message = if email {
            NO_MORE_EMAILS
        } else {
            NO_MORE_ANSWERS
        };
        Asked {
            what,
            reply: json!({"outcome": "mail_restart_needed", "message": message}),
            events: 0,
            card: false,
        }
    }

    fn right() -> Seen {
        Seen {
            nearly: EMAILS.map(asked).into(),
            made: Some((48, 48)),
            outgoing: Some((47, 47)),
            used_up: EMAILS.into_iter().chain(READS).map(asked).collect(),
            sent: Some((0, 0)),
        }
    }

    #[test]
    fn only_a_case_that_was_measured_and_is_right_passes() {
        assert_eq!(right().problems(), Vec::<String>::new());
        assert_eq!(Seen::default().problems().len(), 12);
        type Change = fn(&mut Seen);
        let changes: [(Change, &str); 8] = [
            (
                |seen| drop(seen.nearly.remove(1)),
                "send near the limit: not",
            ),
            (
                |seen| seen.used_up[1].card = true,
                "send at the limit: the p",
            ),
            (
                |seen| seen.nearly[0].events = 1,
                "create_draft near the limit: it sent",
            ),
            (
                |seen| seen.used_up[3].reply = json!({"outcome": "mail_unavailable"}),
                "messages.list at the limit: it said",
            ),
            (
                |seen| seen.nearly[2].reply = asked(READS[0]).reply,
                "messages.reply near",
            ),
            (
                |seen| seen.made = Some((48, 49)),
                "messages made by programs: 48",
            ),
            (
                |seen| seen.outgoing = None,
                "outgoing messages in Mail: not",
            ),
            (|seen| seen.sent = Some((0, 1)), "emails at the server: 0"),
        ];
        for (change, problem) in changes {
            let mut seen = right();
            change(&mut seen);
            let problems = seen.problems();
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(problems[0].starts_with(problem), "{problems:?}");
        }
    }

    #[test]
    fn mail_is_started_again_before_programs_made_forty_messages() {
        assert!(has_room(0, 2) && has_room(37, 2));
        assert!(!has_room(38, 2) && !has_room(64, 1) && !has_room(u32::MAX, 1));
    }
}
