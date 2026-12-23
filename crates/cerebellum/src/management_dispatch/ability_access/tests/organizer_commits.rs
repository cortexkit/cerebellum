//! How a save or removal of Calendar and Reminders access is written on a
//! computer that can change their items, and what is left when a step fails.

use super::grant_items::{notices, NOTES, REMINDERS};
use super::organizer_saves::{
    batch, confirmed, item, rig, saved, saved_grant, saved_items, single, unasked, Rig, CALENDAR,
};
use super::*;
use crate::ability_changes::{
    image::{Labels, Rule, StoredAbility},
    store::{
        mutations::RuleSaveError,
        withdrawals::{Attempt, ChangeHandoff},
        Store,
    },
    Phase, SaveError, Step,
};
use crate::ability_helper::change_turn::{Handoff, HandoffEnd};
use cerebellum_ability::changes::{
    approval::{RuleKey, SaveExpectation},
    target::{Caller, Sharing},
    Ability, Operation,
};

pub(super) const CALENDAR_ON: &str = "Turn on Calendar (read and change) for this Fonso";
pub(super) const CALENDAR_OFF: &str = "Turn on Calendar (read only) for this Fonso";
const BOTH_ON: &str =
    "Turn on Calendar (read and change) and Reminders (read and change) for this Fonso";
const NOTICE: &str = crate::organizer_wording::ALL_CHANGES_OFF;

impl Rig {
    /// Save a standing rule for editing events in the calendar "live".
    pub(super) fn save_calendar_rule(&self) -> Rule {
        self.try_calendar_rule().ok().unwrap()
    }

    fn try_calendar_rule(&self) -> Result<Rule, RuleSaveError> {
        let grant = self.row(CALENDAR).unwrap();
        let mut changes = self.changes.load(|| true).unwrap();
        let key = RuleKey::new(
            Caller {
                computer: "machine".into(),
                fonso: AGENT.into(),
            },
            Ability::Calendar,
            Operation::EventsEdit,
            "live".into(),
            changes.live_opt_in(&grant).unwrap().unwrap(),
            [("live".into(), Sharing::Unknown)].into(),
        );
        let labels = Labels {
            place: "A calendar".into(),
            account: "An account".into(),
        };
        let absent = SaveExpectation::Absent;
        changes.save_rule(&grant, "machine", &key, absent, labels, 10)
    }

    pub(super) fn calendar_rules(&self) -> Result<usize, SaveError> {
        let grant = self.row(CALENDAR).unwrap();
        let changes = self.changes.load(|| true).unwrap();
        let rules = changes.live_rules(&grant, "machine");
        rules.map(|rules| rules.len())
    }

    /// Whether a change would find that changes are on, that they are off, or
    /// that the store can't say, which refuses it with `changes_unavailable`.
    pub(super) fn on(&self, grant: &GrantRow) -> Result<bool, SaveError> {
        let changes = self.changes.load(|| true).unwrap();
        changes.live_opt_in(grant).map(|live| live.is_some())
    }

    pub(super) fn calendar_on(&self) -> Result<bool, SaveError> {
        self.on(&self.row(CALENDAR).unwrap())
    }

    /// Whether the change store has a row for this pair, live or dead.
    fn has_opt_in(&self, ability: StoredAbility) -> bool {
        let changes = self.changes.load(|| true).unwrap();
        let mut rows = changes.image().unwrap().opt_ins.iter();
        rows.any(|row| row.agent_id == AGENT && row.ability == ability)
    }

    fn hand_over(&self, ability: &str) -> ChangeHandoff {
        self.hand_over_under(ability, None)
    }

    /// Hand over a change that `rule` allows, or one the person approved.
    pub(super) fn hand_over_under(&self, ability: &str, rule: Option<&Rule>) -> ChangeHandoff {
        let attempt = self.begin_attempt(ability);
        let grant = self.row(ability);
        let changes = self.changes.load(|| true).unwrap();
        if let Some(rule) = rule {
            changes.rely_on_rule(&attempt, rule);
        }
        changes.hand_over(attempt, grant.as_ref()).ok().unwrap()
    }

