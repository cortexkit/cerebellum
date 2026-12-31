use std::{sync::Arc, time::Duration};

#[cfg(all(test, mail_address_reviewed))]
use cerebellum_ability::mail_reply::Sign;
use serde_json::{json, Value};
use tokio::{sync::oneshot, time::Instant};

use crate::{
    agent_grants::AgentGrants,
    cingulate_client::{
        desk::ConsentDesk,
        live_call::LiveCall,
        route::{CallError, CingulateRoute},
        wire::{self, CardState, Record, RefusalCode},
    },
    consent_card::{
        words::{Members, Texts, Where},
        Fact, Fonso, Name, Phrase, Said, MAX_OPTION_LABEL_CHARS,
    },
    fleet_permissions::MailChoice,
};

use super::{MailDraft, Refusal};

const APPROVE: &str = "approve";
const ALWAYS: &str = "always_exact";
const MAX_PREVIEW_BYTES: usize = 81_920;
const AWAIT_MS: u64 = 1_000;

pub(super) fn preview(sender: &str, draft: &MailDraft) -> Result<String, Refusal> {
    complete_preview(format!(
        "From: {sender}\nTo: {}\nSubject: {}\n\n{}",
        draft.to().join(", "),
        draft.subject(),
        draft.body(),
    ))
}

fn complete_preview(text: String) -> Result<String, Refusal> {
    if text.len() <= MAX_PREVIEW_BYTES {
        Ok(text)
    } else {
        Err(Refusal::new("internal_error"))
    }
}

/// What the card says besides the email itself. None of it may come from the
/// Fonso or from an email: Approvals keeps it, unlike the preview.
pub(in super::super) struct Card {
    pub(in super::super) title: Phrase,
    pub(in super::super) prompt: Phrase,
    pub(in super::super) operation: &'static str,
    pub(in super::super) send: Phrase,
    pub(in super::super) decline: Phrase,
    /// The end of the call can come first.
    pub(in super::super) lifetime: Duration,
    /// What the person should know before they answer. All of it goes into one fact in
    /// front of the other facts, so that a small screen shows it. Empty when there is
    /// nothing to say.
    pub(in super::super) note: Vec<Phrase>,
    /// Labels and values.
    pub(in super::super) facts: Vec<(Phrase, Phrase)>,
}

impl Card {
    pub(in super::super) const SEND: Self = Self {
        title: Phrase::SendEmailWithAppleMail,
        prompt: Phrase::AskToSendThisEmail,
        operation: "mail.send",
        send: Phrase::Send,
        decline: Phrase::DontSend,
        lifetime: Duration::from_secs(10 * 60),
        note: Vec::new(),
        facts: Vec::new(),
    };
}

/// The words of the answer that saves a rule for `recipient`, or `None` when
/// the whole address doesn't fit. A shortened one could look like another.
/// The name of the Fonso is left out when it's unknown or leaves no room for the address.
/// `counts` is [`Where::ThisComputer`] for an answer that counts on this computer only,
/// although the person has others.
pub(super) fn always_label(fonso: Option<&Fonso>, recipient: &str, counts: Where) -> Option<Said> {
    let label = |fonso| {
        let label = Said::from(Phrase::AlwaysAllowEmailsTo {
            fonso,
            address: Name::new(recipient),
            r#where: counts,
        });
        (label.english().chars().count() <= MAX_OPTION_LABEL_CHARS).then_some(label)
    };
    fonso
        .and_then(|fonso| label(Some(fonso.clone())))
        .or_else(|| label(None))
}

/// The answer that saves a permission, as the card offers it.
pub(super) struct Always {
    pub(super) label: Said,
    /// Set when the answer counts on all of the person's computers.
    pub(super) everywhere: Option<Everywhere>,
}

pub(super) struct Everywhere {
    /// What the person's device signs.
    pub(super) grant: Value,
    /// The words for an app that can't sign. Its answer counts on this computer only.
    pub(super) local_label: Said,
    pub(super) choice: MailChoice,
    /// Who takes in the signed answer if the call has ended before it came.
    pub(super) grants: Arc<AgentGrants>,
}

