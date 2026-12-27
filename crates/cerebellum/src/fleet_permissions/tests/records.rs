//! What a record allows, and which records are refused.

use std::collections::BTreeSet;

use super::*;
use crate::agent_grants::{AgentGrant, BrowserTarget, GrantSubject};
use crate::authorization::{
    with_standing_caller, Action as BrowserAction, AuthorizationError, AuthorizationRequest,
    GrantStore, HazardClass, Severity, StandingCaller, COMPOSE, MUTATE_DURABLE,
};
use crate::website_access::WebsiteAccessOffer;

const LEVELS: [(&str, WebsiteAccessOffer); 3] = [
    ("browse", WebsiteAccessOffer::Browse),
    ("edit", WebsiteAccessOffer::Edit),
    ("full", WebsiteAccessOffer::Full),
];

/// Every kind of demand that the browser makes, on sites inside and outside each
/// permission.
fn demands() -> Vec<GrantDemand> {
    let mut hazards = vec![BTreeSet::new(), BTreeSet::from(HazardClass::ALL)];
    hazards.extend(HazardClass::ALL.map(|hazard| BTreeSet::from([hazard])));
    let mut demands = Vec::new();
    for target in [BrowserTarget::AgentProfile, BrowserTarget::UserBrowser] {
        for origin in [
            "https://example.com",
            "https://www.example.com",
            "https://deep.www.example.com",
            "https://notexample.com",
            "https://example.com.evil.net",
            "http://www.example.com",
            "https://www.example.com:8443",
            "https://example.org",
            "https://localhost",
            "http://192.168.1.10",
            "https://intranet.local",
        ] {
            for tier in 1..=5 {
                for (credential, financial) in
                    [(false, false), (true, false), (false, true), (true, true)]
                {
                    for hazards in &hazards {
                        demands.push(GrantDemand::Browser {
                            target,
                            origin: origin.into(),
                            severity: Severity::new(tier, credential, financial),
                            hazards: hazards.clone(),
                        });
                    }
                }
            }
        }
    }
    demands.push(GrantDemand::Takeover);
    demands
}

#[tokio::test]
async fn a_record_allows_exactly_what_the_same_answer_on_this_computer_allows() {
    let mut allowed = 0;
    for (key, subject) in [
        (
            "domain:example.com",
            GrantSubject::Domain("example.com".into()),
        ),
        (
            "site:https://www.example.com",
            GrantSubject::Origin("https://www.example.com".into()),
        ),
        (
            "site:http://www.example.com",
            GrantSubject::Origin("http://www.example.com".into()),
        ),
        ("public", GrantSubject::AllSites),
    ] {
        for (level, offer) in LEVELS {
            if key == "public" && level == "full" {
                continue;
            }
            let shared = Desk::ready().await;
            shared
                .deliver(&Permission::new(1, vec![site(CEDAR, key, level)]).sign())
                .await
                .unwrap();
            assert_eq!(shared.grants.shared_rows().len(), 1, "{key} {level}");
            let local = Desk::new();
            local
                .grants
                .upsert(
                    AgentGrant {
                        id: String::new(),
                        holder: cedar(),
                        subject: subject.clone(),
                        browser_target: Some(BrowserTarget::AgentProfile),
                        machine_uuid: "machine".into(),
                        granted_at_ms: NOW,
                        expires_at_ms: None,
                        card_ref: Some("card".into()),
                        max_level: offer.severity().tier,
                        hazards: offer.hazards().to_vec(),
                        team_id: None,
                        designated_requirement: None,
                    },
                    NOW,
                )
                .unwrap();
            let worker = GrantHolder::Worker {
                agent_id: CEDAR.into(),
                scope_ref: "worker".into(),
            };
            let other = GrantHolder::Head {
                agent_id: "agent-marble".into(),
            };
            for holder in [cedar(), worker, other] {
                for demand in demands() {
                    let by_record = shared.grants.authorize(&holder, demand.clone()).is_some();
                    let by_answer = local.grants.authorize(&holder, demand.clone()).is_some();
                    let GrantDemand::Browser {
                        origin,
                        severity,
                        hazards,
                        ..
                    } = &demand
                    else {
                        assert!(!by_record && !by_answer);
                        continue;
                    };
                    assert_eq!(
                        by_record, by_answer,
                        "{key} {level}: {holder:?} {origin} {severity:?} {hazards:?}"
                    );
                    allowed += usize::from(by_record);
                }
            }
        }
    }
    assert!(
        allowed > 100,
        "the table must also hold allowed demands: {allowed}"
    );
}