    fn fail_grant_saves(&mut self) {
        let management = Arc::get_mut(&mut self.f.planes.management).unwrap();
        let grants = management.ability_grants.as_mut().unwrap();
        Arc::get_mut(grants).unwrap().fail_saves();
    }

    /// The computer starts again with what is on its disk.
    fn restart(&mut self) {
        self.changes = Arc::new(Store::open(self.f.home.path()));
        let machine = Some("machine".into());
        let grants = AbilityGrants::at_data_home_on(self.f.home.path(), machine, Platform::Linux)
            .with_organizer_changes(Some(self.changes.clone()));
        let management = Arc::get_mut(&mut self.f.planes.management).unwrap();
        management.ability_grants = Some(Arc::new(grants));
    }

    /// The highest generation in the change store, or none without a store.
    fn highest_generation(&self) -> Option<u64> {
        let changes = self.changes.load(|| true).unwrap();
        changes.image().map(|image| image.highest_generation)
    }

    /// The `changes` member of Calendar in the settings list.
    async fn listed(&self) -> Value {
        let reply = call(&self.planes, LIST, params(LIST)).await;
        reply["result"]["abilities"][0]["changes"].clone()
    }
}

pub(super) async fn is_withdrawn(attempt: &Attempt) -> bool {
    tokio::time::timeout(Duration::ZERO, attempt.withdrawn())
        .await
        .is_ok()
}

async fn notes(r: &Rig) -> Value {
    let params = json!({"agent_id": AGENT, "ability": NOTES});
    let offer = call(&r.planes, CHOICES, params).await;
    json!({
        "ability": NOTES, "picks": {"apps": ["0"]},
        "reach_digest": offer["result"]["reach_digest"],
    })
}

/// The reply says that the outcome is unknown, and never that changes are off.
fn assert_unknown(reply: &Value) {
    assert_eq!(
        reply,
        &json!({
            "outcome": "save_unconfirmed",
            "message": crate::organizer_wording::SAVE_UNCONFIRMED,
        })
    );
}

#[tokio::test]
async fn a_batch_writes_each_step_once_and_leaves_a_matching_item_alone() {
    let r = rig(&[
        (CALENDAR, &["live", "other"], true),
        (REMINDERS, &["live"], true),
    ]);
    r.save_calendar_rule();
    let kept = (r.row(CALENDAR), r.generation(CALENDAR));
    let old = r.generation(REMINDERS).unwrap();
    let waiting = [CALENDAR, REMINDERS].map(|ability| r.begin_attempt(ability));
    let writes = r.changes.write_count();
    // The same calendars in another order are the same picks.
    let params = batch(&[
        item(CALENDAR, &["other", "live"], Some(true)),
        notes(&r).await,
        item(REMINDERS, &["other"], Some(true)),
    ]);
    let summary = "Turn on Calendar (read and change), Notes and Reminders (read and change) \
        for this Fonso";
    assert_eq!(
        confirmed(&r, &params, summary, || ()).await,
        saved_items(&[
            (CALENDAR, Some(true)),
            (NOTES, None),
            (REMINDERS, Some(true)),
        ])
    );
    // One removal, one save of both grant rows, one new opt-in.
    assert_eq!(r.changes.write_count() - writes, 2);
    assert_eq!(r.store().save_count(), 1);

    assert_eq!((r.row(CALENDAR), r.generation(CALENDAR)), kept);
    assert_eq!(r.calendar_rules(), Ok(1));
    r.assert_attempt_waits(&waiting[0], CALENDAR);

    let reminders = r.row(REMINDERS).unwrap();
    assert_eq!(reminders.picks.stores[Token::Reminders.as_str()], ["other"]);
    assert!(r.generation(REMINDERS).unwrap() > old);
    assert!(is_withdrawn(&waiting[1]).await);
    let changed: Vec<_> = notices(&r)
        .into_iter()
        .map(|notice| notice["ability"].clone())
        .collect();
    assert_eq!(changed, [NOTES, REMINDERS]);
}

