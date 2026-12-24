use super::*;
use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::double::ScriptedCingulate;
use crate::cingulate_client::features::CingulateFeatures;
use crate::cingulate_client::live_call::LiveCall;
use crate::cingulate_client::route::{BoxFuture, CallError, CingulateOpener, CingulateRoute};
use crate::settings::ApprovalSettings;
use crate::website_access::WebsiteAccessMode::FullSite;
use std::sync::RwLock;

struct ChangeApprovalsOnOpen {
    service: Arc<ScriptedCingulate>,
    approvals: Arc<RwLock<ApprovalSettings>>,
}

impl CingulateOpener for ChangeApprovalsOnOpen {
    fn open<'a>(
        &'a self,
        live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async move {
            let route = self.service.open(live).await?;
            // Change all three settings during the session handshake, before
            // the caller can present the card. Detect a lock held by the call.
            *self
                .approvals
                .try_write()
                .expect("approval settings unlocked") = ApprovalSettings {
                website_access: FullSite,
                browser_all_sites: true,
                device_check: true,
                ..ApprovalSettings::default()
            };
            Ok(route)
        })
    }
}

async fn assert_full_offer_after_session_open(kind: CardKind, request: Value) {
    let (planes, consent, page, _) = fixture().await;
    assert_eq!(planes.approval_settings(), ApprovalSettings::default());
    consent.script.report_features(Some(CingulateFeatures {
        option_group: true,
        card_picks: true,
        ..Default::default()
    }));
    let opener = Arc::new(ChangeApprovalsOnOpen {
        service: consent.script.clone(),
        approvals: planes.approvals.clone(),
    });
    let planes = planes.with_cingulate(opener, Arc::new(consent.store()));
    let reply = decode(exchange(&planes, 9, 3, request).await);
    assert_held(&reply, "consent");
    let cards = consent.cards();
    assert_eq!(cards.len(), 1);
    assert_eq!(
        consent.script.opens(),
        1,
        "the website session changed settings"
    );
    let request = &cards[0];
    let hazards = json!([
        "credential_form_submit",
        "financial_form_submit",
        "unverified_form_contents"
    ]);
    assert_eq!(
        request["scope"],
        json!({"origins":["https://example.com"],"tier":4,"hazards":hazards})
    );
    let choices = [
        "allow_all_sites_30m",
        "allow_all_sites_always",
        "allow_30m",
        "allow_origin_always",
    ];
    assert_eq!(
        request["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|option| option["effect"] == "grant")
            .map(|option| option["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        choices
    );
    assert_eq!(request["require_presence"], true, "{request}");
    let card = planes.consent.raised("browser-card").unwrap();
    assert_eq!(card.kind, kind);
    assert_eq!(card.grant_ids, choices);
    let (_, frozen) = card.subject.split_once(":website_access_v1=").unwrap();
    let payload = frozen.strip_suffix(":require_presence=true").unwrap();
    // Independent digests, in order: public sites for 30 minutes, public
    // sites permanently, https://example.com only, and the example.com domain.
    let scopes = [
        "32796cdd47e743c481045e870fab1297e155977aa19fc2265f2c4df67bfb5453",
        "3b30946d42e5ee7ceb98eb83fb22cd40b32b280ecadab76cb468d3f0c351cb21",
        "398bfbd3721251bcbb98b58d39bf25c8382858add445bd4877b0ce5eb010e285",
        "c05776c4eb22b035a8c28ca0c7a6de71bc31f98c7be5af2bc669310f41d07dde",
    ];
    assert_eq!(
        serde_json::from_str::<Value>(payload).unwrap(),
        json!({"grant_ids":choices,"scopes":scopes,"site":{
            "severity":{"tier":4,"credential":true,"financial":true},"hazards":hazards
        }})
    );
    assert_eq!(page.navigations.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn asked_ahead_uses_one_approval_snapshot_after_session_open() {
    assert_full_offer_after_session_open(
        CardKind::WebsiteAccessInAdvance,
        grant_request(Some("approval-snapshot")),
    )
    .await;
}

#[tokio::test]
async fn in_call_uses_one_approval_snapshot_after_session_open() {
    assert_full_offer_after_session_open(CardKind::WebsiteAccessInCall, navigate_request()).await;
}

#[tokio::test]
async fn website_cards_leave_the_device_check_to_approvals_when_it_decides() {
    async fn filed(request: Value, approvals_decides: bool, setting: bool) -> (Value, String) {
        let (planes, consent, _, _) = fixture().await;
        planes.approvals.write().unwrap().device_check = setting;
        consent.script.report_features(Some(CingulateFeatures {
            option_group: true,
            card_picks: true,
            card_check_setting: approvals_decides,
            ..Default::default()
        }));
        let reply = decode(exchange(&planes, 9, 3, request).await);
        assert_held(&reply, "consent");
        let [card] = consent.cards().try_into().unwrap();
        (card, planes.consent.raised("browser-card").unwrap().subject)
    }
    for request in [grant_request(Some("everyday-card")), navigate_request()] {
        let (plain, subject) = filed(request.clone(), false, false).await;
        assert!(plain.get("everyday").is_none(), "{plain}");
        assert!(plain.get("require_presence").is_none(), "{plain}");
        assert!(!subject.ends_with(":require_presence=true"));
        for (approvals_decides, setting, member) in [
            (false, true, "require_presence"),
            (true, false, "everyday"),
            (true, true, "everyday"),
        ] {
            let mut expected = plain.clone();
            expected[member] = json!(true);
            let (card, subject) = filed(request.clone(), approvals_decides, setting).await;
            assert_eq!(card, expected);
            assert_eq!(
                subject.ends_with(":require_presence=true"),
                !approvals_decides
            );
        }
    }
}
