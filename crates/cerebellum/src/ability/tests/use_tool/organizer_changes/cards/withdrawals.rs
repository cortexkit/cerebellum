//! What Settings and Permissions do to whole changes: both sides run through
//! their requests, with the real steps in between. The scripted helper stands
//! for the one that opens the stores.

use std::{collections::BTreeMap, time::Duration};

use subc_protocol::peer::OperatorApp;
use tokio::{join, sync::Notify, time::Instant};

use super::{
    sent::{ready, ready_with, SOURCE},
    *,
};
use crate::{
    ability_changes::store::withdrawals::unconfirmed_withdrawal,
    organizer_wording::{ALL_CHANGES_NOW_OFF, ALL_CHANGES_NOW_OFF_BUT_ONE, SAVE_UNCONFIRMED},
    test_support::HANG_GUARD,
};

pub(super) const SETTINGS: u16 = 61;
const PERMISSIONS: u16 = 62;
const PLACES: [&str; 2] = ["home", "work"];

impl Rig {
    /// Send a request of the app on this channel. The person confirms it if
    /// they are asked, which has to match `asks`.
    pub(super) async fn operate(
        &self,
        channel: u16,
        method: &str,
        params: Value,
        asks: bool,
    ) -> Value {
        let mut facts = facts("cingulate");
        if channel == SETTINGS {
            facts.principal = Some(Principal::Direct);
            facts.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
        }
        self.planes.routes.insert(channel, 1, facts);

        let frame = |ty, channel, epoch, corr, body: Value| {
            let body = serde_json::to_vec(&body).unwrap();
            Frame::build(ty, crate::control_flags(), channel, epoch, corr, body).unwrap()
        };
        let body = json!({"method": method, "params": params});
        let (writer, mut outgoing) = mpsc::channel(8);
        let request = frame(FrameType::Request, channel, 1, 9, body);
        crate::handle_frame(request, &writer, &self.planes)
            .await
            .unwrap();
        let mut asked = false;
        loop {
            let sent = tokio::time::timeout(HANG_GUARD, outgoing.recv()).await;
            let sent = sent.unwrap().unwrap();
            let body: Value = serde_json::from_slice(&sent.body).unwrap();
            if sent.header.channel != 0 {
                assert_eq!(sent.header.ty, FrameType::Response, "{body}");
                assert_eq!(asked, asks, "{body}");
                return body;
            }
            assert_eq!(body["op"], "operator.confirm", "{body}");
            asked = true;
            let confirmed = json!({"op": "operator.confirm", "outcome": "confirmed"});
            let confirmed = frame(FrameType::Response, 0, 0, sent.header.corr, confirmed);
            assert!(crate::deliver_control_reply(&confirmed, &self.planes));
        }
    }