#[tokio::test]
async fn nothing_is_written_when_nothing_changes_or_nothing_has_to_be_removed() {
    let r = rig(&[(CALENDAR, &["live"], true)]);
    let files = r.both_files();
    let writes = r.changes.write_count();
    let same = single(item(CALENDAR, &["live"], Some(true)));
    assert_eq!(unasked(&r, &same).await, saved(true));
    assert_eq!(r.both_files(), files);
    assert_eq!(
        (r.changes.write_count(), r.store().save_count()),
        (writes, 0)
    );
    assert!(notices(&r).is_empty());

    // Without an old opt-in a reading-only save writes only the grant.
    let r = rig(&[(CALENDAR, &["live"], false)]);
    let reading = single(item(CALENDAR, &["other"], None));
    assert_eq!(
        confirmed(&r, &reading, CALENDAR_OFF, || ()).await,
        saved(false)
    );
    assert_eq!((r.changes.write_count(), r.store().save_count()), (0, 1));
    assert!(!r.changes_file().exists());
}

#[tokio::test]
async fn turning_changes_off_and_on_brings_back_neither_a_rule_nor_an_attempt() {
    let r = rig(&[(CALENDAR, &["live"], true)]);
    r.save_calendar_rule();
    let old = r.generation(CALENDAR).unwrap();
    let waiting = r.begin_attempt(CALENDAR);
    let off = single(item(CALENDAR, &["live"], Some(false)));
    assert_eq!(unasked(&r, &off).await, saved(false));
    assert_eq!(r.calendar_on(), Ok(false));
    assert!(!r.has_opt_in(StoredAbility::Calendar));
    let on = single(item(CALENDAR, &["live"], Some(true)));
    assert_eq!(confirmed(&r, &on, CALENDAR_ON, || ()).await, saved(true));
    assert!(r.generation(CALENDAR).unwrap() > old);
    assert_eq!(r.calendar_rules(), Ok(0));
    assert!(is_withdrawn(&waiting).await);
}

#[tokio::test]
async fn a_failed_removal_saves_nothing_and_refuses_changes_until_a_later_one() {
    for (step, phase) in [
        (Step::Pending, Phase::Before),
        (Step::Final, Phase::Sync),
        (Step::Cleanup, Phase::Before),
    ] {
        for in_batch in [false, true] {
            let r = rig(&[(CALENDAR, &["live"], true), (REMINDERS, &["live"], true)]);
            r.save_calendar_rule();
            let waiting = r.begin_attempt(CALENDAR);
            let grants = r.both_files().0;
            // While the disk fails, finishing the interrupted save fails too.
            r.changes
                .fail_at(&[(step, phase), (Step::Recheck, Phase::Sync)]);
            let off = item(CALENDAR, &["live"], Some(false));
            let summary =
                "Turn on Calendar (read only) and Reminders (read and change) for this Fonso";
            let params = if in_batch {
                batch(&[off, item(REMINDERS, &["other"], Some(true))])
            } else {
                single(off)
            };
            let reply = if in_batch {
                confirmed(&r, &params, summary, || ()).await
            } else {
                unasked(&r, &params).await
            };
            assert_unknown(&reply);
            assert_eq!(r.both_files().0, grants);
            assert_eq!(r.store().save_count(), 0);
            assert!(notices(&r).is_empty());

            // A change that a rule would allow is refused as well.
            let unavailable = Err(SaveError::Unavailable);
            assert_eq!(r.calendar_on(), unavailable, "{step:?}");
            assert_eq!(r.calendar_rules().err(), Some(SaveError::Unavailable));
            assert!(is_withdrawn(&waiting).await);
            assert_eq!(r.listed().await, false);

            r.changes.fail_at(&[]);
            assert_ne!(r.calendar_on(), Ok(true), "{step:?}");
            let repeated = if in_batch {
                confirmed(&r, &params, summary, || ()).await
            } else {
                unasked(&r, &params).await
            };
            assert!(repeated["result"].is_object());
            assert_eq!(r.calendar_on(), Ok(false));
        }
    }
}

