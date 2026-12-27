//! A reply leaves only after a draft of it showed its text above the original.

use std::sync::OnceLock;

use super::*;
use crate::{
    ability_use::host_command::mail::tests::{Draft, QUOTE},
    mail_replies::{Answered, MailReplies},
};

const BELOW: &str = "Nothing was sent. Apple Mail would put the reply below the original email. Ask the person to switch on “Place signature above quoted text” in Mail's settings, under Signatures. Then try again. A draft of it may be in Drafts in Apple Mail.";
const NOT_CHECKED: &str = "Nothing was sent. Alfonso couldn't check how Apple Mail wrote the reply. Try again later. A draft of it may be in Drafts in Apple Mail.";

fn refused(code: &str, message: &str) -> Value {
    json!({"outcome": code, "message": message, "residual_message": true})
}

/// How a draft shows the reply when it stands where it belongs.
fn right() -> String {
    format!("{BODY}\n{QUOTE}")
}

fn wrong() -> String {
    format!("{QUOTE}\n{BODY}")
}

/// A draft with the subject and the recipient of the reply.
fn ours(content: impl Into<String>) -> Draft {
    Draft {
        subject: "Re: Private question".into(),
        to: vec![WRITER.into()],
        content: content.into(),
    }
}

/// Calls `hook` with the pretend Mail, the step, and how often that step came
/// before.
fn mail(
    hook: impl Fn(&Fake, Step, usize) -> Option<Change> + std::marker::Send + Sync + 'static,
) -> Fake {
    let mut fake = Fake::default();
    let inner = fake.clone();
    fake.hook = Some(Arc::new(move |step| {
        let steps = inner.steps();
        let so_far = steps.iter().filter(|other| **other == step).count();
        // Every step but the Send is already in the list itself.
        let before = so_far.saturating_sub(1);
        hook(&inner, step, before)
    }));
    fake
}

fn is_noted(replies: &MailReplies) -> bool {
    let mail = original();
    let key = &mail.full.details.mail.key;
    let answered = replies.answered(Answered {
        account: &key.account,
        message_id: key.message_id.as_deref(),
        number: key.number,
        received_second: key.received_second,
    });
    answered.unwrap()
}

