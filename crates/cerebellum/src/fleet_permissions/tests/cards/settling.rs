//! How an answer is settled: by one of several calls, after a removal, and with an older
//! permission of this computer beside it. And which choice asks for the device check.

use super::stand_in::{fonso, removal_by_row, tapped};
use super::*;
use crate::agent_grants::BrowserTarget;
use crate::website_access::WebsiteAccessOffer;

impl Module {
    /// What the card's own history says came of the answer.
    fn history(&self) -> Value {
        let card = self.planes.consent.raised(CARD).unwrap();
        serde_json::to_value(card.lifecycle).unwrap()["website_effect"].clone()
    }
}

/// Approvals takes a second to say whether a tap is enough. Meanwhile another call of the
/// same Fonso reads the answers.
#[tokio::test]
async fn another_call_settles_an_answer_like_the_one_that_still_takes_it_in() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    desk.setting.hangs.store(true, Ordering::SeqCst);
    let (called, asked) = tokio::sync::oneshot::channel();
    let (send, reply) = tokio::sync::oneshot::channel();
    module
        .consent
        .raises(CARD)
        .script
        .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
    let other_call = async {
        tokio::time::timeout(HANG_GUARD, asked)
            .await
            .expect("the call asks the person")
            .unwrap();
        desk.pass(2);
        let card = module.consent.cards().pop().unwrap();
        let (answer, _) = tapped(&desk, &card);
        module.consent.feed(json!([answer.clone()]));
        send.send(answer).unwrap();
        tokio::time::timeout(HANG_GUARD, async {
            while desk.setting.asked.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("the first call takes the answer in");
        let status = json!({"name": "browser_use", "arguments": {"action": "status"}});
        exchange(&module.planes, HEAD, 4, status).await;
    };
    let (reply, ()) = tokio::join!(module.call(open_page(SITE)), other_call);
    assert_eq!(desk.setting.asked.load(Ordering::SeqCst), 2);
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(module.navigations(), 1);
    let [row] = &desk.rows_of_this_computer()[..] else {
        panic!("one row for 30 minutes");
    };
    let history = module.history();
    assert_eq!(history["outcome"], "applied", "{history}");
    assert_eq!(
        history["expires_no_later_than_ms"],
        json!(row.expires_at_ms)
    );
}

#[tokio::test]
async fn the_history_says_what_the_settled_answer_did() {
    let applied = |history: &Value| history["outcome"] == "applied";
    let desk = Desk::ready().await;
    let signed = module(&desk).await;
    let answer = async |card: &Value| desk.signed(card, ALWAYS);
    signed.open_page(&desk, SITE, answer).await;
    let history = signed.history();
    assert!(applied(&history), "{history}");
    assert_eq!(history.get("expires_no_later_than_ms"), None);

    let desk = Desk::ready().await;
    let refused = module(&desk).await;
    let answer = async |_: &Value| desk.chosen(ALWAYS, Some(json!(["nothing"])));
    refused.open_page(&desk, SITE, answer).await;
    assert_eq!(refused.history(), json!({"outcome": "not_applied"}));

    // Nobody waits, and the permission can't count yet. It can begin to at any moment.
    let desk = Desk::ready().await;
    let later = module(&desk).await;
    let card = later.card_for(&[SITE], 3).await;
    desk.pass(2);
    let (answer, _) = tapped(&desk, &card);
    later.consent.feed(json!([answer]));
    later.asks_again(SITE).await;
    assert!(later.planes.consent.raised(CARD).unwrap().applied);
    assert_eq!(later.history(), Value::Null);
}

/// A removal can come from a computer whose clock is ahead of this one. Until its date, no
/// new permission for the site would count.
#[tokio::test]
async fn a_choice_that_would_count_only_later_is_offered_for_this_computer() {
    let desk = Desk::ready().await;
    let ahead = desk.clock_now() + 20 * 60 * 1_000;
    let removal = removal_by_row(9, &row_key(FONSO, EXAMPLE), ahead);
    desk.deliver(&removal).await.unwrap();
    let plain = |mut card: Value| {
        card.as_object_mut().unwrap().remove("requester_ref");
        card.to_string()
    };
    let today = module(&alone().await).await.card_for(&[SITE], 3).await;
    let card = module(&desk).await.card_for(&[SITE], 3).await;
    assert_eq!(plain(card), plain(said_to_stay_here(&today)));
    // Another site isn't concerned.
    let other = module(&desk).await;
    let card = other.card_for(&["https://example.org"], 3).await;
    assert!(option(&card, ALWAYS).get("grant").is_some());

    desk.pass(20 * 60 * 1_000);
    let card = module(&desk).await.card_for(&[SITE], 3).await;
    assert!(option(&card, ALWAYS).get("grant").is_some());
}

#[tokio::test]
async fn an_answer_that_a_removal_has_overtaken_says_so() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    let answer = async |card: &Value| {
        let removal = removal_by_row(9, &row_key(FONSO, EXAMPLE), desk.clock_now());
        desk.deliver(&removal).await.unwrap();
        desk.signed(card, ALWAYS)
    };
    let reply = module.open_page(&desk, SITE, answer).await;
    assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
    assert_eq!(
        reply["detail"]["decision"], "removed_since_asked",
        "{reply}"
    );
    assert_eq!(
        reply["remedy"],
        "The person removed a permission for this site after this question was asked, so this answer doesn't count. Retry the action to ask again."
    );
    assert_eq!(module.navigations(), 0);
    assert!(desk.grants.shared_rows().is_empty());
    assert!(desk.rows_of_this_computer().is_empty());
    assert_eq!(module.history(), json!({"outcome": "not_applied"}));
    module.asks_again(SITE).await;
}