#[tokio::test]
async fn an_unreadable_store_is_emptied_first_and_a_failure_refuses_every_change() {
    let other = saved_grant("other-agent", CALENDAR, &["live"]);
    let corrupt = |enabling: bool| {
        let r = rig(&[(CALENDAR, &["live"], true)]);
        let mut changes = r.changes.load(|| true).unwrap();
        changes.enable_grants(&[&other], 10).unwrap();
        drop(changes);
        // The primary can still be read, but not what an interrupted save left.
        let pending = r
            .changes_file()
            .with_file_name("ability-changes.json.pending");
        fs::write(pending, b"unreadable").unwrap();
        let save = single(item(CALENDAR, &["live"], Some(enabling)));
        let summary = if enabling { CALENDAR_ON } else { CALENDAR_OFF };
        (r, save, format!("{summary}{NOTICE}"))
    };
    for enabling in [false, true] {
        let (r, save, summary) = corrupt(enabling);
        assert_eq!(confirmed(&r, &save, &summary, || ()).await, saved(enabling));
        assert_eq!(r.calendar_on(), Ok(enabling));
        assert_eq!(r.on(&other), Ok(false));

        let (r, save, summary) = corrupt(enabling);
        let grants = r.both_files().0;
        r.changes.fail_at(&[(Step::Final, Phase::Before)]);
        assert_unknown(&confirmed(&r, &save, &summary, || ()).await);
        assert_eq!(r.both_files().0, grants);
        assert_eq!(r.calendar_on(), Err(SaveError::Unavailable));
        assert_eq!(r.on(&other), Err(SaveError::Unavailable));
        // The store is still unreadable, so it takes another save to empty it.
        r.changes.fail_at(&[]);
        assert_eq!(r.on(&other), Err(SaveError::Unavailable));
        assert_eq!(confirmed(&r, &save, &summary, || ()).await, saved(enabling));
        assert_eq!(r.on(&other), Ok(false));
    }
}

#[tokio::test]
async fn a_store_still_recovering_refuses_a_save_like_a_failed_removal() {
    let r = rig(&[(CALENDAR, &["live"], true)]);
    let primary = fs::read(r.changes_file()).unwrap();
    let pending = r
        .changes_file()
        .with_file_name("ability-changes.json.pending");
    fs::write(pending, &primary).unwrap();
    r.changes.fail_at(&[(Step::Recovery, Phase::Before)]);
    let off = single(item(CALENDAR, &["live"], Some(false)));
    assert_unknown(&unasked(&r, &off).await);
    assert_eq!(r.store().save_count(), 0);

    // The finished recovery still holds the opt-in this save had to remove.
    r.changes.fail_at(&[]);
    assert_eq!(r.calendar_on(), Err(SaveError::Unavailable));
    assert_eq!(unasked(&r, &off).await, saved(false));
    assert_eq!(r.calendar_on(), Ok(false));
}

#[tokio::test]
async fn a_failed_grant_save_is_reported_as_today_and_leaves_changes_off() {
    let mut r = rig(&[(CALENDAR, &["live"], true), (REMINDERS, &["live"], true)]);
    let kept = r.generation(REMINDERS);
    let row = r.row(CALENDAR);
    r.fail_grant_saves();
    let params = batch(&[
        item(CALENDAR, &["other"], Some(true)),
        item(REMINDERS, &["live"], Some(true)),
    ]);
    assert_eq!(
        confirmed(&r, &params, BOTH_ON, || ()).await,
        refusal("ability_grants_unavailable")
    );
    assert_eq!(r.row(CALENDAR), row);
    assert_eq!(r.calendar_on(), Ok(false));
    assert!(!r.has_opt_in(StoredAbility::Calendar));
    // The matching item keeps its opt-in although the rest failed.
    assert_eq!(r.generation(REMINDERS), kept);
    assert!(notices(&r).is_empty());
}