/// Only the answer that saves a permission names the Fonso. The apps name it above
/// the card, too, from the verified subject that Approvals serves.
pub(super) struct Preview {
    pub(super) review_id: String,
    pub(super) text: String,
    /// The answer that saves a permission, when the card offers it.
    pub(super) always: Option<Always>,
}

impl Preview {
    /// The request as `params`, and beside it the facts of its texts as `words`, if they
    /// can be sent.
    fn render(&self, card: &Card, expires_in_ms: u64) -> Value {
        let said = |phrase: &Phrase| Said::from(phrase.clone());
        let (title, prompt) = (said(&card.title), said(&card.prompt));
        let (send, decline) = (said(&card.send), said(&card.decline));
        let target = Said::as_written("Apple Mail");
        let email = Said::from(Phrase::Email);
        let mut facts: Vec<_> = card
            .facts
            .iter()
            .map(|(label, value)| Fact::new(said(label), said(value)))
            .collect();
        if !card.note.is_empty() {
            let note = Said::sentences(card.note.iter().map(said));
            facts.insert(0, Fact::new(Phrase::Note, note));
        }

        let mut options = vec![json!({
            "id": APPROVE, "label": send, "effect": "grant", "once": true
        })];
        let mut texts: Vec<(&str, Members<'_>)> = vec![(APPROVE, vec![("label", &send)])];
        if let Some(always) = &self.always {
            // A signature with the device's first key is that check, so nobody is asked
            // twice.
            let mut option = json!({
                "id": ALWAYS, "label": always.label, "effect": "grant", "require_presence": true
            });
            let mut members: Members<'_> = vec![("label", &always.label)];
            if let Some(everywhere) = &always.everywhere {
                option["local_label"] = json!(everywhere.local_label);
                option["grant"] = everywhere.grant.clone();
                members.push(("local_label", &everywhere.local_label));
            }
            options.push(option);
            texts.push((ALWAYS, members));
        }
        options.push(json!({"id": "deny", "label": decline, "effect": "decline"}));
        texts.push(("deny", vec![("label", &decline)]));

        let mut params = json!({
            "kind": "consent",
            "title": title,
            "prompt": prompt,
            "target": {"kind": "app", "label": target},
            "scope": {"operation": card.operation},
            "options": options,
            "default": "deny", "on_expiry": "deny", "urgency": "high",
            "material_damage": true, "late_execution": "notify_only",
            "requester_ref": self.review_id, "expires_in_ms": expires_in_ms,
            "transient_preview": {"label": email, "complete": true, "text": self.text},
        });
        if !facts.is_empty() {
            params["facts"] = json!(facts);
        }
        let words = Texts {
            title: &title,
            prompt: &prompt,
            target: &target,
            facts: &facts,
            options: texts,
            transient_preview: Some(&email),
            picks: Vec::new(),
        }
        .words();
        let mut body = json!({ "params": params });
        if let Some(words) = words {
            body["words"] = words;
        }
        body
    }
}

/// File the card, with the facts of its texts if the approval service takes them. If it
/// says that they don't cover the card, file it once more in English: that is better for
/// the person than no card.
async fn request(
    route: &mut dyn CingulateRoute,
    mut body: Value,
    expires: Instant,
    authority: CardAuthority<'_>,
    answer: &mut oneshot::Sender<Result<Granted, Refusal>>,
) -> Result<Value, Refusal> {
    let mut params = body["params"].take();
    let takes_words = route.features().is_some_and(|features| features.card_words);
    let words = body.get_mut("words").filter(|_| takes_words);
    let Some(words) = words.map(Value::take) else {
        return request_once(route, params, expires, authority, answer)
            .await?
            .map_err(call_failure);
    };
    let mut with_words = params.clone();
    with_words["words"] = words;
    let filed = request_once(route, with_words, expires, authority, answer).await?;
    let left = expires
        .saturating_duration_since(Instant::now())
        .as_millis() as u64;
    match filed {
        Err(CallError::Refused(refusal)) if refusal.words_incomplete() && left > 0 => {
            params["expires_in_ms"] = json!(left);
            request_once(route, params, expires, authority, answer)
                .await?
                .map_err(call_failure)
        }
        filed => filed.map_err(call_failure),
    }
}

#[derive(Clone, Copy)]
enum CardAuthority<'a> {
    Call(&'a Arc<crate::ability_grants::InvocationGuard>),
    #[cfg(test)]
    WordingFixture,
}

async fn request_once(
    route: &mut dyn CingulateRoute,
    params: Value,
    expires: Instant,
    authority: CardAuthority<'_>,
    answer: &mut oneshot::Sender<Result<Granted, Refusal>>,
) -> Result<Result<Value, CallError>, Refusal> {
    let _reservation = match authority {
        CardAuthority::Call(guard) => tokio::select! {
            biased;
            () = answer.closed() => return Err(Refusal::new("withdrawn")),
            reserved = guard.reserve_read(Some(expires)) => reserved.map_err(super::super::authority::grant_refusal)?,
        },
        #[cfg(test)]
        CardAuthority::WordingFixture => None,
    };
    if Instant::now() >= expires {
        return Err(Refusal::new("expired"));
    }
    tokio::time::timeout_at(expires, route.call(wire::CONSENT_REQUEST, params))
        .await
        .map_err(|_| Refusal::new("expired"))
}

pub(super) async fn open(
    desk: &ConsentDesk,
    live: &LiveCall,
) -> Result<Box<dyn CingulateRoute>, Refusal> {
    let route = desk.open_live_route(live).await.map_err(call_failure)?;
    if !route
        .features()
        .is_some_and(|features| features.transient_preview_once)
    {
        return Err(Refusal::new("consent_unavailable"));
    }
    Ok(route)
}

/// Each card about an email, for tests of cards.
#[cfg(all(test, mail_reviewed))]
pub(crate) fn samples() -> Vec<(&'static str, Value)> {
    let recipient = "anna@example.com";
    let cedar = Fonso::named("agent-cedar", "Cedar");
    let label = || always_label(cedar.as_ref(), recipient, Where::Unsaid).unwrap();
    let here = || always_label(cedar.as_ref(), recipient, Where::ThisComputer).unwrap();
    let text = "From: ada@example.com\nTo: anna@example.com\nSubject: Apples\n\nTwelve.";
    let shown = |card: Card, always| {
        let preview = Preview {
            review_id: "00000000000000000000000000000001".into(),
            text: text.into(),
            always,
        };
        preview.render(&card, 10_000)
    };
    let once = |label| {
        Some(Always {
            label,
            everywhere: None,
        })
    };
    let everywhere = Always {
        label: label(),
        everywhere: Some(Everywhere {
            grant: json!({"computers": ["studio", "laptop"]}),
            local_label: here(),
            choice: MailChoice::new("agent-cedar", "ada@example.com", recipient).unwrap(),
            grants: Arc::new(AgentGrants::in_memory(None)),
        }),
    };
    vec![
        ("email", shown(Card::SEND, None)),
        ("email-always", shown(Card::SEND, once(label()))),
        (
            "email-always-without-a-name",
            shown(
                Card::SEND,
                once(always_label(None, recipient, Where::Unsaid).unwrap()),
            ),
        ),
        (
            "email-always-on-this-computer",
            shown(Card::SEND, once(here())),
        ),
        (
            "email-always-on-all-computers",
            shown(Card::SEND, Some(everywhere)),
        ),
        #[cfg(mail_address_reviewed)]
        (
            "email-reply",
            shown(super::super::reply::card(&[], false), None),
        ),
        #[cfg(mail_address_reviewed)]
        (
            "email-reply-with-notes",
            shown(
                super::super::reply::card(
                    &[Sign::Answered, Sign::Unchecked, Sign::Automatic],
                    true,
                ),
                None,
            ),
        ),
        #[cfg(mail_address_reviewed)]
        (
            "email-reply-not-proven",
            shown(super::super::reply::card(&[Sign::NotProven], false), None),
        ),
    ]
}

/// What a granting answer allows.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Grant {
    /// This email only.
    Once,
    /// Emails from this sender to this recipient from now on, and then this email. With
    /// what the person's device signed for all of their computers, if it did. Otherwise
    /// it's a rule of this computer.
    Always(Option<Vec<Value>>),
}

