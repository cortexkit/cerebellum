//! What a save of Calendar and Reminders checks before and after the
//! confirmation, on a computer that can change their items.

use super::grant::{allow, confirmation, confirmed_lines, grant_lines};
use super::grant_items::{fixture, grant_frame, notices, reply, start, LONG, NOTES, REMINDERS};
use super::*;
use crate::ability_grants::organizer::fixture::{
    self as organizer_fixture, Attempt, FixtureSave, ObservedSave as SaveItem, Store, StoreState,
    StoredAbility,
};
use cerebellum_ability::changes::target::GrantGeneration;
use cerebellum_core::format_floor::{module_directory, ABILITY_CHANGES_TREE};
use std::sync::mpsc as std_mpsc;

pub(super) const CALENDAR: &str = ABILITY;
const NOTICE: &str = crate::organizer_wording::ALL_CHANGES_OFF;

pub(super) struct Rig {
    pub(super) f: Fixture,
    pub(super) changes: Arc<Store>,
}

impl std::ops::Deref for Rig {
    type Target = Fixture;
    fn deref(&self) -> &Fixture {
        &self.f
    }
}

fn token(ability: &str) -> Token {
    match ability {
        CALENDAR => Token::Calendar,
        REMINDERS => Token::Reminders,
        _ => panic!("{ability} is not an organizer ability here"),
    }
}

fn version(ability: &str) -> AbilityVersion {
    AbilityVersion::from_package(&parse_builtin(builtin_manifest(token(ability))).unwrap())
}

pub(super) fn saved_grant(agent: &str, ability: &str, places: &[&str]) -> GrantRow {
    let version = version(ability);
    let places = places.iter().map(|id| (*id).into()).collect();
    GrantRow {
        agent_id: agent.into(),
        ability: version.ability,
        reach: version.reach,
        acts_allowed: version.acts,
        reach_digest: version.reach_digest,
        picks: Picks {
            apps: vec![],
            sites: vec![],
            stores: [(token(ability).as_str().into(), places)].into(),
        },
        granted_at_ms: 1,
        machine_uuid: Some("machine".into()),
    }
}

/// A computer that supports changes, with these grants saved. Changes are on
/// for the ones marked true.
pub(super) fn rig(grants: &[(&str, &[&str], bool)]) -> Rig {
    rig_on(fixture(), Platform::Linux, grants)
}

/// The [`rig`] on another fixture, whose platform is `platform`.
pub(super) fn rig_on(mut f: Fixture, platform: Platform, grants: &[(&str, &[&str], bool)]) -> Rig {
    let rows: Vec<_> = grants
        .iter()
        .map(|(ability, places, _)| saved_grant(AGENT, ability, places))
        .collect();
    f.set_bytes(&serde_json::to_vec_pretty(&json!({"format": 1, "rows": rows})).unwrap());
    let changes = Arc::new(Store::open(f.home.path()));
    let on: Vec<_> = rows
        .iter()
        .zip(grants)
        .filter_map(|(row, (_, _, on))| on.then_some(row))
        .collect();
    changes.enable_grants(&on, 10).unwrap();
    let store = changes.bind(AbilityGrants::at_data_home_on(
        f.home.path(),
        Some("machine".into()),
        platform,
    ));
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(Arc::new(store));
    Rig { f, changes }
}

impl Rig {
    pub(super) fn row(&self, ability: &str) -> Option<GrantRow> {
        self.store().snapshot(AGENT, ability).unwrap().row
    }

    pub(super) fn generation(&self, ability: &str) -> Option<u64> {
        let row = self.row(ability)?;
        let live = self.changes.live_opt_in(&row).unwrap();
        live.map(|generation| generation.0)
    }

    pub(super) fn begin_attempt(&self, ability: &str) -> Attempt {
        let row = self.row(ability).unwrap();
        self.changes.begin_attempt(&row)
    }

    pub(super) fn assert_attempt_waits(&self, attempt: &Attempt, ability: &str) {
        let row = self.row(ability);
        assert!(self.changes.attempt_waits(attempt, row.as_ref()));
    }

    pub(super) fn changes_file(&self) -> std::path::PathBuf {
        module_directory(self.home.path())
            .join(ABILITY_CHANGES_TREE)
            .join("ability-changes.json")
    }

