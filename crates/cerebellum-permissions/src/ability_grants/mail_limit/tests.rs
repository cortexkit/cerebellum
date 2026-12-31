use std::{
    sync::mpsc,
    task::{Context, Waker},
    thread,
    time::Duration,
};

use serde_json::{json, Value};

use super::*;
use crate::ability_grants::{turn_on::AbilityVersion, GrantRow, InvocationGuard, Stamp};

const A: &str = "synthetic-a";
const B: &str = "synthetic-b";
const WAIT: Duration = Duration::from_secs(3);
const UNKNOWN: GuardRefusal = GuardRefusal::MailLimitUnknown { retryable: true };

fn revision(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn reach(stores: &[&str], apps: Value) -> Reach {
    serde_json::from_value(json!({"apps": apps, "sites": [], "stores": stores})).unwrap()
}

fn package_version(reach: &Reach) -> AbilityVersion {
    use cerebellum_ability::package::load_bytes;

    let manifest = json!({
        "format": "ck-ability/1", "version": "1.0.0", "title": "Calendar",
        "name": "@synthetic/ability-calendar", "platforms": ["macos"],
        "reach": reach,
        "operations": [{
            "name": "calendar.read", "title": "Read", "summary": "Read a fixture.", "acts": false,
            "input": {"type": "object", "properties": {}, "required": [], "additionalProperties": false},
            "output": {"type": "object", "properties": {}, "required": [], "additionalProperties": false}
        }]
    });
    AbilityVersion::from_package(
        &load_bytes(&serde_json::to_vec(&manifest).unwrap(), vec![0]).unwrap(),
    )
}

#[test]
fn g1_classifies_reach_not_title_or_picks() {
    use cerebellum_ability::package::{builtin_mail_drafts_manifest, parse_builtin, HOST_BUILTINS};

    let mail = Token::Mail.as_str();
    let calendar = Token::Calendar.as_str();
    let app = |id| json!([{"title": "Calendar", "macos": {"bundle_id": id}}]);
    let mut site = reach(&[], json!([]));
    site.sites.push("https://example.invalid".into());
    for (reach, expected) in [
        (reach(&[mail], json!([])), true),
        (reach(&[], app("com.apple.mail")), true),
        (reach(&[], app("COM.apple.MaiL")), true),
        (reach(&[calendar, mail], json!([])), true),
        (reach(&[calendar], json!([])), false),
        (reach(&[], app("com.apple.iCal")), false),
        (site, false),
    ] {
        let version = package_version(&reach);
        assert_eq!(broad(&version.reach), expected, "{:?}", version.reach);
    }
    assert!(!broad(&reach(&["cap/Mail.read@1", "mail"], json!([]))));
    let drafts = parse_builtin(builtin_mail_drafts_manifest()).unwrap();
    let mut command = AbilityVersion::from_package(&drafts).reach;
    assert!(broad(&command));
    for command in &mut command.app_commands {
        command.app.make_ascii_uppercase();
    }
    assert!(!broad(&command));

    let address = HOST_BUILTINS
        .iter()
        .find(|builtin| builtin.name == "@cortexkit/ability-mail-address")
        .unwrap();
    let address = parse_builtin(address.manifest).unwrap();
    assert!(broad(&AbilityVersion::from_package(&address).reach));
}

pub(super) fn row(owner: &str, mail: bool) -> (GrantRow, AbilityVersion) {
    let address = if owner == A {
        "a@example.invalid"
    } else {
        "b@example.invalid"
    };
    let mut row = GrantRow::for_mail_address(owner, address, "synthetic-machine");
    if !mail {
        row.ability = "@synthetic/ability-calendar".into();
        row.reach.mail_address = false;
        row.picks.mail_address = None;
    }
    let version = AbilityVersion {
        ability: row.ability.clone(),
        reach_digest: row.reach_digest.clone(),
        reach: row.reach.clone(),
        acts: true,
    };
    (row, version)
}

fn bound(store: &Arc<AbilityGrants>, owner: &str, mail: bool) -> Arc<InvocationGuard> {
    let (row, version) = row(owner, mail);
    store
        .compare_and_write(row.clone(), Stamp::default())
        .unwrap()
        .unwrap();
    let stamp = store.snapshot(owner, &row.ability).unwrap().stamp;
    InvocationGuard::bind(store, &row, stamp, version, None, None).unwrap()
}

#[test]
fn mail_command_k6_a_retained_guard_releases_only_after_native_work_and_the_record() {
    for record_first in [false, true] {
        let store = Arc::new(AbilityGrants::in_memory());
        for owner in [A, B] {
            store.enable_unrestricted_mail_fixture(owner);
        }
        let command = bound(&store, A, true);
        let reader = bound(&store, B, true);
        let call = command.mail_call().unwrap().recorded();
        let ordinary_call = reader.mail_call().unwrap().recorded();
        let native = command.command_mail_lifetime(true).unwrap();
        if record_first {
            call.command_record_finished(true);
            assert_eq!(call.flights_for_test(), 1);
            assert!(command.reserve_source().is_ok());
            drop(native);
        } else {
            drop(native);
            assert_eq!(call.flights_for_test(), 1);
            call.command_record_finished(false);
        }
        assert_eq!(call.flights_for_test(), 0);
        assert_eq!(
            command.reserve_source().err(),
            Some(GuardRefusal::Ended("withdrawn"))
        );
        assert_eq!(ordinary_call.flights_for_test(), 1);
        assert!(reader.reserve_source().is_ok());
        drop(reader);
        assert_eq!(ordinary_call.flights_for_test(), 0);
    }
}

#[tokio::test]
async fn g2_limit_orders_source_reply_and_command_at_the_store_lock() {
    for step in ["source", "reply", "command"] {
        for limit_first in [true, false] {
            let store = Arc::new(AbilityGrants::in_memory());
            store.enable_unrestricted_mail_fixture(A);
            let guard = bound(&store, A, true);
            let fresh = store
                .fresh_mail_answer(A, Instant::now() + WAIT)
                .await
                .unwrap();
            let (send, receive) = mpsc::sync_channel(1);
            let attempt = |racing_writer: &dyn Fn()| match step {
                "source" => guard.reserve_source().map(|_flight| {
                    assert!(!store.grants.is_locked());
                    racing_writer();
                    send.try_send(step).unwrap();
                }),
                "reply" => store
                    .try_mail_release(&guard.mail_call().unwrap(), &fresh, step, |payload| {
                        assert!(store.grants.is_locked());
                        racing_writer();
                        send.try_send(payload.unwrap()).unwrap();
                    })
                    .map(|sent| sent.unwrap()),
                "command" => guard.with_checked_grant(WAIT, |_| {
                    assert!(store.grants.is_locked());
                    racing_writer();
                    send.try_send(step).unwrap();
                }),
                _ => unreachable!(),
            };
            thread::scope(|scope| {
                let (ready, waiting) = mpsc::sync_channel(1);
                let (go, turn) = mpsc::sync_channel(1);
                let (tried, contending) = mpsc::sync_channel(1);
                let store = &store;
                let writer = scope.spawn(move || {
                    ready.send(()).unwrap();
                    turn.recv_timeout(WAIT).unwrap();
                    let locked = store.grants.is_locked();
                    assert_eq!(locked, !limit_first && step != "source");
                    tried.send(()).unwrap();
                    store.observe_mail_limit(A, revision(1)).unwrap();
                });
                waiting.recv_timeout(WAIT).unwrap();
                if limit_first {
                    go.send(()).unwrap();
                    writer.join().unwrap();
                    assert_eq!(
                        attempt(&|| unreachable!()),
                        Err(GuardRefusal::MailLimited),
                        "{step}"
                    );
                } else {
                    assert_eq!(
                        attempt(&|| {
                            go.send(()).unwrap();
                            contending.recv_timeout(WAIT).unwrap();
                        }),
                        Ok(()),
                        "{step}"
                    );
                    writer.join().unwrap();
                    assert_eq!(receive.recv_timeout(WAIT).unwrap(), step);
                }
                assert_eq!(
                    attempt(&|| unreachable!()),
                    Err(GuardRefusal::MailLimited),
                    "{step}"
                );
                assert!(receive.try_recv().is_err());
            });
        }
    }
}

#[tokio::test]
async fn g4_only_the_safe_reply_latches_for_every_delivery() {
    for safe in [
        SafeReply::Withheld(json!({"outcome": UNKNOWN.code(), "retryable": true})),
        SafeReply::Redacted(json!({"outcome": "sent", "result": {"status": "sent"}})),
    ] {
        for safe_first in [true, false] {
            let store = Arc::new(AbilityGrants::in_memory());
            store.enable_unrestricted_mail_fixture(A);
            let guard = bound(&store, A, true);
            let admission = guard.mail_call().unwrap();
            let call = &*admission;
            let fresh = store
                .fresh_mail_answer(A, Instant::now() + WAIT)
                .await
                .unwrap();
            let body = json!({"synthetic-private": "example"});
            let send = |payload: Result<Value, &SafeReply>| payload.map_err(Clone::clone);
            if safe_first {
                let held = store.lock().unwrap();
                thread::scope(|scope| {
                    let (done, reply) = mpsc::sync_channel(1);
                    let safe = safe.clone();
                    let expected = safe.clone();
                    scope.spawn(move || done.send(call.latch_reply(safe)).unwrap());
                    assert_eq!(reply.recv_timeout(WAIT).unwrap(), expected);
                });
                drop(held);
            } else {
                thread::scope(|scope| {
                    let (inside, enter) = mpsc::sync_channel(1);
                    let (starting, start) = mpsc::sync_channel(1);
                    let safe = safe.clone();
                    let expiry = scope.spawn(move || {
                        enter.recv_timeout(WAIT).unwrap();
                        starting.send(()).unwrap();
                        call.latch_reply(safe)
                    });
                    let result = store.try_mail_release(call, &fresh, body.clone(), |payload| {
                        inside.send(()).unwrap();
                        start.recv_timeout(WAIT).unwrap();
                        send(payload)
                    });
                    assert_eq!(result.unwrap(), Some(Ok(body.clone())));
                    assert_eq!(expiry.join().unwrap(), safe_reply(call));
                });
            }
            assert_eq!(safe_reply(call), safe);
            assert_eq!(call.latch_reply(SafeReply::Withheld(json!("late"))), safe);
            for _ in 0..2 {
                assert_eq!(
                    store
                        .try_mail_release(call, &fresh, body.clone(), send)
                        .unwrap(),
                    Some(Err(safe.clone()))
                );
            }
        }
    }
}

fn safe_reply(call: &AdmittedCall) -> SafeReply {
    call.safe_reply().unwrap()
}

#[tokio::test]
async fn g5_all_constructors_start_closed_and_only_named_fixtures_bypass_machine_uuid() {
    let home = cortexkit_test_support::ScratchDir::new("mail-authority");
    let cutoff = || Instant::now() + WAIT;
    let production = AbilityGrants::production().unwrap();
    assert_eq!(
        production.fresh_mail_answer(A, cutoff()).await.err(),
        Some(UNKNOWN)
    );
    for store in [
        AbilityGrants::at_data_home(home.path(), Some("synthetic-machine".into())),
        AbilityGrants::at_data_home(home.path(), None),
        AbilityGrants::in_memory(),
    ] {
        assert_eq!(
            store.fresh_mail_answer(A, cutoff()).await.err(),
            Some(UNKNOWN)
        );
        let (mail, version) = row(A, true);
        let store = Arc::new(store);
        assert!(store
            .compare_and_write(mail.clone(), Stamp::default())
            .unwrap()
            .is_none());
        assert_eq!(
            InvocationGuard::bind(&store, &mail, Stamp::default(), version, None, None).err(),
            Some(UNKNOWN)
        );
        store.observe_mail_limit(A, revision(1)).unwrap();
        assert_eq!(
            store.fresh_mail_answer(A, cutoff()).await.err(),
            Some(GuardRefusal::MailLimited)
        );
        assert!(store
            .compare_and_write(mail, Stamp::default())
            .unwrap()
            .is_none());
    }
    let store = AbilityGrants::in_memory();
    store.enable_unrestricted_mail_fixture(A);
    assert!(store.fresh_mail_answer(A, cutoff()).await.is_ok());
    assert!(store.fresh_mail_answer(A, cutoff()).await.is_ok());
    assert_eq!(
        store.fresh_mail_answer(A, Instant::now()).await.err(),
        Some(UNKNOWN)
    );
    assert_eq!(
        store.fresh_mail_answer(B, cutoff()).await.err(),
        Some(UNKNOWN)
    );
}

#[test]
fn a_closed_mail_grant_cannot_save_any_part_of_a_batch() {
    let store = AbilityGrants::in_memory();
    let (mail, _) = row(A, true);
    let (calendar, _) = row(A, false);
    let batch = || {
        vec![
            (mail.clone(), Stamp::default()),
            (calendar.clone(), Stamp::default()),
        ]
    };
    assert!(store
        .commit_settings_grants(batch(), |_| true)
        .unwrap()
        .is_none());
    assert!(store.rows_for_agent(A).unwrap().is_empty());

    store.observe_mail_limit(A, revision(1)).unwrap();
    assert!(store
        .commit_settings_grants(batch(), |_| true)
        .unwrap()
        .is_none());
    assert!(store.rows_for_agent(A).unwrap().is_empty());
    assert!(store
        .compare_and_write(calendar, Stamp::default())
        .unwrap()
        .is_some());
    assert!(store.snapshot(A, &mail.ability).unwrap().row.is_none());
}

#[test]
fn dropped_source_reservation_returns_its_count_while_the_store_is_locked() {
    let store = Arc::new(AbilityGrants::in_memory());
    store.enable_unrestricted_mail_fixture(A);
    let guard = bound(&store, A, true);
    let old_generation = Arc::clone(&guard.mail_call().unwrap().permit().generation);
    let question = guard.reserve_source().unwrap().unwrap();
    drop(guard);
    store.observe_mail_limit(A, revision(1)).unwrap();
    let state = store.lock().unwrap();
    assert!(!old_generation.clear());
    drop(question);
    assert!(old_generation.clear());
    drop(state);
}

#[test]
fn drain_requires_a_terminal_write_and_a_clean_open() {
    for (records_open, command_settles) in [(true, true), (true, false), (false, true)] {
        let store = Arc::new(AbilityGrants::in_memory());
        store.enable_unrestricted_mail_fixture(A);
        let guard = bound(&store, A, true);
        store.mail_call_records_opened(records_open).unwrap();
        store.mail_call_records_opened(true).unwrap();
        let command = {
            let state = store.lock().unwrap();
            state
                .mail
                .reserve_command(A, guard.mail_call().unwrap().permit())
                .unwrap()
        };
        drop(guard);
        let decision = Applied {
            revision: revision(1),
            restricted: true,
        };
        store.observe_mail_limit(A, decision.revision).unwrap();
        let state = store.lock().unwrap();
        assert!(!state.mail.drained(A, decision));
        command.finish(command_settles);
        assert_eq!(
            state.mail.drained(A, decision),
            records_open && command_settles
        );
    }
}

#[tokio::test]
async fn g3_changes_signal_only_the_owners_mail_and_do_not_publish_grants() {
    let store = Arc::new(AbilityGrants::in_memory());
    store.enable_unrestricted_mail_fixture(A);
    store.enable_unrestricted_mail_fixture(B);
    let a = bound(&store, A, true);
    let b = bound(&store, B, true);
    let calendar = bound(&store, A, false);
    let publication = calendar.launch_publication().unwrap();
    let task = a.wait_for_refusal();
    tokio::pin!(task);
    assert!(task
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
        .is_pending());
    store.observe_mail_limit(A, revision(1)).unwrap();
    assert_eq!(
        tokio::time::timeout(WAIT, task).await.unwrap(),
        GuardRefusal::MailLimited
    );
    assert_eq!(calendar.launch_publication(), Some(publication));
    assert!(calendar.hold_final(publication).is_some());
    assert!(calendar.reserve_source().is_ok());
    assert!(b.reserve_source().unwrap().is_some());
    assert!(store
        .snapshot(A, "@cortexkit/ability-mail-address")
        .unwrap()
        .row
        .is_some());
}