#[tokio::test]
async fn a_public_name_that_leads_to_a_private_address_is_not_covered_by_a_record() {
    use crate::classification::{
        classify_click, ElementClassificationInput, NodeIdentityInput, NonTypeClassificationInput,
        TargetKind,
    };
    const ORIGIN: &str = "https://www.example.com";
    for key in [
        "domain:example.com",
        "site:https://www.example.com",
        "public",
    ] {
        let desk = Desk::ready().await;
        desk.deliver(&Permission::new(1, vec![site(CEDAR, key, "edit")]).sign())
            .await
            .unwrap();
        let store = GrantStore::default().with_agent_grants(desk.grants.clone());
        let classification = classify_click(&NonTypeClassificationInput::new(
            1,
            ElementClassificationInput::new(
                NodeIdentityInput::new("target", "frame", 1),
                TargetKind::Other,
            ),
            ORIGIN,
        ))
        .unwrap();
        let click = || {
            AuthorizationRequest::click(
                "conversation",
                BrowserAction::Click.floor(),
                "invocation",
                CEDAR,
                &classification,
            )
        };
        with_standing_caller(Some(StandingCaller { holder: cedar() }), async {
            let public = store.authorize_document(click(), ORIGIN, true).unwrap();
            assert!(store.commit(&public).is_ok(), "{key}");
            assert!(
                matches!(
                    store.authorize_document(click(), ORIGIN, false),
                    Err(AuthorizationError::NoGrantForAction { .. })
                ),
                "{key}"
            );
            // The person's answer on this computer means exactly this machine.
            let local = AgentGrant {
                id: String::new(),
                holder: cedar(),
                subject: GrantSubject::Origin(ORIGIN.into()),
                browser_target: Some(BrowserTarget::AgentProfile),
                machine_uuid: "machine".into(),
                granted_at_ms: NOW,
                expires_at_ms: None,
                card_ref: Some("card".into()),
                max_level: COMPOSE,
                hazards: Vec::new(),
                team_id: None,
                designated_requirement: None,
            };
            desk.grants.upsert(local, NOW).unwrap();
            assert!(store.authorize_document(click(), ORIGIN, false).is_ok());
        })
        .await;
    }
}

#[tokio::test]
async fn a_record_that_means_nothing_here_is_refused_and_the_refusal_is_reported() {
    let row = || site(CEDAR, EXAMPLE, "browse");
    let with = |change: fn(&mut RowInput)| {
        let mut row = row();
        change(&mut row);
        Permission::new(1, vec![row])
    };
    let mut expiring = Permission::new(1, vec![row()]);
    expiring.expires_at_ms = Some((NOW + DAY) as i64);
    let mut keeping = Permission::new(1, vec![row()]);
    keeping.decision = Decision::KeepExisting;
    let seventeen = (0..17)
        .map(|n| site(CEDAR, &format!("site:https://s{n}.example.com"), "browse"))
        .collect();
    let sites = |key: &str| Permission::new(1, vec![site(CEDAR, key, "browse")]);
    for (case, permission, reason) in [
        (
            "unknown digest",
            with(|row| row.actions[0].definition_digest = "ab".repeat(32)),
            "action_unknown",
        ),
        (
            "unknown level",
            with(|row| row.actions[0].id = "admin".into()),
            "action_unknown",
        ),
        (
            "other words",
            with(|row| row.actions[0].label = "Look around".into()),
            "action_unknown",
        ),
        (
            "other effect",
            with(|row| row.actions[0].effect = cingulate_grant::Effect::Send),
            "action_unknown",
        ),
        (
            "a home network",
            sites("site:https://printer.local"),
            "site_not_public",
        ),
        (
            "an unusual port",
            sites("site:https://www.example.com:8443"),
            "site_not_public",
        ),
        ("a public suffix", sites("domain:co.uk"), "site_not_public"),
        (
            "not the registrable domain",
            sites("domain:www.example.com"),
            "site_not_public",
        ),
        (
            "a project",
            with(|row| {
                row.holder = Holder::Project {
                    project_root: "/work".into(),
                }
            }),
            "holder_unsupported",
        ),
        (
            "another ability",
            with(|row| row.subject.id = "notes".into()),
            "subject_unsupported",
        ),
        (
            "no website",
            with(|row| row.resource = None),
            "subject_unsupported",
        ),
        (
            "an email",
            with(|row| {
                let resource = row.resource.as_mut().unwrap();
                resource.kind = ResourceKind::Email;
                resource.label = "anyone at example.com".into();
            }),
            "subject_unsupported",
        ),
        (
            "two levels in one row",
            with(|row| row.actions.push(action("edit"))),
            "terms_unsupported",
        ),
        ("an end date", expiring, "terms_unsupported"),
        ("another decision", keeping, "terms_unsupported"),
        (
            "seventeen sites",
            Permission::new(1, seventeen),
            "terms_unsupported",
        ),
        (
            "two Fonsos",
            Permission::new(1, vec![row(), site("agent-marble", EXAMPLE, "browse")]),
            "terms_unsupported",
        ),
        (
            "two levels",
            Permission::new(1, vec![row(), site(CEDAR, "domain:example.org", "edit")]),
            "terms_unsupported",
        ),
        (
            "full access everywhere",
            Permission::new(1, vec![site(CEDAR, "public", "full")]),
            "terms_unsupported",
        ),
        (
            "a deleted Fonso",
            Permission::new(1, vec![site("agent-gone", EXAMPLE, "browse")]),
            "agent_deleted",
        ),
    ] {
        let desk = Desk::ready().await;
        desk.ended.insert("agent-gone");
        desk.deliver(&permission.sign()).await.unwrap();
        assert!(desk.grants.shared_rows().is_empty(), "{case}");
        assert!(!desk.allows("https://www.example.com", COMPOSE), "{case}");
        assert_eq!(
            desk.answer(1),
            Some(("refused".into(), Some(reason.into()))),
            "{case}"
        );
        desk.outbox(false).await;
        let reported = desk.devices.calls_of(carrier::REPORT);
        assert_eq!(reported.len(), 1, "{case}");
        assert_eq!(reported[0]["state"], "refused", "{case}");
        assert_eq!(reported[0]["reason"], reason, "{case}");
        assert_eq!(reported[0]["record_id"], id(1), "{case}");
    }
}