/// A program hears it as every other answer that allows nothing.
#[tokio::test]
async fn a_programs_suspended_call_ends_when_a_removal_has_overtaken_the_answer() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    module.consent.raises(CARD);
    let mut request = open_page(SITE);
    request["call_key"] = json!(PROGRAM_CALL);
    let held = decode(exchange(&module.planes, PROGRAM, 3, request).await);
    assert_held(&held, "consent");
    desk.pass(2);
    let removal = removal_by_row(9, &row_key(FONSO, EXAMPLE), desk.clock_now());
    desk.deliver(&removal).await.unwrap();
    let card = module.consent.cards().pop().unwrap();
    module.consent.feed(json!([desk.signed(&card, ALWAYS)]));
    let late = late_key(&module.planes, PROGRAM, PROGRAM_CALL).await;
    assert_eq!(late["entries"][0]["detail"]["consent"], "denied", "{late}");
    assert_eq!(module.navigations(), 0);
}

impl Desk {
    fn says_here(
        &self,
        holder: GrantHolder,
        target: BrowserTarget,
        subject: GrantSubject,
        offer: WebsiteAccessOffer,
    ) {
        let row = AgentGrant {
            id: String::new(),
            holder,
            subject,
            browser_target: Some(target),
            machine_uuid: "machine".into(),
            granted_at_ms: self.clock_now(),
            expires_at_ms: None,
            card_ref: Some("an older card".into()),
            max_level: offer.severity().tier,
            hazards: offer.hazards().to_vec(),
            team_id: None,
            designated_requirement: None,
        };
        self.grants.upsert(row, self.clock_now()).unwrap();
    }

    fn older_rows(&self) -> Vec<(String, GrantSubject, BrowserTarget)> {
        let rows = self.rows_of_this_computer().into_iter();
        rows.map(|row| {
            let agent = row.holder.agent_id().to_owned();
            (agent, row.subject, row.browser_target.unwrap())
        })
        .collect()
    }
}

#[tokio::test]
async fn a_signed_choice_takes_the_place_of_what_it_covers_on_this_computer() {
    use BrowserTarget::{AgentProfile, UserBrowser};
    let com = || domain("example.com");
    let kept = [
        (cedar(), AgentProfile, com()),
        (fonso(), UserBrowser, com()),
        (fonso(), AgentProfile, domain("example.org")),
        (
            fonso(),
            AgentProfile,
            GrantSubject::Origin("http://www.example.com".into()),
        ),
    ];
    let desk = Desk::ready().await;
    desk.says_here(fonso(), AgentProfile, com(), Browse);
    for (holder, target, subject) in kept.clone() {
        desk.says_here(holder, target, subject, Browse);
    }
    let module = module(&desk).await;
    let answer = async |card: &Value| desk.signed(card, ALWAYS);
    let reply = module.open_page(&desk, SITE, answer).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    let kept = kept.map(|(holder, target, subject)| (holder.agent_id().into(), subject, target));
    assert_eq!(desk.older_rows(), kept);
    assert_eq!(desk.local_rows().len(), kept.len());

    // So nothing is left once the person removes it everywhere.
    let removal = removal_by_row(9, &row_key(FONSO, EXAMPLE), desk.clock_now());
    desk.deliver(&removal).await.unwrap();
    module.asks_again(SITE).await;
}