    pub(super) async fn until(&self, holds: impl Fn(&Self) -> bool) {
        let held = async {
            while !holds(self) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::time::timeout(HANG_GUARD, held).await.unwrap();
    }

    /// The saved row for the reminders and whether the Fonso may change them.
    pub(super) fn access(&self) -> Option<(GrantRow, bool)> {
        let changes = self.changes().load(|| true).unwrap();
        let row = self.store().snapshot(AGENT, REMINDERS).unwrap().row?;
        let on = matches!(changes.live_opt_in(&row), Ok(Some(_)));
        Some((row, on))
    }

    fn changes_are_on(&self) -> bool {
        self.access().is_some_and(|(_, on)| on)
    }

    fn picked(&self) -> Vec<String> {
        self.access().map_or_else(Vec::new, |(row, _)| {
            row.picks.stores[Token::Reminders.as_str()].clone()
        })
    }

    fn module_file(&self, name: &str) -> std::path::PathBuf {
        cerebellum_core::format_floor::module_directory(&self.home).join(name)
    }

    fn changes_file(&self) -> std::path::PathBuf {
        self.module_file("ability-changes/ability-changes.json")
    }

    /// Stop the helper when the next `apply` has arrived.
    fn hold_apply(&self) -> HeldApply {
        let (arrives, arrived) = oneshot::channel();
        let (release, released) = oneshot::channel();
        *self.helper.hold_apply.lock().unwrap() = Some((arrives, released));
        HeldApply { arrived, release }
    }

    fn queued(&self) -> usize {
        let turns = self.planes.management.abilities.change_turns();
        turns.unwrap().queued_for_test()
    }

    /// Complete the reminder. The person approves it unless a rule does.
    async fn complete_with(&self, by_rule: bool) -> Value {
        if by_rule {
            self.complete("1").await
        } else {
            self.complete_answered("1", "once").await.1
        }
    }
}

struct HeldApply {
    arrived: oneshot::Receiver<()>,
    release: oneshot::Sender<()>,
}

/// The page for Reminders in Settings, after it was opened once.
struct Page {
    reach_digest: Value,
    /// The option ids of the lists.
    options: BTreeMap<String, Value>,
}

impl Page {
    async fn open(rig: &Rig) -> Self {
        let lists = PLACES.map(|id| json!({"id": id, "label": id}));
        let mut places = rig.helper.places.lock().unwrap();
        places.insert("list".into(), json!(lists));
        drop(places);
        let params = json!({"agent_id": AGENT, "ability": REMINDERS});
        let method = "ability_access.choices";
        let offer = rig.operate(SETTINGS, method, params, false).await;
        let offer = &offer["result"];
        let options = offer["sections"][0]["options"].as_array().unwrap();
        Self {
            reach_digest: offer["reach_digest"].clone(),
            options: options
                .iter()
                .map(|option| {
                    let label = option["label"].as_str().unwrap();
                    (label.to_owned(), option["id"].clone())
                })
                .collect(),
        }
    }

    async fn save(&self, rig: &Rig, places: &[&str], changes: bool, asks: bool) -> Value {
        let picks: Vec<_> = places.iter().map(|place| &self.options[*place]).collect();
        let params = json!({"agent_id": AGENT, "ability": REMINDERS, "changes": changes,
            "reach_digest": self.reach_digest, "picks": {"list": picks}});
        rig.operate(SETTINGS, "ability_access.grant", params, asks)
            .await
    }

    async fn turn_off(&self, rig: &Rig) -> Value {
        self.save(rig, &PLACES, false, false).await
    }

    /// Give back everything that a withdrawal took, except standing approvals.
    async fn turn_on_again(&self, rig: &Rig, asks: bool) {
        assert_eq!(self.save(rig, &PLACES, true, asks).await, saved(true));
        assert!(rig.changes_are_on());
        assert_eq!(rig.picked(), PLACES);
    }
}

fn saved(changes: bool) -> Value {
    json!({"result": {"state": "granted", "changes": changes}})
}

/// What a person can do that ends a permission for the list "home", or
/// replaces the one that a change in it started under.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    ChangesOff,
    PlaceUnpicked,
    /// Changes stay on, and the place of the change stays picked.
    OtherPlaceUnpicked,
    GrantRemoved,
    /// Only for a change under that rule.
    RuleRemoved,
    /// Permissions can't remove one rule alone from a store it can't read.
    StoreEmptied,
}

use Way::*;

const WAYS: [Way; 6] = [
    ChangesOff,
    PlaceUnpicked,
    OtherPlaceUnpicked,
    GrantRemoved,
    RuleRemoved,
    StoreEmptied,
];

impl Way {
    /// Do it with the same requests as the apps. None of them asks the person.
    async fn withdraw(self, rig: &Rig, page: &Page, rule: Option<&Rule>) -> Value {
        match self {
            ChangesOff => page.turn_off(rig).await,
            PlaceUnpicked => page.save(rig, &["work"], true, false).await,
            OtherPlaceUnpicked => page.save(rig, &["home"], true, false).await,
            GrantRemoved => {
                let params = json!({"agent_id": AGENT, "ability": REMINDERS});
                rig.operate(SETTINGS, "ability_access.revoke", params, false)
                    .await
            }
            RuleRemoved | StoreEmptied => {
                if self == StoreEmptied {
                    std::fs::write(rig.changes_file(), b"unreadable").unwrap();
                }
                let id = rule.map_or("change-rule-of-an-earlier-list", |rule| &rule.id);
                rig.operate(PERMISSIONS, "permissions.revoke", json!({"id": id}), false)
                    .await
            }
        }
    }