#[tokio::test]
async fn a_failed_opt_in_is_reported_as_off_only_when_it_is_proven_absent() {
    for (faults, proven) in [
        (&[(Step::Final, Phase::Before)][..], true),
        (&[(Step::Pending, Phase::Before)][..], true),
        // The interrupted save can be finished at once, without the opt-in.
        (&[(Step::Cleanup, Phase::Sync)][..], true),
        (
            &[(Step::Cleanup, Phase::Sync), (Step::Recheck, Phase::Sync)][..],
            false,
        ),
    ] {
        // Neither item has an opt-in to remove, so only step 3 can fail.
        let r = rig(&[(CALENDAR, &["live"], false), (REMINDERS, &["live"], true)]);
        let kept = r.generation(REMINDERS);
        r.changes.fail_at(faults);
        let params = batch(&[
            item(CALENDAR, &["other"], Some(true)),
            item(REMINDERS, &["live"], Some(true)),
        ]);
        let reply = confirmed(&r, &params, BOTH_ON, || ()).await;
        if proven {
            assert_eq!(
                reply,
                saved_items(&[(CALENDAR, Some(false)), (REMINDERS, Some(true))])
            );
            assert_eq!(r.calendar_on(), Ok(false));
        } else {
            assert_unknown(&reply);
            assert_eq!(r.calendar_on(), Err(SaveError::Unavailable));
            r.changes.fail_at(&[]);
            assert_eq!(r.calendar_on(), Ok(false));
        }
        // The access itself is saved either way.
        let row = r.row(CALENDAR).unwrap();
        assert_eq!(row.picks.stores[Token::Calendar.as_str()], ["other"]);
        assert_eq!(notices(&r).len(), 1);
        assert_eq!(r.generation(REMINDERS), kept);
        assert_eq!(r.listed().await, false);
    }

    let r = rig(&[]);
    r.changes.fail_at(&[(Step::Final, Phase::Before)]);
    let on = single(item(CALENDAR, &["live"], Some(true)));
    assert_eq!(confirmed(&r, &on, CALENDAR_ON, || ()).await, saved(false));
}

/// End the handoff once `withdrawn` holds, which needs the store locks. So the
/// request can't be holding them while it waits.
async fn end_after(handoff: ChangeHandoff, end: HandoffEnd, withdrawn: impl Fn() -> bool) {
    tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        while !withdrawn() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    handoff.ended(end);
}

#[tokio::test]
async fn a_change_already_handed_over_only_makes_the_reply_unconfirmed() {
    let unconfirmed = crate::ability_changes::store::withdrawals::unconfirmed_withdrawal;
    let off = single(item(CALENDAR, &["live"], Some(false)));
    let other_picks = single(item(CALENDAR, &["other"], Some(true)));
    for (end, confirms) in [(HandoffEnd::Done, true), (HandoffEnd::Uncertain, false)] {
        for (params, on) in [(&off, false), (&other_picks, true)] {
            let r = rig(&[(CALENDAR, &["live"], true)]);
            let old = r.generation(CALENDAR);
            let handoff = r.hand_over(CALENDAR);
            let save = async {
                if on {
                    confirmed(&r, params, CALENDAR_ON, || ()).await
                } else {
                    unasked(&r, params).await
                }
            };
            let (reply, ()) = tokio::join!(
                save,
                end_after(handoff, end, || {
                    r.store().save_count() == 1 && r.generation(CALENDAR).is_some() == on
                })
            );
            let expected = if confirms { saved(on) } else { unconfirmed() };
            assert_eq!(reply, expected);
            assert_eq!(r.calendar_on(), Ok(on));
            assert_ne!(r.generation(CALENDAR), old);
            assert_eq!(notices(&r).len(), 1);
        }
        let r = rig(&[(CALENDAR, &["live"], true)]);
        let handoff = r.hand_over(CALENDAR);
        let (reply, ()) = tokio::join!(
            call(&r.planes, REVOKE, params(REVOKE)),
            end_after(handoff, end, || r.row(CALENDAR).is_none())
        );
        let expected = if confirms { removed() } else { unconfirmed() };
        assert_eq!(reply, expected);
        assert_eq!(notices(&r).len(), 1);
    }

    // One that is still running after the wait.
    let r = rig(&[(CALENDAR, &["live"], true)]);
    let _running = r.hand_over(CALENDAR);
    assert_eq!(unasked(&r, &off).await, unconfirmed());
    assert_eq!(r.calendar_on(), Ok(false));
}

fn removed() -> Value {
    json!({"result": {"state": "none"}})
}