    fn reached(&self) -> Vec<(StoreState, Vec<SaveItem>)> {
        organizer_fixture::reached(self.store())
    }

    /// Another settings page saves other calendars and leaves changes on.
    fn save_only_the_other_calendar(&self) {
        let generation = self.generation(CALENDAR).map(GrantGeneration);
        let save = FixtureSave::capture(
            self.store(),
            saved_grant(AGENT, CALENDAR, &["other"]),
            generation,
        );
        assert!(save.commit(self.store()));
        assert_eq!(self.reached().len(), 1);
    }

    fn reads(&self) -> usize {
        self.source_calls.load(Ordering::SeqCst)
    }

    pub(super) fn both_files(&self) -> (Vec<u8>, Option<Vec<u8>>) {
        (
            fs::read(self.journal().join(STORE_FILE)).unwrap(),
            fs::read(self.changes_file()).ok(),
        )
    }
}

pub(super) fn item(ability: &str, places: &[&str], changes: Option<bool>) -> Value {
    let version = version(ability);
    let token = token(ability);
    let ids: Vec<_> = places
        .iter()
        .map(|id| earlier_option_id(token, id))
        .collect();
    let mut item = json!({
        "ability": ability,
        "reach_digest": version.reach_digest,
        "picks": {(token.info().scope_key): ids},
    });
    if let Some(changes) = changes {
        item["changes"] = json!(changes);
    }
    item
}

pub(super) fn single(mut item: Value) -> Value {
    item["agent_id"] = json!(AGENT);
    item
}

pub(super) fn batch(items: &[Value]) -> Value {
    json!({"agent_id": AGENT, "items": items})
}

/// The reply to a request that must be refused before anyone is asked.
async fn refused(r: &Rig, params: Value) -> Value {
    // `exchange` fails on any frame besides the reply, so no prompt was sent.
    let (ty, reply) = exchange(&r.planes, grant_frame(7, &params)).await;
    assert_eq!(ty, FrameType::Response);
    assert!(r.reached().is_empty());
    reply
}

/// Confirm a request, running `meanwhile` while the person is asked.
pub(super) async fn confirmed(
    r: &Fixture,
    params: &Value,
    summary: &str,
    meanwhile: impl FnOnce(),
) -> Value {
    let (writer, mut outgoing) = mpsc::channel(8);
    start(r, &writer, 7, params).await;
    let check = confirmation(&mut outgoing, summary).await;
    meanwhile();
    allow(r, check);
    reply(&mut outgoing, 7).await
}

/// Send a save that may ask nobody: a confirmation in place of the reply fails.
pub(super) async fn unasked(r: &Fixture, params: &Value) -> Value {
    let (writer, mut outgoing) = mpsc::channel(8);
    start(r, &writer, 7, params).await;
    reply(&mut outgoing, 7).await
}

/// Stops a save just before its commit.
pub(super) struct CommitHold {
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

/// Make every later save stop before its commit.
pub(super) fn hold_commit(f: &mut Fixture) -> CommitHold {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let hold = (entered.clone(), release.clone());
    cerebellum_ability_service::for_tests::ability::set_before_grant_commit(
        &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities,
        Some(Arc::new(move || {
            let (entered, release) = hold.clone();
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
            })
        })),
    );
    CommitHold { entered, release }
}

/// Like [`unasked`], running `meanwhile` between the check and the commit.
pub(super) async fn unasked_while<T>(
    r: &Fixture,
    CommitHold { entered, release }: CommitHold,
    params: &Value,
    meanwhile: impl FnOnce() -> T,
) -> (Value, T) {
    let (writer, mut outgoing) = mpsc::channel(8);
    start(r, &writer, 7, params).await;
    tokio::select! {
        biased;
        frame = outgoing.recv() => {
            let body = frame.map(|frame| String::from_utf8_lossy(&frame.body).into_owned());
            panic!("nothing may be sent before the commit: {body:?}");
        }
        () = entered.notified() => (),
        () = tokio::time::sleep(crate::test_support::HANG_GUARD) => {
            panic!("the save never reached its commit");
        }
    }
    let result = meanwhile();
    release.notify_one();
    (reply(&mut outgoing, 7).await, result)
}

/// What the commit was handed for each item: the ability, its places, the
/// wanted changes and the captured generation.
type Handed = (String, Vec<String>, Option<(bool, Option<u64>)>);