    /// Whether the withdrawal is saved, even if its reply is still waiting.
    fn is_saved(self, rig: &Rig) -> bool {
        match self {
            ChangesOff => !rig.changes_are_on(),
            PlaceUnpicked => rig.picked() == ["work"],
            OtherPlaceUnpicked => rig.picked() == ["home"],
            GrantRemoved => rig.access().is_none(),
            RuleRemoved => rig.rules().is_empty(),
            StoreEmptied => {
                let changes = rig.changes().load(|| true).unwrap();
                let image = changes.image();
                image.is_some_and(|image| image.opt_ins.is_empty())
            }
        }
    }

    fn confirmed(self) -> Value {
        match self {
            ChangesOff => saved(false),
            PlaceUnpicked | OtherPlaceUnpicked => saved(true),
            GrantRemoved => json!({"result": {"state": "none"}}),
            RuleRemoved => json!({"outcome": "revoked"}),
            StoreEmptied => json!({"outcome": "revoked", "message": ALL_CHANGES_NOW_OFF}),
        }
    }

    fn unconfirmed(self) -> Value {
        let mut reply = unconfirmed_withdrawal();
        if self == StoreEmptied {
            reply["message"] = json!(ALL_CHANGES_NOW_OFF_BUT_ONE);
        }
        reply
    }

    /// Give the same permission again at once.
    async fn undo(self, rig: &Rig, page: &Page) {
        if self == RuleRemoved {
            rig.save_complete_rule();
        } else {
            page.turn_on_again(rig, true).await;
        }
    }
}

/// Everything a withdrawal can cover: a change under the rule, and one that the
/// person approved, which the removal of a rule leaves alone.
fn covered() -> impl Iterator<Item = (Way, bool)> {
    WAYS.into_iter()
        .flat_map(|way| [(way, true), (way, false)])
        .filter(|&(way, by_rule)| by_rule || way != RuleRemoved)
}

#[tokio::test]
async fn a_withdrawal_ends_an_open_card_even_after_an_immediate_re_enable() {
    for way in WAYS.into_iter().filter(|way| *way != RuleRemoved) {
        let rig = ready().await;
        let page = Page::open(&rig).await;
        let (open, answer) = next_card(&rig);
        rig.expect_withdrawal();
        let withdraw = async {
            open.await.unwrap();
            assert_eq!(way.withdraw(&rig, &page, None).await, way.confirmed());
            way.undo(&rig, &page).await;
        };
        let (reply, ()) = join!(rig.complete("1"), withdraw);
        assert_eq!(reply["outcome"], "withdrawn", "{way:?}: {reply}");

        // An answer that arrives after that is not used.
        let card = rig.cards().pop().unwrap();
        answer.send(chosen(&card, "always")).unwrap();
        rig.card_is_withdrawn().await;
        rig.assert_not_sent().await;
        assert!(rig.rules().is_empty());
        // What was read under the old permission doesn't count either.
        rig.assert_refused("1", "read_required").await;
    }
}

