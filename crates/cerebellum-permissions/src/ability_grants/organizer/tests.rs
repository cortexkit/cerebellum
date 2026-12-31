use std::sync::Arc;

use cerebellum_ability::changes::{decode, target::*, Ability, Operation};
use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::time::{Duration, Instant};

use super::{fixture, *};
use crate::cingulate_client::{
    desk::{test_support::live_call, ConsentDesk},
    double::{Reply, ScriptedCingulate},
    features::CingulateFeatures,
    preview_card::{self, Filing},
    wire::{CONSENT_AWAIT, CONSENT_REQUEST, CONSENT_WITHDRAW},
};

const AGENT: &str = "agent-alf";
const COMPUTER: &str = "test-computer";
const ABILITY: &str = "@cortexkit/ability-reminders";
const OPERATION: &str = "reminders.complete";
const PLACE: &str = "home";

struct Rig {
    _home: ScratchDir,
    changes: fixture::Store,
    grants: AbilityGrants,
    row: GrantRow,
}

impl Rig {
    fn new() -> Self {
        let home = ScratchDir::new("organizer-standing-proof");
        let changes = fixture::Store::open(&home);
        let grants = AbilityGrants::at_data_home(&home, Some(COMPUTER.into()));
        let row: GrantRow = serde_json::from_value(json!({
            "agent_id": AGENT, "ability": ABILITY,
            "reach": {"apps": [], "sites": [], "stores": ["reminders"]},
            "picks": {"apps": [], "sites": [], "stores": {"reminders": [PLACE, "other"]}},
            "reach_digest": "sha256:test-reach", "acts_allowed": false,
            "granted_at_ms": 20, "machine_uuid": COMPUTER,
        }))
        .unwrap();
        let stamp = grants.snapshot(AGENT, ABILITY).unwrap().stamp;
        assert!(matches!(
            grants
                .commit_settings_grant(row.clone(), stamp, || true)
                .unwrap(),
            super::super::GrantCommit::Saved(_)
        ));
        changes.enable_grants(&[&row], 20).unwrap();
        Self {
            _home: home,
            grants: changes.bind(grants),
            changes,
            row,
        }
    }

    fn offer(&self) -> (ChangePermission, ChangeOffer, RuleKey) {
        let permission = self
            .grants
            .begin_change(AGENT, ABILITY, &self.row.reach, false, || true)
            .unwrap();
        let generation = permission.generation();
        let caller = Caller {
            computer: COMPUTER.into(),
            fonso: AGENT.into(),
        };
        let item = || ReadItem {
            place: PLACE.into(),
            item: "item".into(),
            revision: "1".into(),
        };
        self.grants.record_reads(
            permission.read_scope(),
            AGENT,
            ABILITY,
            vec![(item(), true)],
            || true,
        );
        let read = self
            .grants
            .authorized_read(&permission, item(), || true)
            .unwrap();
        assert!(read.is_some());
        let facts = TargetFacts {
            caller: caller.clone(),
            current_generation: Some(generation),
            grant: Some(WriteGrant {
                caller,
                ability: Ability::Reminders,
                generation,
                enabled: KnownBool::Yes,
                write_opt_in: KnownBool::Yes,
                access: Access::Write,
                picked_places: Some([PLACE.into(), "other".into()].into()),
            }),
            store: TargetStore::Readable(vec![PlaceFact {
                id: PLACE.into(),
                resolution: PlaceResolution::Unique(ResolvedPlace {
                    source: "account".into(),
                    kind: ResolvedPlaceKind::List,
                    access: Access::Write,
                    sharing: Sharing::Unknown,
                }),
            }]),
            subject: Subject::Existing {
                read,
                fresh: Some(Box::new(FreshTarget {
                    place: PLACE.into(),
                    item: "item".into(),
                    revision: "1".into(),
                    complete: KnownBool::Yes,
                    details: TargetDetails::Reminders(ReminderFacts {
                        recurring: KnownBool::No,
                        due: DueKind::Instant,
                    }),
                })),
            },
        };
        let change = decode(
            ABILITY,
            OPERATION,
            br#"{"list":"home","id":"item","revision":"1"}"#,
        )
        .unwrap();
        let attempt = approval::Attempt {
            invocation_id: "call".into(),
            attempt_id: "attempt".into(),
            deadline: 100,
        };
        let (decision, offer) = self
            .grants
            .decide_change(&permission, change, &facts, attempt, || true)
            .unwrap();
        let key = decision.standing_offer_key().unwrap().clone();
        (permission, offer.unwrap(), key)
    }

    fn end(&self, permission: ChangePermission, end: HandoffEnd) {
        let agents = AgentGrants::in_memory(None);
        let handoff = self
            .grants
            .hand_over(permission, false, &agents, || true, || Ok::<_, ()>(()))
            .ok()
            .unwrap();
        handoff.ended(end);
    }