fn handed(items: &[SaveItem]) -> Vec<Handed> {
    items
        .iter()
        .map(|item| {
            assert_eq!(item.row.agent_id, AGENT);
            let places = item.row.picks.stores.values().flatten().cloned().collect();
            let organizer = item.organizer;
            (item.row.ability.clone(), places, organizer)
        })
        .collect()
}

/// The reply to a saved single form.
pub(super) fn saved(changes: bool) -> Value {
    json!({"result": {"state": "granted", "changes": changes}})
}

/// The reply to a saved batch. An ability without the choice has no `changes`.
pub(super) fn saved_items(items: &[(&str, Option<bool>)]) -> Value {
    let items = items.iter().map(|(ability, changes)| {
        let mut item = json!({"ability": ability, "state": "granted"});
        if let Some(changes) = changes {
            item["changes"] = json!(changes);
        }
        item
    });
    json!({"result": {"items": items.collect::<Vec<_>>()}})
}

#[tokio::test]
async fn the_list_says_whether_changes_are_supported_and_on() {
    async fn listed(f: &Fixture) -> Vec<Option<Value>> {
        let reply = call(&f.planes, LIST, params(LIST)).await;
        let rows = reply["result"]["abilities"].as_array().unwrap();
        rows.iter().map(|row| row.get("changes").cloned()).collect()
    }
    let (on, off) = (Some(json!(true)), Some(json!(false)));

    // Calendar, Contacts and Reminders, in this order.
    let r = rig(&[(CALENDAR, &["live"], true), (REMINDERS, &["live"], false)]);
    assert_eq!(listed(&r).await, [on.clone(), off.clone(), off.clone()]);

    fs::write(r.changes_file(), b"unreadable").unwrap();
    assert_eq!(listed(&r).await, [off.clone(), off.clone(), off]);

    let mut f = Fixture::new();
    assert_eq!(listed(&f).await, [None, None, None]);
    // Without a machine identity the grants live only in the process.
    let store = r
        .changes
        .bind(AbilityGrants::at_data_home(f.home.path(), None));
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(Arc::new(store));
    assert_eq!(listed(&f).await, [None, None, None]);
}

#[tokio::test]
async fn changes_must_be_a_boolean_and_supported() {
    let r = rig(&[]);
    let mut wrong = item(CALENDAR, &["live"], None);
    wrong["changes"] = json!("on");
    let good = item(REMINDERS, &["live"], Some(true));
    assert_eq!(
        refused(&r, single(wrong.clone())).await,
        invalid("/changes", "wrong_type")
    );
    assert_eq!(
        refused(&r, batch(&[good.clone(), wrong])).await,
        invalid("/items/1/changes", "wrong_type")
    );

    // An ability without change operations.
    let mut notes = json!({"ability": NOTES, "picks": {"apps": ["0"]}, "changes": true});
    let offer = call(
        &r.planes,
        CHOICES,
        json!({"agent_id": AGENT, "ability": NOTES}),
    )
    .await;
    notes["reach_digest"] = offer["result"]["reach_digest"].clone();
    assert_eq!(
        refused(&r, single(notes.clone())).await,
        invalid("/changes", "invalid_value")
    );
    let mut named = invalid("/items/1/changes", "invalid_value");
    named["detail"]["ability"] = json!(NOTES);
    assert_eq!(refused(&r, batch(&[good.clone(), notes])).await, named);

    // A computer that doesn't support changes still takes a reading-only save.
    let f = fixture();
    assert_eq!(
        call(&f.planes, GRANT, single(good)).await,
        invalid("/changes", "invalid_value")
    );
    let (writer, mut outgoing) = mpsc::channel(8);
    let reading = single(item(REMINDERS, &["live"], Some(false)));
    start(&f, &writer, 7, &reading).await;
    let check = confirmation(
        &mut outgoing,
        "Turn on Reminders for this Fonso: “Work · 1”",
    )
    .await;
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 7).await,
        json!({"result": {"state": "granted"}})
    );
}