#[tokio::test]
async fn a_withdrawal_ends_a_change_that_waits_for_its_turn() {
    for (way, by_rule) in covered() {
        let rig = ready().await;
        let page = Page::open(&rig).await;
        let rule = by_rule.then(|| rig.save_complete_rule());
        let running = rig.take_turn().await;
        let withdraw = async {
            rig.until(|rig| rig.queued() == 1).await;
            // The withdrawal itself waits for no turn.
            let reply = way.withdraw(&rig, &page, rule.as_ref()).await;
            assert_eq!(reply, way.confirmed());
            way.undo(&rig, &page).await;
        };
        let (reply, ()) = join!(rig.complete_with(by_rule), withdraw);
        let case = format!("{way:?}, by a rule: {by_rule}");
        assert_eq!(reply["outcome"], "withdrawn", "{case}: {reply}");
        assert_eq!(rig.inspections(), 1, "{case}: it never got its turn");
        drop(running);
        rig.assert_not_sent().await;
    }
}

/// The change has passed its last look at the item and its final check, and
/// still has the turn and the helper. A save that adds a place reads the live
/// lists from that helper first, so only these withdrawals can be saved now.
#[tokio::test]
async fn a_withdrawal_after_the_final_check_still_refuses_the_change() {
    for (way, by_rule) in covered() {
        let (checked, go_on) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let hold = (checked.clone(), go_on.clone());
        let rig = ready_with(|rig| {
            let fixture = &mut rig.management().ability_access_fixture;
            fixture.before_change_commit = Some(Arc::new(move || {
                let (checked, go_on) = hold.clone();
                Box::pin(async move {
                    checked.notify_one();
                    go_on.notified().await;
                })
            }));
        })
        .await;
        let page = Page::open(&rig).await;
        let rule = by_rule.then(|| rig.save_complete_rule());
        let withdraw = async {
            checked.notified().await;
            let reply = way.withdraw(&rig, &page, rule.as_ref()).await;
            assert_eq!(reply, way.confirmed());
            go_on.notify_one();
        };
        let (reply, ()) = join!(rig.complete_with(by_rule), withdraw);
        let case = format!("{way:?}, by a rule: {by_rule}");
        assert_eq!(reply["outcome"], "withdrawn", "{case}: {reply}");
        assert_eq!(rig.inspections(), 2, "{case}");
        rig.assert_not_sent().await;
    }
}

#[tokio::test]
async fn a_withdrawal_during_the_save_is_confirmed_only_if_the_change_ends_in_time_and_is_known() {
    let unknown = || OnApply::Reply(json!({"status": "unknown"}));
    for way in WAYS {
        for (on_apply, in_time, ended, confirmed) in [
            (OnApply::default(), true, "done", true),
            (
                OnApply::Reply(refused("not_saved")),
                true,
                "not_saved",
                true,
            ),
            (unknown(), true, "uncertain", false),
            (OnApply::Exits, true, "uncertain", false),
            (OnApply::default(), false, "done", false),
        ] {
            let case = format!("{way:?}, {ended}, in time: {in_time}");
            let rig = ready().await;
            let page = Page::open(&rig).await;
            let rule = rig.save_complete_rule();
            rig.on_apply(on_apply);
            let HeldApply { arrived, release } = rig.hold_apply();
            let withdraw = async {
                arrived.await.unwrap();
                let withdrawn = way.withdraw(&rig, &page, Some(&rule));
                if in_time {
                    let release = async {
                        rig.until(|rig| way.is_saved(rig)).await;
                        release.send(()).unwrap();
                    };
                    join!(withdrawn, release).0
                } else {
                    let reply = withdrawn.await;
                    assert!(way.is_saved(&rig), "{case}");
                    release.send(()).unwrap();
                    reply
                }
            };
            let (change, reply) = join!(rig.complete("1"), withdraw);
            // The change reports its own end, whatever the withdrawal says.
            let end = match ended {
                "not_saved" => &change["outcome"],
                _ => &change["result"]["status"],
            };
            assert_eq!(end, ended, "{case}: {change}");
            let expected = if confirmed {
                way.confirmed()
            } else {
                way.unconfirmed()
            };
            assert_eq!(reply, expected, "{case}");
            assert_eq!(rig.applies().len(), 1, "{case}");

            // No standing approval comes back, so the next change asks again.
            page.turn_on_again(&rig, way != RuleRemoved).await;
            assert!(rig.rules().is_empty(), "{case}");
            rig.list(&[reminder("1", &[])]).await;
            let (_, next) = rig.complete_answered("1", "deny").await;
            assert_eq!(next["outcome"], "declined", "{case}: {next}");
        }
    }
}