#[tokio::test]
async fn two_permissions_for_one_site_both_stand_and_one_removal_leaves_the_other() {
    let desk = Desk::ready().await;
    for (number, level) in [(1, "browse"), (2, "edit")] {
        desk.deliver(&Permission::new(number, vec![site(CEDAR, EXAMPLE, level)]).sign())
            .await
            .unwrap();
    }
    assert_eq!(desk.grants.shared_rows().len(), 2);
    assert!(desk.allows("https://example.com", 3));
    desk.deliver(&removal(20, 2)).await.unwrap();
    assert!(desk.allows("https://example.com", COMPOSE));
    assert!(!desk.allows("https://example.com", 3));
    desk.deliver(&removal(21, 1)).await.unwrap();
    assert!(!desk.allows("https://example.com", COMPOSE));
}

#[tokio::test]
async fn one_answer_for_several_sites_gives_a_row_for_each() {
    let desk = Desk::ready().await;
    let sites = vec![
        site(CEDAR, "site:http://www.example.net", "full"),
        site(CEDAR, "domain:example.org", "full"),
        site(CEDAR, EXAMPLE, "full"),
    ];
    desk.deliver(&Permission::new(1, sites).sign())
        .await
        .unwrap();
    let mut ids: Vec<_> = desk
        .grants
        .shared_rows()
        .iter()
        .map(|row| row.id().to_owned())
        .collect();
    ids.sort();
    assert_eq!(ids, [0, 1, 2].map(|n| format!("fleet:{}:{n}", id(1))));
    for origin in [
        "https://example.com",
        "https://example.org",
        "http://www.example.net",
    ] {
        assert!(desk.allows(origin, MUTATE_DURABLE), "{origin}");
    }
}

/// If this fails, a level now allows something else than the records say that the
/// person signed. Add a new definition with a new digest, and keep the old one
/// with its severity and hazards written out.
#[test]
fn each_digest_says_what_the_code_allows() {
    let digests: Vec<_> = DEFINITIONS
        .iter()
        .map(|definition| (definition.id, definition.computed_digest()))
        .collect();
    assert_eq!(
        digests,
        DEFINITIONS
            .iter()
            .map(|definition| (definition.id, definition.digest.to_owned()))
            .collect::<Vec<_>>()
    );
    let distinct: BTreeSet<_> = DEFINITIONS.iter().map(|one| one.digest).collect();
    assert_eq!(distinct.len(), DEFINITIONS.len());
}

/// If this fails, today's card explains a level in other words than the records.
/// Decide whether the level means something new. If it does, it needs a new
/// definition; if not, only this comparison changes, and never a digest.
#[test]
fn todays_card_shows_the_words_of_the_newest_definitions() {
    for (level, offer) in LEVELS {
        let definition = DEFINITIONS
            .iter()
            .rev()
            .find(|definition| definition.id == level)
            .unwrap();
        let (_, facts) = crate::website_grants::website_offer::website_access_copy(
            crate::consent_card::words::WhichBrowser::Own,
            offer,
            None,
            false,
        );
        let shown = serde_json::to_value(&facts[0]).unwrap();
        assert_eq!(
            shown,
            json!({
                "label": format!("{} on the sites named on this card", definition.name),
                "value": definition.text,
            })
        );
        // The person signs only the label. For full access the card's first sentence
        // leaves out signing in and paying, which its second one says.
        let sentence = definition.text.split_inclusive('.').next().unwrap();
        let label = match level {
            "full" => "Read, click, fill in forms, sign in, pay and make lasting changes",
            _ => sentence.strip_suffix('.').unwrap(),
        };
        assert_eq!(definition.label, label);
        assert_eq!(definition.severity, offer.severity());
        assert_eq!(definition.hazards, offer.hazards());
    }
}

/// A record with full access on all public sites is refused, and rightly so only
/// as long as no card on this computer offers the same.
#[test]
fn no_card_here_offers_full_access_on_all_public_sites() {
    use crate::website_access::all_public_offer;
    use crate::website_grants::BrowserGrantChoice;
    for (_, site) in LEVELS {
        let public = all_public_offer(
            site.severity(),
            &site.hazards().iter().copied().collect(),
            &[
                BrowserGrantChoice::OriginAlways.option_id(),
                BrowserGrantChoice::AllSitesAlways.option_id(),
            ],
        )
        .unwrap();
        assert!(public.is_some_and(|public| public != WebsiteAccessOffer::Full));
    }
}