impl Replies {
    fn assert_not_sent_and_not_noted(&self) {
        let steps = self.fake.steps();
        assert_eq!(self.sent(), 0);
        // This is asked after the commit is marked.
        assert!(!steps.contains(&FinalReadBack), "{steps:?}");
        assert!(!is_noted(
            &self.f.planes.management.abilities.email_rules.replies
        ));
        assert_eq!(self.fake.signatures(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn a_reply_that_mail_puts_below_the_original_is_refused_at_once() {
    let mut fake = Fake::default();
    fake.signature_below = true;
    // The same reply, refused earlier for another reason. It says nothing about
    // the one that is made now.
    fake.add_draft(ours(right()));
    let rig = Replies::with(fake);
    assert_eq!(rig.approved().await, refused("reply_below_original", BELOW));
    let mut steps = vec![Accounts];
    steps.extend(built());
    assert_eq!(rig.fake.steps(), steps);
    rig.assert_not_sent_and_not_noted();
    assert_eq!(rig.journal().await[0]["how"], "reply_below_original");
}

#[tokio::test]
async fn a_reply_without_a_draft_is_refused_after_ten_seconds() {
    let rig = Replies::with(hooked(|at| {
        (at == SaveBeforeSend).then_some(Change::NoDraft)
    }));
    assert_eq!(
        rig.approved().await,
        refused("reply_not_checked", NOT_CHECKED)
    );
    let steps = rig.fake.steps();
    let looks = steps.iter().filter(|step| **step == DraftsAfter).count();
    // Each look takes 5 ms here, with 200 ms between two.
    assert_eq!(looks, 49);
    rig.assert_not_sent_and_not_noted();
}

#[tokio::test]
async fn a_draft_that_comes_late_or_empty_or_with_a_lost_answer_is_waited_for() {
    // The draft comes later than the Save.
    let late = mail(|mail, step, before| match step {
        SaveBeforeSend => Some(Change::NoDraft),
        DraftsAfter if before == 2 => {
            mail.add_draft(ours(right()));
            None
        }
        _ => None,
    });
    // It has no text at first. Mail gives a saved message a new number.
    let empty = mail(|mail, step, before| match step {
        SaveBeforeSend => {
            mail.add_draft(ours("\u{a0}\n"));
            Some(Change::NoDraft)
        }
        DraftsAfter if before == 1 => {
            mail.remove_draft("\u{a0}\n");
            mail.add_draft(ours(right()));
            None
        }
        _ => None,
    });
    let unanswered = |lost: Step, change: Change| {
        mail(move |_, step, before| (step == lost && before == 0).then_some(change))
    };
    for (case, fake) in [
        late,
        empty,
        unanswered(DraftsAfter, Change::LostReply),
        unanswered(ReadDraft, Change::LostReply),
        unanswered(ReadDraftHead, Change::LostReply),
        // The draft is gone between the two questions.
        unanswered(ReadDraft, Change::ObjectGone),
        unanswered(ReadDraftHead, Change::ObjectGone),
    ]
    .into_iter()
    .enumerate()
    {
        let rig = Replies::with(fake);
        let reply = rig.approved().await;
        assert_eq!(reply["result"]["status"], "sent", "{case}: {reply}");
    }
}

/// Mail on macOS 15 can save a reply before it has put the text into it, and that
/// draft never changes.
#[tokio::test]
async fn a_reply_that_mail_saved_without_its_text_is_saved_again() {
    let saves = |rig: &Replies| {
        let steps = rig.fake.steps();
        steps.iter().filter(|step| **step == SaveBeforeSend).count()
    };
    let without_text = |every_time: bool| {
        Replies::with(mail(move |mail, step, before| {
            let early = step == SaveBeforeSend && (every_time || before == 0);
            early.then(|| {
                mail.remove_draft(QUOTE);
                mail.add_draft(ours(QUOTE));
                Change::NoDraft
            })
        }))
    };

    let rig = without_text(false);
    let reply = rig.approved().await;
    assert_eq!(reply["result"]["status"], "sent", "{reply}");
    assert_eq!(saves(&rig), 2);

    let rig = without_text(true);
    let expected = refused("reply_not_checked", NOT_CHECKED);
    assert_eq!(rig.approved().await, expected);
    // The first one, and then about one in each of the ten seconds.
    assert!((9..=11).contains(&saves(&rig)), "{}", saves(&rig));
    rig.assert_not_sent_and_not_noted();
}

#[tokio::test]
async fn an_answer_that_stays_unreadable_lets_no_reply_out() {
    for lost in [DraftsAfter, ReadDraftHead, ReadDraft] {
        let rig = Replies::with(hooked(move |at| (at == lost).then_some(Change::LostReply)));
        let expected = refused("reply_not_checked", NOT_CHECKED);
        assert_eq!(rig.approved().await, expected, "{lost:?}");
        rig.assert_not_sent_and_not_noted();
    }

    // Without the numbers from before nothing is made.
    let rig = Replies::with(hooked(|at| {
        (at == DraftsBefore).then_some(Change::LostReply)
    }));
    let reply = rig.approved().await;
    assert_eq!(reply["outcome"], "mail_failed", "{reply}");
    assert_eq!(reply.get("residual_message"), None);
    assert_eq!(rig.fake.replied_to(), Vec::<u64>::new());

    // A Mail that was closed says so, and isn't asked again.
    let rig = Replies::with(hooked(|at| (at == ReadDraft).then_some(Change::NotRunning)));
    assert_eq!(rig.approved().await["outcome"], "mail_not_running");
    assert_eq!(rig.fake.steps().last(), Some(&ReadDraft));
    rig.assert_not_sent_and_not_noted();
}

/// Mail lists the other draft first. It has another subject or recipient, so whatever
/// it says decides nothing.
#[tokio::test]
async fn another_new_draft_never_stops_a_right_reply_nor_lets_a_wrong_one_out() {
    let to_ada = |content: String| Draft {
        to: vec!["ada@example.com".into()],
        ..ours(content)
    };
    let another_subject = |content: String| Draft {
        subject: "Re: Another question".into(),
        ..ours(content)
    };
    for other in [
        ours("Dear Ada,"),
        to_ada(String::new()),
        to_ada(wrong()),
        to_ada(right()),
        another_subject(wrong()),
        another_subject(right()),
    ] {
        let case = other.content.clone();
        for (below, unread) in [(false, false), (false, true), (true, false)] {
            let other = other.clone();
            let mut fake = mail(move |mail, step, before| match step {
                SaveBeforeSend => {
                    mail.add_draft(other.clone());
                    None
                }
                // The second question is about our own draft.
                ReadDraftHead if unread && before == 1 => Some(Change::LostReply),
                _ => None,
            });
            fake.signature_below = below;
            let rig = Replies::with(fake);
            let reply = rig.approved().await;
            if below {
                assert_eq!(reply, refused("reply_below_original", BELOW), "{case:?}");
                rig.assert_not_sent_and_not_noted();
            } else {
                assert_eq!(reply["result"]["status"], "sent", "{case:?}: {reply}");
            }
        }
    }
}

/// A draft of an earlier try can get a new number while the reply is made. It has the
/// same subject, recipient and text, but the person's setting may have been another.
#[tokio::test]
async fn of_two_drafts_of_the_reply_the_one_with_the_text_below_decides() {
    for (earlier, below) in [(right(), true), (wrong(), false)] {
        let mut fake = mail(move |mail, step, _| {
            if step == SaveBeforeSend {
                mail.add_draft(ours(earlier.clone()));
            }
            None
        });
        fake.signature_below = below;
        let rig = Replies::with(fake);
        let expected = refused("reply_below_original", BELOW);
        assert_eq!(rig.approved().await, expected, "{below}");
        rig.assert_not_sent_and_not_noted();
    }

    // One that can't be read doesn't let the other one pass.
    for unreadable in [Some(Change::LostReply), None] {
        let rig = Replies::with(mail(move |mail, step, before| match step {
            SaveBeforeSend => {
                mail.add_draft(ours(""));
                None
            }
            ReadDraft if before % 2 == 0 => unreadable,
            _ => None,
        }));
        let expected = refused("reply_not_checked", NOT_CHECKED);
        assert_eq!(rig.approved().await, expected);
        rig.assert_not_sent_and_not_noted();
    }
}

/// Then nobody can know yet whose draft it is.
#[tokio::test]
async fn a_draft_that_mail_lists_before_its_subject_or_recipient_is_looked_at_again() {
    let without = |subject: bool, recipient: bool| {
        let mut draft = ours("");
        if subject {
            draft.subject = " ".into();
        }
        if recipient {
            draft.to.clear();
        }
        draft
    };
    for early in [
        without(true, true),
        without(true, false),
        without(false, true),
    ] {
        // An older draft of the same reply, which got a new number at that moment, must
        // not speak for the one that is to leave.
        for (twin, content) in [(false, right()), (true, right()), (true, wrong())] {
            let below = content == wrong();
            let early = early.clone();
            let rig = Replies::with(mail(move |mail, step, before| match step {
                SaveBeforeSend => {
                    if twin {
                        mail.add_draft(ours(right()));
                    }
                    mail.add_draft(early.clone());
                    Some(Change::NoDraft)
                }
                DraftsAfter if before == 1 => {
                    mail.change_draft("", ours(content.clone()));
                    None
                }
                _ => None,
            }));
            let reply = rig.approved().await;
            if below {
                assert_eq!(reply, refused("reply_below_original", BELOW));
                rig.assert_not_sent_and_not_noted();
            } else {
                assert_eq!(reply["result"]["status"], "sent", "{twin}: {reply}");
            }
        }
    }
}

/// Mail on macOS 26 can list a draft of ours before its subject and recipients are the
/// final ones.
#[tokio::test]
async fn a_draft_that_seemed_to_be_another_one_is_read_again_until_ours_is_found() {
    let another = |content: &str| Draft {
        subject: "Draft".into(),
        to: vec!["ada@example.com".into()],
        content: content.into(),
    };
    // What it is at the first look, and what it is from the third one on.
    let cases = [
        (another("early"), Some(ours(right())), None),
        (
            another("early"),
            Some(ours(wrong())),
            Some(("reply_below_original", BELOW)),
        ),
        (
            another(&right()),
            None,
            Some(("reply_not_checked", NOT_CHECKED)),
        ),
        // Ours from the start, with the text below the original.
        (ours(wrong()), None, Some(("reply_below_original", BELOW))),
    ];
    for (case, (early, later, refusal)) in cases.into_iter().enumerate() {
        let stays = later.is_none();
        let rig = Replies::with(mail(move |mail, step, before| match step {
            SaveBeforeSend => {
                mail.add_draft(early.clone());
                Some(Change::NoDraft)
            }
            DraftsAfter if before == 2 => {
                if let Some(later) = &later {
                    mail.change_draft(&early.content, later.clone());
                }
                None
            }
            _ => None,
        }));
        let reply = rig.approved().await;
        let steps = rig.fake.steps();
        let count = |wanted| steps.iter().filter(|step| **step == wanted).count();
        match refusal {
            Some((code, message)) => {
                assert_eq!(reply, refused(code, message), "{case}");
                rig.assert_not_sent_and_not_noted();
            }
            None => assert_eq!(reply["result"]["status"], "sent", "{case}: {reply}"),
        }
        if stays && count(DraftsAfter) > 1 {
            // Somebody else's draft: read about once in each of the ten seconds.
            assert!((9..=11).contains(&count(ReadDraftHead)), "{steps:?}");
            assert_eq!(count(ReadDraft), 0, "its text says nothing");
            assert!(count(DraftsAfter) > 40, "{steps:?}");
        }
    }
}

#[tokio::test]
async fn the_draft_is_read_before_the_commit_and_the_note() {
    let replies: Arc<OnceLock<Arc<MailReplies>>> = Arc::default();
    let known = Arc::clone(&replies);
    let mut fake = hooked(move |at| {
        if at == ReadDraft {
            assert!(!is_noted(known.get().unwrap()));
        }
        None
    });
    let marked = Arc::<Mutex<Vec<Step>>>::default();
    let (at_mark, inner) = (Arc::clone(&marked), fake.clone());
    fake.checks.after_mark = Some(Arc::new(move || {
        *at_mark.lock().unwrap() = inner.steps();
    }));
    let rig = Replies::with(fake);
    let store = Arc::clone(&rig.f.planes.management.abilities.email_rules.replies);
    assert!(replies.set(Arc::clone(&store)).is_ok());
    assert_eq!(rig.approved().await["result"]["status"], "sent");
    assert_eq!(marked.lock().unwrap().last(), Some(&ReadDraft));
    assert!(is_noted(&store));
}

#[tokio::test]
async fn a_permission_that_ends_while_the_draft_is_waited_for_ends_the_reply() {
    let grants: Arc<OnceLock<Arc<AbilityGrants>>> = Arc::default();
    let known = Arc::clone(&grants);
    let rig = Replies::with(mail(move |_, step, before| match step {
        SaveBeforeSend => Some(Change::NoDraft),
        DraftsAfter if before == 1 => {
            change(known.get().unwrap(), None);
            None
        }
        _ => None,
    }));
    assert!(grants.set(rig.grants()).is_ok());
    let expected = refused("withdrawn", NOT_SENT);
    assert_eq!(rig.approved().await, expected);
    assert_eq!(rig.fake.steps().last(), Some(&DraftsAfter));
    rig.assert_not_sent_and_not_noted();
}