#[tokio::test]
async fn an_always_answer_saves_no_rule_when_changes_go_off_and_on_during_the_save() {
    let rig = ready().await;
    let page = Page::open(&rig).await;
    let HeldApply { arrived, release } = rig.hold_apply();
    let race = async {
        arrived.await.unwrap();
        let release = async {
            rig.until(|rig| !rig.changes_are_on()).await;
            release.send(()).unwrap();
        };
        let (off, ()) = join!(page.turn_off(&rig), release);
        assert_eq!(off, saved(false));
        page.turn_on_again(&rig, true).await;
    };
    let ((_, reply), ()) = join!(rig.complete_answered("1", "always"), race);
    assert_eq!(reply["result"]["status"], "done", "{reply}");
    assert!(said(&reply).starts_with("The change was saved"), "{reply}");
    assert!(said(&reply).ends_with(NOT_SAVED), "{reply}");
    assert!(rig.changes_are_on());
    assert!(rig.rules().is_empty());
}

/// Script one card. The first receiver says when it is open, and the sender
/// answers it.
fn next_card(rig: &Rig) -> (oneshot::Receiver<()>, oneshot::Sender<Value>) {
    let (called, open) = oneshot::channel();
    let (answer, reply) = oneshot::channel();
    rig.service
        .then(REQUEST, Reply::Result(json!({"elicitation_id": "el_1"})))
        .then(AWAIT, Reply::Controlled { called, reply });
    (open, answer)
}

/// A standing rule allows this change in another chat of the same Fonso.
async fn create_in_another_chat(rig: &Rig) -> Value {
    let chat = CHANNEL + 1;
    let capability = ABILITY_USE_CAPABILITY;
    rig.bind(chat, "a-worker", false, Some(AGENT), true, capability);
    rig.save_rule(REMINDERS, Operation::RemindersCreate, "home");
    let create = json!({"kind": "create", "destination": "reminders"});
    rig.inspect_replies(inspected(create));
    let input = json!({"list": "home", "fields": {"title": "private-new"}});
    rig.change_on(chat, REMINDERS, "reminders.create", input)
        .await
}

#[tokio::test]
async fn an_open_card_in_one_chat_does_not_hold_up_a_change_in_another() {
    let rig = ready().await;
    let (open, answer) = next_card(&rig);
    let another = async {
        open.await.unwrap();
        let created = create_in_another_chat(&rig).await;
        assert_eq!(created["result"]["status"], "done", "{created}");
        assert_eq!(rig.applies().len(), 1);

        rig.inspect_replies(inspected_task("1"));
        let card = rig.cards().pop().unwrap();
        answer.send(chosen(&card, "once")).unwrap();
    };
    let (completed, ()) = join!(rig.complete("1"), another);
    assert_eq!(completed["result"]["status"], "done", "{completed}");
    assert_eq!(rig.cards().len(), 1);
    assert_eq!(rig.applies().len(), 2);
}

#[tokio::test]
async fn an_approved_change_that_runs_out_of_time_behind_a_running_one_changes_nothing() {
    let rig = ready().await;
    let (open, answer) = next_card(&rig);
    let (ended, has_ended) = oneshot::channel();
    let end = Instant::now() + SOURCE + Duration::from_secs(2);
    let late = async {
        let reply = rig.complete_by(end).await;
        assert!(Instant::now() < end);
        ended.send(()).unwrap();
        reply
    };
    let HeldApply { arrived, release } = rig.hold_apply();
    let running = async {
        open.await.unwrap();
        create_in_another_chat(&rig).await
    };
    let approve = async {
        arrived.await.unwrap();
        let card = rig.cards().pop().unwrap();
        answer.send(chosen(&card, "once")).unwrap();
        rig.until(|rig| rig.queued() == 1).await;
        has_ended.await.unwrap();
        release.send(()).unwrap();
    };
    let (late, running, ()) = join!(late, running, approve);
    assert_eq!(late["outcome"], "expired", "{late}");
    assert_eq!(running["result"]["status"], "done", "{running}");
    let applies = rig.applies();
    assert_eq!(applies.len(), 1);
    assert_eq!(applies[0]["op"], "reminders.create");
}