#[tokio::test]
async fn a_client_that_does_not_know_changes_cannot_save_over_them() {
    let r = rig(&[(CALENDAR, &["live"], true)]);
    let before = (r.both_files(), r.generation(CALENDAR), r.reads());
    let old = item(CALENDAR, &["other"], None);
    let mut expected = refusal("ability_changes_required");
    assert_eq!(refused(&r, single(old.clone())).await, expected);
    expected["detail"] = json!({"ability": CALENDAR});
    let reminders = item(REMINDERS, &["live"], Some(true));
    assert_eq!(
        refused(&r, batch(&[old.clone(), reminders])).await,
        expected
    );
    assert_eq!(r.both_files(), before.0);
    assert_eq!(r.generation(CALENDAR), before.1);
    assert_eq!(r.reads(), before.2);

    // With changes off, the same request asks for reading only.
    let r = rig(&[(CALENDAR, &["live"], false)]);
    let summary = "Turn on Calendar (read only) for this Fonso: “Work · 2”";
    let reply = confirmed(&r, &single(old), summary, || ()).await;
    assert_eq!(reply, saved(false));
    let (state, items) = r.reached().pop().unwrap();
    assert_eq!(state, StoreState::Fresh);
    assert_eq!(
        handed(&items),
        [(CALENDAR.into(), vec!["other".into()], Some((false, None)))]
    );
}

#[tokio::test]
async fn a_confirmed_save_reaches_the_commit_once_with_its_captured_facts() {
    let r = rig(&[(CALENDAR, &["live", "other"], true)]);
    let generation = r.generation(CALENDAR);
    assert!(generation.is_some());
    let stamp = |ability| r.store().snapshot(AGENT, ability).unwrap().stamp;
    let stamps = [CALENDAR, REMINDERS].map(stamp);
    let items = [
        item(CALENDAR, &["other"], Some(true)),
        item(REMINDERS, &["live"], Some(true)),
    ];
    let summary =
        "Turn on Calendar (read and change) and Reminders (read and change) for this Fonso";
    assert_eq!(
        confirmed(&r, &batch(&items), summary, || ()).await,
        saved_items(&[(CALENDAR, Some(true)), (REMINDERS, Some(true))])
    );
    let reached = r.reached();
    let [(StoreState::Usable, items)] = reached.as_slice() else {
        panic!("one save reaches the commit");
    };
    assert_eq!(
        handed(items),
        [
            (
                CALENDAR.into(),
                vec!["other".into()],
                Some((true, generation))
            ),
            (REMINDERS.into(), vec!["live".into()], Some((true, None))),
        ]
    );
    assert_eq!([items[0].stamp, items[1].stamp], stamps);
    assert_eq!(notices(&r).len(), 2);
    assert_eq!(
        grant_lines(&r).await,
        confirmed_lines(&[CALENDAR, REMINDERS], None)
    );
}

