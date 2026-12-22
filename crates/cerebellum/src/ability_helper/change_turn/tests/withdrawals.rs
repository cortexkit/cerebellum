//! Withdrawals against changes that wait, run or have ended with the fake
//! helper.

use cerebellum_ability::changes::{
    approval::{RuleKey, SaveExpectation},
    target::{Caller, Sharing},
    Ability, Operation,
};
use tokio::time::timeout;

use super::*;
use crate::{
    ability_changes::{
        image::{Labels, Rule},
        store::withdrawals::{
            unconfirmed_withdrawal, Attempt, AttemptRefusal, ChangeHandoff, Drain, Settlement,
        },
    },
    ability_grants::GrantRow,
};

const COMPUTER: &str = "test-computer";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Withdrawal {
    /// Turning changes off or changing the picks: a new grant row.
    Save,
    /// Removing the grant.
    Grant,
    /// Removing the first of the two standing rules.
    Rule,
    /// Emptying the store, whatever the request was.
    Everything,
}

const ALL: [Withdrawal; 4] = [
    Withdrawal::Save,
    Withdrawal::Grant,
    Withdrawal::Rule,
    Withdrawal::Everything,
];

/// Two Fonsos with changes on. Withdrawals are aimed at `lin`'s reminders.
struct Permissions {
    _home: ScratchDir,
    store: Store,
    lin: GrantRow,
    lin_calendar: GrantRow,
    sam: GrantRow,
    rules: [Rule; 2],
}

impl Permissions {
    fn new() -> Self {
        let home = ScratchDir::new("organizer-change-withdrawals");
        let store = Store::open(&home);
        let lin = grant("lin", "reminders");
        let lin_calendar = grant("lin", "calendar");
        let sam = grant("sam", "reminders");
        store
            .load(|| true)
            .unwrap()
            .enable_grants(&[&lin, &lin_calendar, &sam], 10)
            .unwrap();
        let rules = ["home", "work"].map(|place| save_rule(&store, &lin, place));
        Self {
            _home: home,
            store,
            lin,
            lin_calendar,
            sam,
            rules,
        }
    }

    fn begin(&self, grant: &GrantRow, rule: Option<&Rule>) -> Attempt {
        let store = self.store.load(|| true).unwrap();
        let attempt = store.begin_attempt(grant).unwrap().unwrap();
        if let Some(rule) = rule {
            store.rely_on_rule(&attempt, rule);
        }
        attempt
    }