/// The answer, and the channel that says it was applied.
pub(super) type Granted = (Grant, oneshot::Sender<()>);
type Decision = oneshot::Receiver<Result<Granted, Refusal>>;

/// An answer that saves a rule counts only on a card that offered it, and only
/// with the device check that Approvals recorded with it.
fn grant(record: &Record, always_offered: bool) -> Option<Grant> {
    if record.state != CardState::Answered {
        return None;
    }
    match record.answered_choice_id.as_deref()? {
        APPROVE => Some(Grant::Once),
        ALWAYS if always_offered && record.raw["presence"] == "verified" => {
            Some(Grant::Always(record.grant_containers().map(<[_]>::to_vec)))
        }
        _ => None,
    }
}

pub(super) fn file(
    mut route: Box<dyn CingulateRoute>,
    card: Card,
    preview: Preview,
    cutoff: Instant,
    guard: Arc<crate::ability_grants::InvocationGuard>,
) -> Result<(Decision, Instant), Refusal> {
    let now = Instant::now();
    let remaining = cutoff.saturating_duration_since(now).min(card.lifetime);
    let millis = remaining.as_millis() as u64;
    if millis == 0 {
        return Err(Refusal::new("expired"));
    }
    let expires = now + Duration::from_millis(millis);
    let (mut answer, received) = oneshot::channel();
    // Keep ownership of any in-flight filing on the opened route. If the
    // invocation stops first, the review and guard can end immediately and
    // this task can withdraw the card as soon as its id comes back.
    tokio::spawn(async move {
        if answer.is_closed() || Instant::now() >= expires {
            let _ = answer.send(Err(Refusal::new("expired")));
            return;
        }
        let review_id = preview.review_id.clone();
        let always_offered = preview.always.is_some();
        let filed = request(
            &mut *route,
            preview.render(&card, millis),
            expires,
            CardAuthority::Call(&guard),
            &mut answer,
        )
        .await;
        let id = match filed {
            Ok(value) => match value["elicitation_id"].as_str().filter(|id| !id.is_empty()) {
                Some(id) => id.to_owned(),
                None => {
                    let _ = answer.send(Err(Refusal::new("consent_unavailable")));
                    return;
                }
            },
            Err(error) => {
                let _ = answer.send(Err(error));
                return;
            }
        };
        let established = tokio::select! {
            biased;
            () = answer.closed() => Err(Refusal::new("withdrawn")),
            checked = guard.prepare_mail_command(expires, false, false) => checked.map_err(super::super::authority::grant_refusal),
        };
        // The outstanding request owns the filing hold, not the withdrawal
        // or delivery of an already signed rule. The command has its own count.
        drop(guard);
        let left = if let Err(refusal) = established {
            let _ = answer.send(Err(refusal));
            Some(None)
        } else {
            wait(
                &mut *route,
                &id,
                &review_id,
                always_offered,
                expires,
                answer,
            )
            .await
        };
        let Some(unused) = left else {
            return;
        };
        let withdrawn = route
            .call(wire::CONSENT_WITHDRAW, wire::id_params(&id))
            .await;
        let Some(everywhere) = preview.always.and_then(|always| always.everywhere) else {
            return;
        };
        // The person can have answered in the moment in which the call ended.
        let unused = match (unused, withdrawn.ok().and_then(Record::parse)) {
            (None, Some(record)) if record.state == CardState::Answered => {
                let answered = route.call(wire::CONSENT_GET, wire::id_params(&id)).await;
                answered
                    .ok()
                    .and_then(Record::parse)
                    .filter(|record| is_ours(record, &id, &review_id))
                    .and_then(|record| grant(&record, always_offered))
            }
            (unused, _) => unused,
        };
        if let Some(Grant::Always(Some(containers))) = unused {
            everywhere.take_in_late(&containers).await;
        }
    });
    Ok((received, expires))
}