#[tokio::test]
async fn any_difference_after_the_confirmation_refuses_the_whole_save() {
    for difference in [
        "unsupported",
        "supported",
        "stamp",
        "picks",
        "generation",
        "state",
    ] {
        for in_batch in [false, true] {
            let r = rig(match difference {
                "generation" => &[(CALENDAR, &["other"], true)],
                "picks" => &[(CALENDAR, &["gone"], true)],
                _ => &[],
            });
            let unsupported = organizer_fixture::unsupported(r.store());
            unsupported.store(difference == "supported", Ordering::SeqCst);
            // Turning on a computer's support can only follow a save without it.
            let changes = (difference != "supported").then_some(true);
            let calendar = item(CALENDAR, &["live"], changes);
            let reminders = item(REMINDERS, &["live"], Some(false));
            let (params, summary) = match (in_batch, changes) {
                (false, None) => (
                    single(calendar),
                    "Turn on Calendar (read only) for this Fonso: “Work · 1”",
                ),
                (false, _) => (
                    single(calendar),
                    "Turn on Calendar (read and change) for this Fonso: “Work · 1”",
                ),
                (true, None) => (
                    batch(&[reminders, calendar]),
                    "Turn on Reminders (read only) and Calendar (read only) for this Fonso",
                ),
                (true, _) => (
                    batch(&[reminders, calendar]),
                    "Turn on Reminders (read only) and Calendar (read and change) for this Fonso",
                ),
            };
            let reply = confirmed(&r, &params, summary, || match difference {
                "unsupported" => unsupported.store(true, Ordering::SeqCst),
                "supported" => unsupported.store(false, Ordering::SeqCst),
                "stamp" => {
                    r.store().revoke(AGENT, CALENDAR).unwrap();
                }
                "picks" => r.save_only_the_other_calendar(),
                "generation" => {
                    let pair = (AGENT, StoredAbility::Calendar);
                    let changes = &r.changes;
                    changes.replace_grants(&[pair]).unwrap();
                }
                "state" => {
                    // Another Fonso's changes are turned on for the first time.
                    let other = saved_grant("other-agent", CALENDAR, &["live"]);
                    let changes = &r.changes;
                    assert_eq!(changes.state(), StoreState::Fresh);
                    changes.enable_grants(&[&other], 10).unwrap();
                }
                _ => unreachable!(),
            })
            .await;
            let case = format!("{difference}, batch: {in_batch}: {reply}");
            assert_eq!(reply["outcome"], "ability_changed", "{case}");
            let named = in_batch.then(|| match difference {
                // Both abilities lose or gain support, and the store has one state.
                "unsupported" | "supported" | "state" => {
                    json!({"ability": REMINDERS, "abilities": [REMINDERS, CALENDAR]})
                }
                _ => json!({"ability": CALENDAR}),
            });
            assert_eq!(reply.get("detail"), named.as_ref(), "{case}");
            assert!(r.reached().is_empty(), "{case}");
            // Only the other page's save was written.
            let picks = usize::from(difference == "picks");
            assert_eq!(r.store().save_count(), picks as u64, "{case}");
            if difference == "picks" {
                let row = r.row(CALENDAR).unwrap();
                assert_eq!(row.picks.stores[Token::Calendar.as_str()], ["other"]);
                assert!(r.generation(CALENDAR).is_some(), "{case}");
            }
        }
    }
}

#[tokio::test]
async fn a_pure_withdrawal_asks_nobody_and_never_reads_the_live_places() {
    // Neither saved place is listed any more, so a live read would refuse.
    let with_gone_places = || {
        rig(&[
            (CALENDAR, &["gone", "gone-too"], true),
            (REMINDERS, &["gone"], true),
        ])
    };
    let off = item(CALENDAR, &["gone-too", "gone"], Some(false));
    let fewer = item(CALENDAR, &["gone"], Some(true));
    let reminders = item(REMINDERS, &["gone"], Some(false));
    for (params, places, changes, abilities) in [
        (
            single(off.clone()),
            vec!["gone-too", "gone"],
            false,
            &[CALENDAR][..],
        ),
        (single(fewer.clone()), vec!["gone"], true, &[CALENDAR]),
        (
            batch(&[off, reminders.clone()]),
            vec!["gone-too", "gone"],
            false,
            &[CALENDAR, REMINDERS],
        ),
        (
            batch(&[fewer, reminders]),
            vec!["gone"],
            true,
            &[CALENDAR, REMINDERS],
        ),
    ] {
        let r = with_gone_places();
        let (generation, reads) = (r.generation(CALENDAR), r.reads());
        let expected = if let [_] = abilities {
            saved(changes)
        } else {
            saved_items(&[(CALENDAR, Some(changes)), (REMINDERS, Some(false))])
        };
        assert_eq!(unasked(&r, &params).await, expected);
        // The save is journaled, though there is no confirmation to journal.
        assert_eq!(grant_lines(&r).await, confirmed_lines(abilities, None)[1..]);
        assert_eq!(notices(&r).len(), abilities.len());
        let row = r.row(CALENDAR).unwrap();
        assert_eq!(row.picks.stores[Token::Calendar.as_str()], places);
        let (_, items) = r.reached().pop().expect("the save reaches the commit");
        assert_eq!(items.len(), abilities.len());
        assert_eq!(
            handed(&items[..1])[0],
            (
                CALENDAR.into(),
                places.into_iter().map(String::from).collect(),
                Some((changes, generation))
            )
        );
        assert_eq!(r.reads(), reads);
        assert_eq!(r.generation(CALENDAR).is_some(), changes);
        assert_ne!(r.generation(CALENDAR), generation);
    }
    let r = with_gone_places();
    let before = (r.both_files(), r.reads());
    let id = earlier_option_id(Token::Calendar, "gone");
    for (picks, reason) in [
        (json!({"reminders": [id]}), "not_offered"),
        (json!({"calendar": [id, id]}), "not_offered"),
        (json!({"calendar": []}), "no_picks"),
    ] {
        let mut malformed = item(CALENDAR, &[], Some(false));
        malformed["picks"] = picks;
        assert_eq!(
            refused(&r, single(malformed)).await,
            invalid("picks", reason)
        );
    }
    assert_eq!((r.both_files(), r.reads()), before);

    // A swapped pick is an addition, so the live places decide.
    let swapped = item(CALENDAR, &["not-listed"], Some(false));
    assert_eq!(
        refused(&r, single(swapped)).await,
        invalid("picks", "not_offered")
    );
    assert!(r.reads() > before.1);
}