#[tokio::test]
async fn removing_a_grant_goes_ahead_whatever_the_change_store_allows() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        Works,
        Fails,
        Unreadable,
    }
    for case in [Case::Works, Case::Fails, Case::Unreadable] {
        let r = rig(&[(CALENDAR, &["live"], true), (REMINDERS, &["live"], true)]);
        let old = r.row(CALENDAR).unwrap();
        let waiting = [CALENDAR, REMINDERS].map(|ability| r.begin_attempt(ability));
        match case {
            Case::Works => (),
            Case::Fails => r.changes.fail_at(&[(Step::Pending, Phase::Before)]),
            Case::Unreadable => fs::write(r.changes_file(), b"unreadable").unwrap(),
        }
        let file = r.both_files().1;
        assert_eq!(call(&r.planes, REVOKE, params(REVOKE)).await, removed());
        assert!(r.row(CALENDAR).is_none(), "{case:?}");
        assert_eq!(notices(&r).len(), 1);
        assert!(is_withdrawn(&waiting[0]).await, "{case:?}");
        assert!(!is_withdrawn(&waiting[1]).await, "{case:?}");
        if case != Case::Works {
            // The store wasn't edited, and above all not emptied.
            assert_eq!(r.both_files().1, file);
        }
        if case == Case::Unreadable {
            continue;
        }
        r.changes.fail_at(&[]);
        assert_eq!(r.has_opt_in(StoredAbility::Calendar), case == Case::Fails);
        r.assert_attempt_waits(&waiting[1], REMINDERS);

        // The next grant first clears what is left, even for reading only.
        let reading = single(item(CALENDAR, &["live"], Some(false)));
        assert_eq!(
            confirmed(&r, &reading, CALENDAR_OFF, || ()).await,
            saved(false)
        );
        assert!(!r.has_opt_in(StoredAbility::Calendar));
        assert_eq!(r.on(&old), Ok(false), "{case:?}");
        assert_eq!(r.calendar_on(), Ok(false));
    }
}

#[tokio::test]
async fn a_stopped_removal_voids_the_opt_in_without_writing_the_change_store() {
    let r = rig(&[(CALENDAR, &["live"], true)]);
    let waiting = r.begin_attempt(CALENDAR);
    let writes = r.changes.write_count();
    let (removed, drain) = r.store().revoke_with_changes(
        AGENT,
        CALENDAR,
        || false,
        || r.store().revoke(AGENT, CALENDAR),
    );
    assert!(removed.unwrap().unwrap().row_removed);
    drop(drain);
    assert!(is_withdrawn(&waiting).await);
    assert_eq!(r.changes.write_count(), writes);
    assert!(r.has_opt_in(StoredAbility::Calendar));
}

/// The points at which a save of the change store can be interrupted, in the
/// order it reaches them. The computer then stops, so nothing finishes the
/// save before it starts again.
const CRASHES: [(Step, Phase); 6] = [
    (Step::Pending, Phase::Before),
    (Step::Pending, Phase::Sync),
    (Step::Final, Phase::Before),
    (Step::Final, Phase::Sync),
    (Step::Cleanup, Phase::Before),
    (Step::Cleanup, Phase::Sync),
];

#[tokio::test]
async fn a_crash_during_a_settings_save_leaves_the_stricter_state_after_a_restart() {
    let off = single(item(CALENDAR, &["live"], Some(false)));
    let fewer = single(item(CALENDAR, &["live"], Some(true)));
    for crash in CRASHES {
        // These saves first remove the old opt-in with its rule. The grant is
        // written only after that.
        for params in [&off, &fewer] {
            let mut r = rig(&[(CALENDAR, &["live", "other"], true)]);
            r.save_calendar_rule();
            let (row, highest) = (r.row(CALENDAR), r.highest_generation());
            r.changes.fail_at(&[crash, (Step::Recheck, Phase::Sync)]);
            assert_unknown(&unasked(&r, params).await);
            r.restart();
            let kept = crash == CRASHES[0];
            assert_eq!(r.calendar_on(), Ok(kept), "{crash:?}");
            assert_eq!(r.calendar_rules(), Ok(usize::from(kept)), "{crash:?}");
            assert_eq!(r.row(CALENDAR), row, "{crash:?}");
            assert!(r.highest_generation() >= highest, "{crash:?}");
        }

        // This one has nothing to remove. It writes the grant, then the opt-in.
        let mut r = rig(&[(CALENDAR, &["other"], true)]);
        assert_eq!(
            unasked(&r, &single(item(CALENDAR, &["other"], Some(false)))).await,
            saved(false)
        );
        let highest = r.highest_generation();
        r.changes.fail_at(&[crash, (Step::Recheck, Phase::Sync)]);
        confirmed(&r, &fewer, CALENDAR_ON, || ()).await;
        r.restart();
        let row = r.row(CALENDAR).unwrap();
        assert_eq!(row.picks.stores[Token::Calendar.as_str()], ["live"]);
        // Everything was written at the last point, as the person confirmed.
        let written = crash == CRASHES[5];
        assert_eq!(r.calendar_on(), Ok(written), "{crash:?}");
        assert!(r.highest_generation() >= highest, "{crash:?}");

        // A later opt-in gets a generation above every earlier one.
        let highest = r.highest_generation();
        assert_eq!(unasked(&r, &off).await, saved(false));
        assert_eq!(confirmed(&r, &fewer, CALENDAR_ON, || ()).await, saved(true));
        assert!(r.generation(CALENDAR) > highest, "{crash:?}");
        assert_eq!(r.calendar_rules(), Ok(0));
    }
}