impl Everywhere {
    /// Take in a signed permission although no email can be sent for it any more. If this
    /// fails, or the program ends before it, Connected Devices still delivers it.
    async fn take_in_late(&self, containers: &[Value]) {
        let choice = Some(&self.choice);
        let _ = self.grants.take_in_mail_answer(containers, choice).await;
    }
}

fn is_ours(record: &Record, id: &str, review_id: &str) -> bool {
    record.elicitation_id == id && record.requester_ref.as_deref() == Some(review_id)
}

/// `None` when the answer was applied or the card has ended. Otherwise the card still
/// needs a withdrawal request, and this is the granting answer that nobody used, if one
/// came.
async fn wait(
    route: &mut dyn CingulateRoute,
    id: &str,
    review_id: &str,
    always_offered: bool,
    expires: Instant,
    mut answer: oneshot::Sender<Result<Granted, Refusal>>,
) -> Option<Option<Grant>> {
    loop {
        let remaining = expires
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        if remaining == 0 || answer.is_closed() {
            let _ = answer.send(Err(Refusal::new("expired")));
            return Some(None);
        }
        let read = route
            .call(
                wire::CONSENT_AWAIT,
                wire::await_params(id, remaining.min(AWAIT_MS)),
            )
            .await;
        let record = match read {
            Ok(value) => match Record::parse(value) {
                Some(record) if is_ours(&record, id, review_id) => record,
                _ => {
                    let _ = answer.send(Err(Refusal::new("consent_unavailable")));
                    return Some(None);
                }
            },
            Err(error) => {
                let _ = answer.send(Err(call_failure(error)));
                return Some(None);
            }
        };
        if let Some(grant) = grant(&record, always_offered) {
            let (registered, applied) = oneshot::channel();
            // Only the invocation that owns the matching open review can
            // turn this answer into approval. No other consumer sees it.
            let given = answer.send(Ok((grant.clone(), registered))).is_ok();
            let applied = given && applied.await.is_ok();
            return (!applied).then_some(Some(grant));
        }
        match (record.state, record.answered_choice_id.as_deref()) {
            (CardState::Pending, _) => {
                tokio::select! {
                    _ = answer.closed() => return Some(None),
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {},
                }
            }
            (state, choice) => {
                let (code, withdraw) = match (state, choice) {
                    (CardState::Answered, Some("deny")) => ("declined", false),
                    (CardState::Expired, _) => ("expired", false),
                    (CardState::Withdrawn, _) => ("withdrawn", false),
                    _ => ("consent_unavailable", true),
                };
                let _ = answer.send(Err(Refusal::new(code)));
                return withdraw.then_some(None);
            }
        }
    }
}