#[tokio::test]
async fn a_pure_withdrawal_whose_grant_or_store_changed_saves_nothing() {
    for difference in ["removed", "saved again", "generation", "unreadable"] {
        for in_batch in [false, true] {
            let mut r = rig(&[
                (CALENDAR, &["live", "other"], true),
                (REMINDERS, &["live"], true),
            ]);
            let off = item(CALENDAR, &["live"], Some(false));
            let params = if in_batch {
                batch(&[off, item(REMINDERS, &["live"], Some(false))])
            } else {
                single(off)
            };
            let hold = hold_commit(&mut r.f);
            let (reply, files) = unasked_while(&r, hold, &params, || {
                match difference {
                    "removed" => {
                        r.store().revoke(AGENT, CALENDAR).unwrap();
                    }
                    "saved again" => r.save_only_the_other_calendar(),
                    "generation" => {
                        let row = r.row(CALENDAR).unwrap();
                        let pair = (AGENT, StoredAbility::Calendar);
                        let changes = &r.changes;
                        changes.replace_grants(&[pair]).unwrap();
                        changes.enable_grants(&[&row], 10).unwrap();
                    }
                    "unreadable" => fs::write(r.changes_file(), b"unreadable").unwrap(),
                    _ => unreachable!(),
                }
                r.both_files()
            })
            .await;
            let case = format!("{difference}, batch: {in_batch}: {reply}");
            let mut expected = refusal("ability_changed");
            if in_batch {
                expected["detail"] = json!({"ability": CALENDAR});
                // The store's state counts for every item.
                if difference == "unreadable" {
                    expected["detail"]["abilities"] = json!([CALENDAR, REMINDERS]);
                }
            }
            assert_eq!(reply, expected, "{case}");
            assert!(r.reached().is_empty(), "{case}");
            assert_eq!(r.both_files(), files, "{case}");
            assert!(notices(&r).is_empty(), "{case}");
        }
    }
}

#[tokio::test]
async fn every_save_that_is_not_only_withdrawals_still_asks() {
    let both_on = || {
        rig(&[
            (CALENDAR, &["live", "other"], true),
            (REMINDERS, &["live"], true),
        ])
    };
    let calendar_off = item(CALENDAR, &["live"], Some(false));
    let reminders_off = item(REMINDERS, &["live"], Some(false));

    // One item that adds a place is enough, whichever it is. The person still
    // sees the whole list.
    let fewer = item(CALENDAR, &["live"], Some(true));
    let added = item(REMINDERS, &["live", "other"], Some(true));
    for (items, summary, changes) in [
        (
            [calendar_off.clone(), added.clone()],
            "Turn on Calendar (read only) and Reminders (read and change) for this Fonso",
            [(CALENDAR, Some(false)), (REMINDERS, Some(true))],
        ),
        (
            [added, fewer],
            "Turn on Reminders (read and change) and Calendar (read and change) for this Fonso",
            [(REMINDERS, Some(true)), (CALENDAR, Some(true))],
        ),
    ] {
        let reply = confirmed(&both_on(), &batch(&items), summary, || ()).await;
        assert_eq!(reply, saved_items(&changes));
    }

    // These saves would withdraw the changes of every Fonso.
    for (params, summary) in [
        (
            single(calendar_off.clone()),
            "Turn on Calendar (read only) for this Fonso: “Work · 1”",
        ),
        (
            batch(&[calendar_off, reminders_off]),
            "Turn on Calendar (read only) and Reminders (read only) for this Fonso",
        ),
    ] {
        let r = both_on();
        fs::write(r.changes_file(), b"unreadable").unwrap();
        let summary = format!("{summary}{NOTICE}");
        let reply = confirmed(&r, &params, &summary, || ()).await;
        assert!(reply["result"].is_object(), "{reply}");
    }

    // An ability that can't change anything asks only when it gets something.
    let r = rig(&[]);
    let offered = json!({"agent_id": AGENT, "ability": NOTES});
    let offer = call(&r.planes, CHOICES, offered).await;
    for (picked, asks) in [
        (json!(["0"]), true),
        (json!(["0", "1"]), true),
        (json!(["1"]), false),
        (json!(["1"]), false),
        (json!(["0"]), true),
    ] {
        let notes = single(json!({
            "ability": NOTES, "picks": {"apps": picked},
            "reach_digest": offer["result"]["reach_digest"],
        }));
        let reply = if asks {
            confirmed(&r, &notes, "Turn on Notes for this Fonso", || ()).await
        } else {
            unasked(&r, &notes).await
        };
        assert_eq!(reply, json!({"result": {"state": "granted"}}));
    }
}