    fn save(&self, answer: StandingAnswer, key: &RuleKey) -> StandingSave {
        self.grants.save_standing_approval(
            answer,
            key,
            SaveExpectation::Absent,
            ("Home".into(), "Account".into()),
            || true,
            || {},
        )
    }
}

async fn answer(
    offer: Option<ChangeOffer>,
    once_only: bool,
    edit: impl FnOnce(&mut Value),
) -> Result<Option<StandingAnswer>, &'static str> {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../cerebellum/tests/vectors/ability-changes-v1/change-cards.json"
    ))
    .unwrap();
    let mut card = vectors[0]["request"]["params"].clone();
    if once_only {
        card["options"]
            .as_array_mut()
            .unwrap()
            .retain(|o| o["id"] != "always");
    }
    let preview = &card["transient_preview"];
    let shown = json!({"label": preview["label"], "text": preview["text"]});
    let mut record = json!({
        "elicitation_id": "el_1", "state": "answered", "answered_choice_id": "always",
        "requester_ref": card["requester_ref"], "presence": "verified",
        "preview_digest": format!("{:x}", Sha256::digest(shown.to_string())),
    });
    edit(&mut record);

    let service = ScriptedCingulate::new();
    service.report_features(Some(CingulateFeatures {
        transient_preview_once: true,
        option_presence: true,
        ..Default::default()
    }));
    service
        .then(
            CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id": "el_1"})),
        )
        .then(CONSENT_AWAIT, Reply::Result(record))
        .then(CONSENT_WITHDRAW, Reply::Result(json!({})));
    let desk = ConsentDesk::new(Arc::new(service));
    let (live, _hold) = live_call("organizer-approval");
    let route = preview_card::open(&desk, &live).await?;
    let (decision, _) = preview_card::file(
        route,
        Filing {
            params: card,
            words: None,
        },
        Instant::now() + Duration::from_secs(10),
        offer,
    )?;
    decision
        .await
        .unwrap()
        .map(preview_card::Answer::into_standing)
}

#[tokio::test]
async fn the_recorded_card_only_proves_the_filed_present_and_unchanged_choice() {
    for bad in [
        "no presence",
        "unverified",
        "different card",
        "different requester",
        "different digest",
        "only once",
        "unoffered always",
    ] {
        let rig = Rig::new();
        let (_, offer, _) = rig.offer();
        let result = answer(
            (bad != "only once" && bad != "unoffered always").then_some(offer),
            bad == "only once",
            |record| match bad {
                "no presence" => {
                    record.as_object_mut().unwrap().remove("presence");
                }
                "unverified" => record["presence"] = json!("unverified"),
                "different card" => record["elicitation_id"] = json!("el_2"),
                "different requester" => record["requester_ref"] = json!("not-this-card"),
                "different digest" => record["preview_digest"] = json!("not-the-filed-text"),
                _ => {}
            },
        )
        .await;
        assert!(
            matches!(result, Err("consent_unavailable")),
            "accepted {bad}"
        );
        assert!(rig.changes.rules().is_empty());
    }
}

#[tokio::test]
async fn a_verified_answer_saves_only_after_done_for_this_key_and_generation() {
    for case in [
        "done",
        "refused",
        "uncertain",
        "grant removed",
        "off and on",
        "other place",
        "other operation",
    ] {
        let rig = Rig::new();
        let (permission, offer, key) = rig.offer();
        let answer = answer(Some(offer), false, |_| {}).await.unwrap().unwrap();
        rig.end(
            permission,
            match case {
                "refused" => HandoffEnd::Refused,
                "uncertain" => HandoffEnd::Uncertain,
                _ => HandoffEnd::Done,
            },
        );
        if case == "grant removed" {
            rig.grants.revoke(AGENT, ABILITY).unwrap();
        }
        if case == "off and on" {
            rig.changes
                .replace_grants(&[(AGENT, fixture::StoredAbility::Reminders)])
                .unwrap();
            rig.changes.enable_grants(&[&rig.row], 30).unwrap();
        }
        let key = match case {
            "other place" | "other operation" => {
                let place = if case == "other place" {
                    "other"
                } else {
                    PLACE
                };
                let op = if case == "other operation" {
                    Operation::RemindersReopen
                } else {
                    Operation::RemindersComplete
                };
                RuleKey::new(
                    key.caller().clone(),
                    Ability::Reminders,
                    op,
                    place.into(),
                    key.generation(),
                    [(place.into(), Sharing::Unknown)].into(),
                )
            }
            _ => key,
        };
        let expected = if case == "done" {
            StandingSave::Saved
        } else {
            StandingSave::NotSaved
        };
        assert_eq!(rig.save(answer, &key), expected, "{case}");
        assert_eq!(
            rig.changes.rules().len(),
            usize::from(case == "done"),
            "{case}"
        );
    }
}