fn call_failure(error: CallError) -> Refusal {
    Refusal::new(match error {
        CallError::NotLive => "withdrawn",
        CallError::Refused(refused) => match refused.code {
            RefusalCode::Expired => "expired",
            RefusalCode::Cancelled => "cancelled",
            RefusalCode::Unknown(code) if code == "preview_unavailable" => "withdrawn",
            _ => "consent_unavailable",
        },
        _ => "consent_unavailable",
    })
}

#[cfg(test)]
#[test]
fn send_card_names_mail_without_the_fonso_id_or_the_answering_device() {
    let card = Preview {
        review_id: "review".into(),
        text: "message".into(),
        always: None,
    }
    .render(&Card::SEND, 10_000);
    let card = &card["params"];

    assert_eq!(card["title"], "Send email with Apple Mail");
    assert_eq!(card["prompt"], "Send this email with Apple Mail?");
}

#[cfg(test)]
#[test]
fn complete_preview_never_truncates() {
    let text = "🧪".repeat(20_480);
    assert_eq!(text.len(), 81_920);
    assert_eq!(complete_preview(text.clone()).ok(), Some(text.clone()));
    let Err(refusal) = complete_preview(text + "x") else {
        panic!("a preview one byte over the cap must be refused");
    };
    assert_eq!(refusal.code, "internal_error");
}