/// Holds the lock of the fixture's place list, as a running change holds the
/// helper that lists the live places.
struct RunningChange {
    release: std_mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl RunningChange {
    fn start(r: &Rig) -> Self {
        let places = r.choices.clone();
        let (release, released) = std_mpsc::channel();
        let (holding, held) = std_mpsc::channel();
        let thread = std::thread::spawn(move || {
            let _places = places.lock().unwrap();
            holding.send(()).unwrap();
            let _ = released.recv();
        });
        held.recv().unwrap();
        Self { release, thread }
    }

    fn end(self) {
        self.release.send(()).unwrap();
        self.thread.join().unwrap();
    }
}

async fn read_started(r: &Rig, before: usize) {
    tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        while r.reads() == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_save_waiting_for_a_running_change_has_withdrawn_nothing() {
    // Calendar's saved place is gone, so reading it live would refuse the save.
    let r = rig(&[(CALENDAR, &["gone"], true), (REMINDERS, &["live"], false)]);
    let files = r.both_files();
    let attempt = r.begin_attempt(CALENDAR);
    // Turning Calendar's changes off needs no live place, but the new place in
    // Reminders does, and the two are saved together.
    let params = batch(&[
        item(CALENDAR, &["gone"], Some(false)),
        item(REMINDERS, &["other"], None),
    ]);
    let (writer, mut outgoing) = mpsc::channel(8);

    let running = RunningChange::start(&r);
    let before = r.reads();
    start(&r, &writer, 7, &params).await;
    read_started(&r, before).await;
    assert!(outgoing.try_recv().is_err());
    r.assert_attempt_waits(&attempt, CALENDAR);
    running.end();
    let summary = "Turn on Calendar (read only) and Reminders (read only) for this Fonso";
    let check = confirmation(&mut outgoing, summary).await;

    let running = RunningChange::start(&r);
    let before = r.reads();
    allow(&r, check);
    read_started(&r, before).await;
    assert!(outgoing.try_recv().is_err());
    assert!(r.reached().is_empty());
    r.assert_attempt_waits(&attempt, CALENDAR);
    assert_eq!(r.both_files(), files);
    running.end();
    assert_eq!(
        reply(&mut outgoing, 7).await,
        saved_items(&[(CALENDAR, Some(false)), (REMINDERS, Some(false))])
    );
    let withdrawn = tokio::time::timeout(Duration::ZERO, attempt.withdrawn());
    assert!(withdrawn.await.is_ok());
}

#[tokio::test]
async fn an_overlong_batch_is_counted_except_when_it_turns_changes_on() {
    let r = rig(&[]);
    let mut items = Vec::new();
    for ability in LONG {
        let offer = call(
            &r.planes,
            CHOICES,
            json!({"agent_id": AGENT, "ability": ability}),
        )
        .await;
        items.push(json!({
            "ability": ability, "picks": {"apps": ["0"]},
            "reach_digest": offer["result"]["reach_digest"],
        }));
    }
    items.push(item(CALENDAR, &["live"], None));
    items.push(item(REMINDERS, &["live"], None));
    let ordinary = batch(&items);
    items[2]["changes"] = json!(true);

    let before = r.both_files();
    let refusal = refused(&r, batch(&items)).await;
    let max = refusal["detail"]["max"].as_u64().unwrap();
    let mut expected = invalid("/items", "invalid_value");
    expected["detail"]["max"] = json!(max);
    assert_eq!(refusal, expected);
    assert!((1..4).contains(&max));
    assert_eq!(r.both_files(), before);

    let reply = confirmed(&r, &ordinary, "Turn on 4 abilities for this Fonso", || ()).await;
    assert_eq!(reply["result"]["items"].as_array().unwrap().len(), 4);
    assert!(r.row(CALENDAR).is_some());
    assert!(r.row(REMINDERS).is_some());
}

#[tokio::test]
async fn an_unreadable_store_is_announced_and_its_text_is_never_cut() {
    let r = rig(&[(CALENDAR, &["live"], true)]);
    fs::write(r.changes_file(), b"unreadable").unwrap();
    // The opt-in can't be read, so changes are off and a missing member is fine.
    let calendar = item(CALENDAR, &["live"], None);
    let summary = format!("Turn on Calendar (read only) for this Fonso: “Work · 1”{NOTICE}");
    let single_save = single(calendar.clone());
    assert_eq!(
        confirmed(&r, &single_save, &summary, || ()).await,
        saved(false)
    );
    let (state, _) = r.reached().pop().unwrap();
    assert_eq!(state, StoreState::Unreadable { newer: false });
    fs::write(r.changes_file(), b"unreadable again").unwrap();

    // With the notice only the first title fits. Without it both would.
    let offer = call(
        &r.planes,
        CHOICES,
        json!({"agent_id": AGENT, "ability": LONG[0]}),
    )
    .await;
    let long = json!({
        "ability": LONG[0], "picks": {"apps": ["0"]},
        "reach_digest": offer["result"]["reach_digest"],
    });
    let mut too_long = invalid("/items", "invalid_value");
    too_long["detail"]["max"] = json!(1);
    let both = batch(&[long, calendar]);
    assert_eq!(refused(&r, both.clone()).await, too_long);

    // A repaired store is a different one from the one the person was told about.
    let reply = confirmed(&r, &single_save, &summary, || {
        fs::write(
            r.changes_file(),
            br#"{"format": 1, "highest_generation": 90, "opt_ins": [], "rules": []}"#,
        )
        .unwrap();
    })
    .await;
    assert_eq!(reply, refusal("ability_changed"));
    let summary = format!(
        "Turn on {:x<80} and Calendar (read only) for this Fonso",
        "Long title "
    );
    assert!(r.reached().is_empty());
    assert_eq!(
        confirmed(&r, &both, &summary, || ()).await,
        saved_items(&[(LONG[0], None), (CALENDAR, Some(false))])
    );
    let (state, items) = r.reached().pop().unwrap();
    assert_eq!((state, items.len()), (StoreState::Usable, 2));

    // A newer build's store can't take an opt-in, so nobody is asked.
    fs::write(r.changes_file(), br#"{"format": 99}"#).unwrap();
    let grants = r.both_files().0;
    let on = item(CALENDAR, &["live"], Some(true));
    assert_eq!(
        refused(&r, single(on)).await,
        refusal("changes_unavailable")
    );
    assert_eq!(r.both_files().0, grants);
    assert_eq!(r.both_files().1.unwrap(), br#"{"format": 99}"#);
}

#[tokio::test]
async fn a_save_without_these_abilities_never_uses_the_change_store() {
    let r = rig(&[(CALENDAR, &["live"], true)]);
    fs::write(r.changes_file(), b"unreadable").unwrap();
    let files = r.both_files();
    let offer = call(
        &r.planes,
        CHOICES,
        json!({"agent_id": AGENT, "ability": NOTES}),
    )
    .await;
    let notes = json!({
        "ability": NOTES, "picks": {"apps": ["0"]},
        "reach_digest": offer["result"]["reach_digest"],
    });
    let summary = "Turn on Notes for this Fonso";
    assert_eq!(
        confirmed(&r, &single(notes.clone()), summary, || ()).await,
        json!({"result": {"state": "granted"}})
    );
    assert_eq!(
        unasked(&r, &batch(&[notes])).await,
        json!({"result": {"items": [{"ability": NOTES, "state": "granted"}]}})
    );
    assert!(r.reached().is_empty());
    assert_eq!(r.both_files().1, files.1);
}