    /// One attempt of each kind, with the withdrawals that cover it.
    fn attempts(&self) -> [(&GrantRow, Attempt, &'static [Withdrawal]); 5] {
        use Withdrawal::{Everything, Grant, Rule, Save};
        [
            // The person is asked about this one.
            (
                &self.lin,
                self.begin(&self.lin, None),
                &[Save, Grant, Everything],
            ),
            (
                &self.lin,
                self.begin(&self.lin, Some(&self.rules[0])),
                &[Save, Grant, Rule, Everything],
            ),
            (
                &self.lin,
                self.begin(&self.lin, Some(&self.rules[1])),
                &[Save, Grant, Everything],
            ),
            (
                &self.lin_calendar,
                self.begin(&self.lin_calendar, None),
                &[Everything],
            ),
            (&self.sam, self.begin(&self.sam, None), &[Everything]),
        ]
    }

    fn withdraw(&self, withdrawal: Withdrawal) -> Drain {
        let mut store = self.store.load(|| true).unwrap();
        let pairs = [("lin", StoredAbility::Reminders)];
        let kind = match withdrawal {
            Withdrawal::Save => GrantMutation::Replace,
            Withdrawal::Grant => GrantMutation::Revoke,
            Withdrawal::Rule => {
                store.remove_rule(&self.rules[0].id, |_| {}).unwrap();
                return store.into_drain();
            }
            Withdrawal::Everything => {
                store.empty(|| {}).unwrap();
                return store.into_drain();
            }
        };
        store
            .with_grant_mutation(&pairs, kind, || {}, || ())
            .unwrap();
        store.into_drain()
    }

    /// Give back at once exactly what the withdrawal took away.
    fn restore(&self, withdrawal: Withdrawal) {
        if withdrawal == Withdrawal::Rule {
            save_rule(&self.store, &self.lin, "home");
            return;
        }
        let mut store = self.store.load(|| true).unwrap();
        store.enable_grants(&[&self.lin], 10).unwrap();
        if withdrawal == Withdrawal::Everything {
            store
                .enable_grants(&[&self.lin_calendar, &self.sam], 10)
                .unwrap();
        }
    }

    fn hand_over(
        &self,
        grant: &GrantRow,
        attempt: Attempt,
    ) -> Result<ChangeHandoff, AttemptRefusal> {
        let store = self.store.load(|| true).unwrap();
        store.hand_over(attempt, Some(grant))
    }
}

fn grant(agent: &str, ability: &str) -> GrantRow {
    serde_json::from_value(json!({
        "agent_id": agent,
        "ability": format!("@cortexkit/ability-{ability}"),
        "reach": {"apps": [], "sites": [], "stores": [ability]},
        "picks": {"apps": [], "sites": [], "stores": {ability: ["home", "work"]}},
        "reach_digest": "sha256:test-reach",
        "acts_allowed": false,
        "granted_at_ms": 20,
        "machine_uuid": COMPUTER,
    }))
    .unwrap()
}

fn save_rule(store: &Store, grant: &GrantRow, place: &str) -> Rule {
    let mut store = store.load(|| true).unwrap();
    let key = RuleKey::new(
        Caller {
            computer: COMPUTER.into(),
            fonso: grant.agent_id.clone(),
        },
        Ability::Reminders,
        Operation::RemindersComplete,
        place.into(),
        store.live_opt_in(grant).unwrap().unwrap(),
        [(place.to_owned(), Sharing::Unknown)].into(),
    );
    let labels = Labels {
        place: place.into(),
        account: "An account".into(),
    };
    store
        .save_rule(grant, COMPUTER, &key, SaveExpectation::Absent, labels, 10)
        .unwrap()
}

async fn is_withdrawn(attempt: &Attempt) -> bool {
    timeout(Duration::ZERO, attempt.withdrawn()).await.is_ok()
}

impl Host {
    async fn change(
        &self,
        permissions: &Permissions,
        grant: &GrantRow,
        attempt: Attempt,
    ) -> Result<ApplyOutcome, NotSent<AttemptRefusal>> {
        let session = self.session().await;
        session
            .apply(apply_frame(), async {
                permissions.hand_over(grant, attempt)
            })
            .await
    }
}

/// The result of the wait and how long it took.
async fn timed(drain: Drain) -> (Settlement, u64) {
    let before = Instant::now();
    let settlement = drain.wait().await;
    (settlement, (Instant::now() - before).as_millis() as u64)
}

#[tokio::test(start_paused = true)]
async fn before_the_handoff_a_withdrawal_refuses_what_it_covers_even_after_reenabling() {
    let host = Host::running().await;
    let mut sent = 0;
    for withdrawal in ALL {
        let permissions = Permissions::new();
        let attempts = permissions.attempts();
        for (_, attempt, _) in &attempts {
            assert!(!is_withdrawn(attempt).await);
        }
        let drain = permissions.withdraw(withdrawal);
        assert_eq!(timed(drain).await, (Settlement::Settled, 0));
        permissions.restore(withdrawal);

        for (index, (grant, attempt, covered_by)) in attempts.into_iter().enumerate() {
            let name = format!("{withdrawal:?}, attempt {index}");
            let covered = covered_by.contains(&withdrawal);
            assert_eq!(is_withdrawn(&attempt).await, covered, "{name}");
            let outcome = host.change(&permissions, grant, attempt).await;
            if covered {
                let refused = NotSent::Commit(AttemptRefusal::Withdrawn);
                assert_eq!(outcome, Err(refused), "{name}");
            } else {
                assert_eq!(outcome, Ok(is_done()), "{name}");
                sent += 1;
            }
        }
        // What was turned on again works for a change that starts now.
        let attempt = permissions.begin(&permissions.lin, None);
        let outcome = host.change(&permissions, &permissions.lin, attempt).await;
        assert_eq!(outcome, Ok(is_done()));
        sent += 1;
    }
    assert_eq!(host.fake.count("apply"), sent);
}

#[tokio::test(start_paused = true)]
async fn after_the_handoff_a_withdrawal_is_saved_and_waits_once_for_a_known_end() {
    use Settlement::{Settled, Unsettled};
    let refused = json!({"status": "refused", "code": "not_saved"});
    let unknown = json!({"status": "unknown"});
    for (reply, replies_after, outcome, waited) in [
        (done(), 300, is_done(), (Settled, 300)),
        (
            refused,
            300,
            ApplyOutcome::Refused(ChangeRefusal::NotSaved),
            (Settled, 300),
        ),
        (unknown, 300, ApplyOutcome::Uncertain, (Unsettled, 300)),
        // The change still reports its own result.
        (done(), 900, is_done(), (Unsettled, 700)),
    ] {
        let host = Host::running().await;
        *host.fake.on_apply.lock().unwrap() = OnApply::Reply(reply);
        host.fake.reply_released.send_replace(false);
        let permissions = Permissions::new();
        let attempt = permissions.begin(&permissions.lin, Some(&permissions.rules[0]));
        let (changed, ()) = tokio::join!(
            host.change(&permissions, &permissions.lin, attempt),
            async {
                settle().await;
                assert_eq!(host.fake.count("apply"), 1);
                // Each withdrawal that waits for it gets the result.
                let [rule, save, everything] =
                    [Withdrawal::Rule, Withdrawal::Save, Withdrawal::Everything]
                        .map(|withdrawal| permissions.withdraw(withdrawal));
                // The store is free, and the withdrawal is already saved.
                let store = permissions.store.load(|| true).unwrap();
                assert!(store.live_opt_in(&permissions.lin).unwrap().is_none());
                drop(store);
                let release = async {
                    sleep(Duration::from_millis(replies_after)).await;
                    host.fake.reply_released.send_replace(true);
                };
                let (rule, save, everything, ()) =
                    tokio::join!(timed(rule), timed(save), timed(everything), release);
                assert_eq!([rule, save, everything], [waited; 3]);
            }
        );
        assert_eq!(changed, Ok(outcome));
        settle().await;
        let later = permissions.withdraw(Withdrawal::Grant);
        assert_eq!(timed(later).await, (Settled, 0));
    }
}

#[tokio::test(start_paused = true)]
async fn a_change_with_an_unknown_result_is_waited_for_until_its_helper_has_exited() {
    let host = Host::running().await;
    host.fake.dies_when_killed.send_replace(false);
    *host.fake.on_apply.lock().unwrap() = OnApply::Reply(json!({"status": "unknown"}));
    let permissions = Permissions::new();
    let attempt = permissions.begin(&permissions.lin, None);
    let outcome = host.change(&permissions, &permissions.lin, attempt).await;
    assert_eq!(outcome, Ok(ApplyOutcome::Uncertain));

    // Long after the call was answered, the helper may still be saving.
    sleep(Duration::from_secs(60)).await;
    for withdrawal in [Withdrawal::Save, Withdrawal::Grant] {
        let drain = permissions.withdraw(withdrawal);
        assert_eq!(timed(drain).await, (Settlement::Unsettled, 700));
    }
    host.fake.exit.send_replace(1);
    settle().await;
    let drain = permissions.withdraw(Withdrawal::Grant);
    assert_eq!(timed(drain).await, (Settlement::Settled, 0));
}

#[tokio::test(start_paused = true)]
async fn a_withdrawal_waits_only_for_the_changes_it_covers() {
    for withdrawal in ALL {
        // Leave out one covered change at a time, and then none.
        for unfinished in 0..=5 {
            let permissions = Permissions::new();
            let mut running: Vec<_> = permissions
                .attempts()
                .into_iter()
                .map(|(grant, attempt, covered_by)| {
                    let handoff = permissions.hand_over(grant, attempt).unwrap();
                    (Some(handoff), covered_by.contains(&withdrawal))
                })
                .collect();
            let drain = permissions.withdraw(withdrawal);
            let mut expected = (Settlement::Settled, 0);
            for (index, (handoff, covered)) in running.iter_mut().enumerate() {
                if !*covered {
                    continue;
                }
                if index == unfinished {
                    expected = (Settlement::Unsettled, 700);
                } else {
                    handoff.take().unwrap().ended(HandoffEnd::Done);
                }
            }
            let name = format!("{withdrawal:?}, unfinished {unfinished}");
            assert_eq!(timed(drain).await, expected, "{name}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn one_save_waits_once_and_a_repeated_rule_removal_waits_again() {
    let permissions = Permissions::new();
    let hand_over = |grant, rule| {
        let attempt = permissions.begin(grant, rule);
        permissions.hand_over(grant, attempt).unwrap()
    };
    let by_rule = hand_over(&permissions.lin, Some(&permissions.rules[0]));
    let calendar = hand_over(&permissions.lin_calendar, None);

    assert_eq!(
        timed(permissions.withdraw(Withdrawal::Rule)).await,
        (Settlement::Unsettled, 700)
    );
    // The rule is gone, but the change it allowed is still running.
    assert_eq!(
        timed(permissions.withdraw(Withdrawal::Rule)).await,
        (Settlement::Unsettled, 700)
    );

    let mut store = permissions.store.load(|| true).unwrap();
    let batch = [
        ("lin", StoredAbility::Reminders),
        ("lin", StoredAbility::Calendar),
    ];
    store
        .with_grant_mutation(&batch, GrantMutation::Replace, || {}, || ())
        .unwrap();
    let drain = store.into_drain();
    // The time counts from the wait, not from the save.
    sleep(Duration::from_secs(1)).await;
    assert_eq!(timed(drain).await, (Settlement::Unsettled, 700));

    // A handoff that never reaches the helper changed nothing.
    let drain = permissions.withdraw(Withdrawal::Everything);
    drop(by_rule);
    calendar.ended(HandoffEnd::Refused);
    assert_eq!(timed(drain).await, (Settlement::Settled, 0));
}

/// Approvals drops a message that is too long or holds control characters.
#[test]
fn the_unconfirmed_reply_says_that_a_change_may_still_be_saved() {
    let reply = unconfirmed_withdrawal();
    assert_eq!(reply["outcome"], "save_unconfirmed");
    let message = reply["message"].as_str().unwrap();
    assert!(message.contains("one change already handed over"));
    assert!(message.contains("may still be saved"));
    assert!(message.chars().count() <= 200);
    assert!(message.is_ascii() && !message.contains(|c: char| c.is_control()));
}