#[cfg(test)]
#[test]
fn every_note_goes_into_one_fact_that_approvals_accepts() {
    use cerebellum_ability::package::mail_address_texts as texts;

    // Answered, unchecked and automatic are the three longest sentences that
    // can apply at once: `unchecked` and `not_proven` never stand together.
    let card = Card {
        note: vec![
            Phrase::EmailAlreadyAnswered,
            Phrase::EmailNotChecked,
            Phrase::EmailLooksAutomatic,
        ],
        facts: vec![(Phrase::OriginalEmail, Phrase::MailAddsItBelow)],
        ..Card::SEND
    };
    let preview = Preview {
        review_id: "00000000000000000000000000000001".into(),
        text: "body".into(),
        always: None,
    };
    let mut params = preview.render(&card, 10_000)["params"].take();
    let value = format!(
        "{} {} {}",
        texts::NOTE_ANSWERED,
        texts::NOTE_UNCHECKED,
        texts::NOTE_AUTOMATIC
    );
    assert_eq!(
        params["facts"],
        json!([
            {"label": "Note", "value": value},
            {"label": "Original email", "value": "Mail adds it below the reply."},
        ])
    );
    // The longest possible Note value is 171 characters. Neither the consent
    // code nor Approvals' recorded request contract sets a length or count cap
    // on facts (unlike the 200-character option label cap).
    assert_eq!(value.chars().count(), 171);
    // The recorded contract is older than the preview and the one-time choice.
    params.as_object_mut().unwrap().remove("transient_preview");
    for option in params["options"].as_array_mut().unwrap() {
        option.as_object_mut().unwrap().remove("once");
    }
    assert_eq!(crate::consent_card::core_verdict(&params), Ok(()));
}

/// A card with incomplete facts is refused, and nothing was filed then.
#[cfg(test)]
#[tokio::test]
async fn an_email_with_incomplete_facts_is_filed_once_more_in_english() {
    use crate::cingulate_client::{features::CingulateFeatures, route::BoxFuture, wire::Refusal};

    struct Peer {
        card_words: bool,
        refuses: usize,
        sent: Vec<Value>,
    }

    impl CingulateRoute for Peer {
        fn features(&self) -> Option<CingulateFeatures> {
            Some(CingulateFeatures {
                card_words: self.card_words,
                ..Default::default()
            })
        }
        fn call<'a>(
            &'a mut self,
            method: &'a str,
            params: Value,
        ) -> BoxFuture<'a, Result<Value, CallError>> {
            assert_eq!(method, wire::CONSENT_REQUEST);
            self.sent.push(params);
            let refused = self.sent.len() <= self.refuses;
            Box::pin(async move {
                if refused {
                    return Err(CallError::Refused(Refusal {
                        code: RefusalCode::InvalidRequest,
                        message: "words.title does not match".into(),
                        reason: Some("words_incomplete".into()),
                    }));
                }
                Ok(json!({"elicitation_id": "el"}))
            })
        }
    }

    let preview = Preview {
        review_id: "00000000000000000000000000000001".into(),
        text: "message".into(),
        always: None,
    };
    let body = preview.render(&Card::SEND, 60_000);
    let file = async |card_words, refuses| {
        let mut peer = Peer {
            card_words,
            refuses,
            sent: Vec::new(),
        };
        let expires = Instant::now() + Duration::from_secs(60);
        let (mut answer, _received) = oneshot::channel();
        let filed = request(
            &mut peer,
            body.clone(),
            expires,
            CardAuthority::WordingFixture,
            &mut answer,
        )
        .await;
        (peer.sent, filed.is_ok())
    };

    let (sent, filed) = file(false, 0).await;
    assert_eq!((sent, filed), (vec![body["params"].clone()], true));

    let (sent, filed) = file(true, 0).await;
    assert!(filed && sent.len() == 1);
    assert_eq!(sent[0]["words"], body["words"]);
    assert!(body["words"].is_object());

    let (sent, filed) = file(true, 1).await;
    assert!(filed && sent.len() == 2);
    assert!(sent[0].get("words").is_some() && sent[1].get("words").is_none());
    assert_eq!(sent[1]["transient_preview"]["text"], "message");

    // Another refusal ends it, so nobody asks again and again.
    let (sent, filed) = file(true, 2).await;
    assert_eq!((sent.len(), filed), (2, false));
}