#[tokio::test]
async fn turning_changes_off_without_a_confirmed_save_refuses_changes_and_never_says_off() {
    let rig = ready().await;
    let page = Page::open(&rig).await;
    rig.save_complete_rule();
    rig.changes().fail_at(&[(Step::Pending, Phase::Before)]);
    let unknown = json!({"outcome": "save_unconfirmed", "message": SAVE_UNCONFIRMED});
    assert_eq!(page.turn_off(&rig).await, unknown);
    rig.assert_refused("1", "changes_unavailable").await;

    // The rule is still on the disk, and still allows nothing, until a later
    // save is confirmed.
    rig.changes().fail_at(&[]);
    assert_eq!(rig.rules().len(), 1);
    rig.assert_refused("1", "changes_unavailable").await;
    assert_eq!(page.turn_off(&rig).await, saved(false));
    rig.assert_refused("1", "writes_not_allowed").await;
    assert!(rig.cards().is_empty());
    rig.assert_not_sent().await;
}

/// The older build reads the grants without the store of the opt-ins. What it
/// saves carries the time of the save, as every build's grants do.
#[tokio::test]
async fn an_older_build_keeps_the_grants_and_ends_only_the_opt_ins_whose_grant_it_saved() {
    for case in ["only read", "saved again", "removed and saved again"] {
        let mut rig = ready().await;
        let page = Page::open(&rig).await;
        // Turn changes on as Settings does, over an earlier opt-in.
        assert_eq!(page.turn_off(&rig).await, saved(false));
        page.turn_on_again(&rig, true).await;
        rig.save_complete_rule();
        // A build is staged only if it reads every format listed in the files
        // `format-floor.json` it knows of. An older one knows the one in
        // `journal`, not the one beside the changes.
        let floor = rig.module_file("journal/format-floor.json");
        let floor = std::fs::read_to_string(floor).unwrap_or_default();
        assert!(!floor.contains("ability-changes"), "{floor}");
        let own = rig.module_file("ability-changes/format-floor.json");
        let own = std::fs::read_to_string(own).unwrap();
        assert!(own.contains("ability-changes"), "{own}");

        let older = rig.grants_on_disk();
        let before = older.snapshot(AGENT, REMINDERS).unwrap();
        assert_eq!(
            before.row.as_ref(),
            rig.access().map(|(row, _)| row).as_ref()
        );
        let mut row = before.row.unwrap();
        if case == "removed and saved again" {
            older.revoke(AGENT, REMINDERS).unwrap().unwrap();
        }
        if case != "only read" {
            row.granted_at_ms += 1;
            let stamp = older.snapshot(AGENT, REMINDERS).unwrap().stamp;
            older.compare_and_write(row, stamp).unwrap().unwrap();
        }
        drop(older);

        rig.attach_stores();
        rig.list(&[reminder("1", &[])]).await;
        assert_eq!(rig.picked(), PLACES, "{case}");
        if case == "only read" {
            assert_eq!(rig.complete("1").await["result"]["status"], "done");
            continue;
        }
        rig.assert_refused("1", "writes_not_allowed").await;
        // Turning it on again brings back no standing approval.
        page.turn_on_again(&rig, true).await;
        assert!(rig.rules().is_empty(), "{case}");
        rig.list(&[reminder("1", &[])]).await;
        let (_, reply) = rig.complete_answered("1", "deny").await;
        assert_eq!(reply["outcome"], "declined", "{case}: {reply}");
    }
}
