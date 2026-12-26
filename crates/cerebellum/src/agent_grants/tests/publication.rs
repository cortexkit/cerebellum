//! Every change to the grants keeps a launch's final admission out for the
//! whole change, including the paths a failed or interrupted save takes.

use std::collections::VecDeque;
use std::sync::{OnceLock, Weak};

use super::*;
use crate::authorization::{Severity, OBSERVE};

/// Asserts, inside each storage call, that a launch could not be admitted.
#[derive(Default)]
struct ProbingStorage {
    store: OnceLock<Weak<AgentGrants>>,
    calls: AtomicUsize,
    /// The result of each save, in order. Later saves succeed.
    saves: Mutex<VecDeque<Result<(), GrantWriteFailure>>>,
}

impl ProbingStorage {
    fn check(&self) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let store = self.store.get().and_then(Weak::upgrade).unwrap();
        assert!(
            store.state.exclude_writers().is_none(),
            "a launch could be admitted during a grant write"
        );
    }

    fn script(&self, saves: impl IntoIterator<Item = Result<(), GrantWriteFailure>>) {
        lock(&self.saves).extend(saves);
    }
}

impl AgentGrantStorage for ProbingStorage {
    fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
        Ok(None)
    }
    fn save(&self, _: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
        unreachable!("the store saves through the pending-write protocol")
    }
    fn save_with_recovery(
        &self,
        _: &AgentGrantStoreState,
        _: GrantWriteDirection,
    ) -> Result<(), GrantWriteFailure> {
        self.check();
        lock(&self.saves).pop_front().unwrap_or(Ok(()))
    }
    fn retry_recovery(&self) -> Result<(), AgentGrantStoreError> {
        self.check();
        Ok(())
    }
    fn retry_cleanup(&self) -> Result<(), AgentGrantStoreError> {
        self.check();
        Ok(())
    }
}

fn probed() -> (Arc<ProbingStorage>, Arc<AgentGrants>) {
    let storage = Arc::new(ProbingStorage::default());
    let store = Arc::new(open(storage.clone(), &empty_legacy()));
    storage.store.set(Arc::downgrade(&store)).unwrap();
    (storage, store)
}

fn error() -> AgentGrantStoreError {
    AgentGrantStoreError::WriteFailed {
        detail: "scripted".into(),
    }
}

/// Runs `write`, then checks that a launch which proved its grants earlier
/// would see a different count, and that a later launch can be admitted.
fn assert_publishes<T>(store: &AgentGrants, write: impl FnOnce() -> T) -> T {
    let count = || store.state.publication(&store.state.lock());
    let before = count();
    let result = write();
    assert_ne!(count(), before, "a grant change was not published");
    assert!(
        store.state.exclude_writers().is_some(),
        "a finished write still refuses launches"
    );
    result
}

#[test]
fn saved_failed_and_recovered_changes_all_exclude_a_launch() {
    let (storage, store) = probed();
    let id = assert_publishes(&store, || store.upsert(row(), NOW).unwrap());

    // The replacement has another signer, so the old row is withdrawn first.
    // That withdrawal stands when saving the new row fails.
    let mut resigned = row();
    resigned.designated_requirement = Some("another signer".into());
    storage.script([Ok(()), Err(GrantWriteFailure::NotReplaced(error()))]);
    assert_publishes(&store, || store.upsert(resigned, NOW).unwrap_err());
    assert!(store.live_rows(None, NOW).unwrap().is_empty());

    // A withdrawal that recovery confirmed after its save reported an error.
    let kept = assert_publishes(&store, || store.upsert(row(), NOW).unwrap());
    assert_ne!(kept, id);
    storage.script([Err(GrantWriteFailure::Reconciled(error()))]);
    assert_publishes(&store, || store.revoke(&kept, NOW).unwrap_err());
    assert!(store.live_rows(None, NOW).unwrap().is_empty());

    // An unconfirmed write suspends the store; recovery puts it back in force.
    let kept = assert_publishes(&store, || store.upsert(row(), NOW).unwrap());
    let mut other = row();
    other.subject = GrantSubject::App("app.other".into());
    storage.script([Err(GrantWriteFailure::Fenced {
        original: error(),
        recovery: error(),
    })]);
    assert_publishes(&store, || store.upsert(other, NOW).unwrap_err());
    assert!(store.store_error().is_some());
    assert_publishes(&store, || store.resume_pending_write().unwrap());
    assert_eq!(store.live_rows(None, NOW).unwrap()[0].id, kept);

    // Confirming that a grant is already absent saves without removing a row.
    assert_publishes(&store, || {
        store
            .revoke_with_stopping("missing", NOW, None, &mut Vec::new(), |_| {})
            .unwrap()
    });
    let calls = storage.calls.load(Ordering::Relaxed);
    store.retry_cleanup_on_shutdown();
    assert_eq!(storage.calls.load(Ordering::Relaxed), calls + 1);
}

#[test]
fn a_write_with_nothing_to_change_refuses_no_launch() {
    let (_, store) = probed();
    store.apply_app_approval(AppApproval::SignedApps);
    let mut setting = row();
    setting.card_ref = Some(SETTING_APP_APPROVAL.into());
    assert_publishes(&store, || {
        assert!(store.issue_from_app_setting(setting.clone(), NOW).unwrap());
    });
    let before = store.state.publication(&store.state.lock());
    assert!(!store.issue_from_app_setting(setting, NOW).unwrap());
    store.resume_pending_write().unwrap();
    assert_eq!(store.state.publication(&store.state.lock()), before);
}

#[test]
fn a_panicking_writer_leaves_launches_refused() {
    let (_, store) = probed();
    let writer = Arc::clone(&store);
    std::thread::spawn(move || {
        let _writer = writer.state.write();
        panic!("scripted grant write panic");
    })
    .join()
    .unwrap_err();
    assert!(store.state.exclude_writers().is_none());
}

#[test]
fn a_temporary_website_grant_never_proves_a_launch() {
    let store = Arc::new(AgentGrants::in_memory(Some(MACHINE.into())).with_test_website_clock());
    let now = store.now_ms();
    let holder = row().holder;
    let website = AgentGrant {
        subject: GrantSubject::Origin("https://example.com".into()),
        browser_target: Some(BrowserTarget::UserBrowser),
        max_level: OBSERVE,
        granted_at_ms: now,
        expires_at_ms: Some(now + 30 * 60 * 1000),
        team_id: None,
        designated_requirement: None,
        ..row()
    };
    let demand = GrantDemand::Browser {
        target: BrowserTarget::UserBrowser,
        origin: "https://example.com".into(),
        severity: Severity::new(OBSERVE, false, false),
        hazards: Default::default(),
    };
    store.seed_grant(website.clone(), now).unwrap();
    let timed = store.authorize(&holder, demand.clone()).unwrap();
    assert!(timed.is_live());
    assert!(timed.prove_for_launch().is_err());

    let permanent = AgentGrant {
        expires_at_ms: None,
        ..website
    };
    store.upsert(permanent, now).unwrap();
    let permanent = store.authorize(&holder, demand).unwrap();
    assert!(permanent.prove_for_launch().is_ok());
}