#[tokio::test]
async fn an_older_permission_stays_beside_a_signed_one_that_doesnt_cover_it() {
    let desk = Desk::ready().await;
    let com = domain("example.com");
    desk.says_here(cedar(), BrowserTarget::AgentProfile, com.clone(), Full);
    let permission = permission(vec![site(CEDAR, EXAMPLE, "edit")], desk.clock_now());
    let taken = desk
        .grants
        .take_in_answer(
            &[enclosed(&permission)],
            Some(&choice(CEDAR, slice::from_ref(&com), Edit)),
            true,
        )
        .await;
    assert!(matches!(taken, Enclosed::InForce(_)), "{taken:?}");
    assert_eq!(desk.older_rows().len(), 1, "a higher level");

    // What was said here isn't deleted by an answer on another computer.
    let desk = Desk::ready().await;
    desk.says_here(cedar(), BrowserTarget::AgentProfile, com, Browse);
    desk.deliver(&permission).await.unwrap();
    assert_eq!(desk.grants.shared_rows().len(), 1);
    assert_eq!(desk.older_rows().len(), 1, "an answer elsewhere");
}

/// The signed permission is in force, whatever becomes of the older one.
#[tokio::test]
async fn the_signed_choice_counts_also_when_the_older_one_cant_be_removed() {
    let desk = Desk::ready().await;
    let com = domain("example.com");
    desk.says_here(fonso(), BrowserTarget::AgentProfile, com, Browse);
    let module = module(&desk).await;
    let mut undo: Option<Box<dyn FnOnce()>> = None;
    let answer = async |card: &Value| {
        undo = Some(Box::new(block(&desk.local_file())));
        desk.signed(card, ALWAYS)
    };
    let reply = module.open_page(&desk, SITE, answer).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(desk.grants.shared_rows().len(), 1);
    assert_eq!(desk.older_rows().len(), 1);
    undo.unwrap()();
}

#[tokio::test]
async fn only_always_for_all_public_sites_asks_for_the_check_by_itself() {
    let mut features = approvals();
    features.option_presence = true;
    for signed in [true, false] {
        features.option_grant = signed;
        let desk = Desk::ready().await;
        let module = module_with(&desk, ScriptedConsent::new(), features).await;
        let card = module.card_for(&[SITE], 3).await;
        for choice in card["options"].as_array().unwrap() {
            let public = choice["id"] == PUBLIC;
            let asks = choice.get("require_presence");
            assert_eq!(asks, public.then_some(&json!(true)), "{choice}");
            let lasting = public || choice["id"] == ALWAYS;
            assert_eq!(choice.get("grant").is_some(), signed && lasting);
        }
        // The card as a whole leaves it to the person's setting.
        assert_eq!(card["everyday"], true);
        assert!(card.get("require_presence").is_none());

        // The answer is read as on every other card.
        desk.pass(2);
        let answer = if signed {
            desk.signed(&card, PUBLIC)
        } else {
            desk.chosen(PUBLIC, None)
        };
        module.consent.feed(json!([answer]));
        module.opens_without_a_card("https://example.org").await;
    }
}

/// A person who allows all public sites on a card that was filed without the check isn't
/// asked for it. So a call that would ask for it needs a card of its own.
#[tokio::test]
async fn a_card_without_the_check_isnt_taken_for_one_with_it() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    module.card_for(&[SITE], 3).await;
    let subject = |id: &str| module.planes.consent.raised(id).unwrap().subject;
    let without = subject(CARD);
    let mut features = approvals();
    features.option_presence = true;
    module.consent.script.report_features(Some(features));
    // The next call reads the answers first, and there is none.
    module.consent.feed(json!([]));
    let card = module.card_for_as("with-the-check", &[SITE], 3).await;
    assert_eq!(option(&card, PUBLIC)["require_presence"], true);
    assert_eq!(module.consent.cards().len(), 2);
    assert_eq!(
        subject("with-the-check"),
        format!("{without}:public_always_presence=true")
    );
}