#[tokio::test]
async fn a_crash_between_the_opt_in_and_the_grant_leaves_changes_off_after_a_restart() {
    for (places, on) in [(&["live"], false), (&["live"], true)] {
        let mut r = rig(&[(CALENDAR, &["live", "other"], true)]);
        r.save_calendar_rule();
        let (row, highest) = (r.row(CALENDAR), r.highest_generation());
        r.fail_grant_saves();
        let params = single(item(CALENDAR, places, Some(on)));
        assert_eq!(
            unasked(&r, &params).await,
            refusal("ability_grants_unavailable")
        );
        r.restart();
        assert_eq!(r.row(CALENDAR), row);
        assert_eq!(r.calendar_on(), Ok(false));
        assert_eq!(r.calendar_rules(), Ok(0));
        assert!(r.highest_generation() >= highest);
    }
}

#[tokio::test]
async fn a_crash_while_a_standing_approval_is_saved_or_removed_never_adds_one() {
    for crash in CRASHES {
        for removes in [false, true] {
            let mut r = rig(&[(CALENDAR, &["live"], true)]);
            let rule = removes.then(|| r.save_calendar_rule());
            let highest = r.highest_generation();
            r.changes.fail_at(&[crash, (Step::Recheck, Phase::Sync)]);
            let failed = if let Some(rule) = &rule {
                let mut changes = r.changes.load(|| true).unwrap();
                changes.remove_rule(&rule.id, |_| {}).is_err()
            } else {
                r.try_calendar_rule().is_err()
            };
            assert!(failed, "{crash:?}");
            r.restart();
            let rules = match (removes, crash) {
                // Nothing was written.
                (true, (Step::Pending, Phase::Before)) => 1,
                // Everything was.
                (false, (Step::Cleanup, Phase::Sync)) => 1,
                _ => 0,
            };
            let case = format!("{crash:?}, removes: {removes}");
            assert_eq!(r.calendar_rules(), Ok(rules), "{case}");
            assert_eq!(r.calendar_on(), Ok(true), "{case}");
            assert!(r.highest_generation() >= highest, "{case}");
        }
    }
}

#[tokio::test]
async fn a_lost_store_revives_nothing_even_if_the_old_file_comes_back() {
    let on = single(item(CALENDAR, &["live"], Some(true)));
    let summary = format!("{CALENDAR_ON}{NOTICE}");
    // The file is lost alone, or together with its format floor.
    for whole_folder in [false, true] {
        let mut r = rig(&[(CALENDAR, &["live"], true)]);
        r.save_calendar_rule();
        let file = r.changes_file();
        let old = fs::read(&file).unwrap();
        if whole_folder {
            fs::remove_dir_all(file.parent().unwrap()).unwrap();
        } else {
            fs::remove_file(&file).unwrap();
        }
        r.restart();
        assert_eq!(r.listed().await, false);
        assert_ne!(r.calendar_on(), Ok(true));

        let summary = if whole_folder { CALENDAR_ON } else { &summary };
        assert_eq!(confirmed(&r, &on, summary, || ()).await, saved(true));
        assert_eq!(r.calendar_rules(), Ok(0));

        // The grant is a new one, so the old opt-in belongs to nothing.
        fs::write(&file, old).unwrap();
        r.restart();
        assert_eq!(r.calendar_on(), Ok(false));
        assert_eq!(r.calendar_rules(), Ok(0));
    }
}
