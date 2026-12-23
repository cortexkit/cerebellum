//! What the hooks ask for before they let a call go on after a front that
//! only measured the restore.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn allow(hooks: &CellHooks, rig_lock: &FrontingLock, approved: bool) -> Arc<AtomicUsize> {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    hooks.allow_second_front(super::super::fronting::SecondFront::retaking(
        rig_lock.clone(),
        move || {
            count.fetch_add(1, Ordering::SeqCst);
            approved
        },
    ));
    asked
}

/// Hooks that fronted the target once and put the previous application back.
async fn measured(
    screen: &Screen,
    lock: &FrontingLock,
    confirmed: bool,
) -> (CellHooks, Arc<cerebellum_computer::dispatch::CutoffGate>) {
    let mut hooks = CellHooks::new(restore_parts(lock).await);
    let gate = Arc::new(cerebellum_computer::dispatch::CutoffGate::new());
    assert!(hooks.register(
        PREVIOUS,
        TARGET,
        Box::new(FakeRestore(screen.clone())),
        &gate
    ));
    assert!(hooks.begin_front_attempt(0));
    screen.front("front", TARGET);
    if confirmed {
        hooks.front_confirmed();
    }
    hooks.front_attempt_returned();
    assert_eq!(hooks.decide_restore().restore, RestoreStatus::Restored);
    (hooks, gate)
}

#[tokio::test]
async fn a_second_front_gets_a_new_obligation_and_the_lock_again() {
    let lock = FrontingLock::isolated();
    let screen = Screen::new(&mail_desk());
    let (mut hooks, first_gate) = measured(&screen, &lock, true).await;
    let asked = allow(&hooks, &lock, true);
    assert!(!lock.held(), "the first restore released it");
    let first = hooks.cell().unwrap();

    assert!(hooks.prepare_second_front());
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(lock.held());

    let gate = Arc::new(cerebellum_computer::dispatch::CutoffGate::new());
    assert!(hooks.register(THIRD, TARGET, Box::new(FakeRestore(screen.clone())), &gate));
    let second = hooks.cell().unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    assert!(first_gate.closed(), "the first gate stays spent");
    assert!(!hooks.cutoff().unwrap().closed());
    assert!(
        hooks.peek().decided.is_none(),
        "the first decision is not this front's"
    );
    assert!(hooks.begin_front_attempt(1));
    screen.front("front", TARGET);
    hooks.front_confirmed();
    hooks.front_attempt_returned();
    assert_eq!(hooks.decide_restore().restore, RestoreStatus::Restored);
    assert_eq!(screen.frontmost(), Some(THIRD));
    assert!(!lock.held());

    // Two fronts at most, whatever the bracket asks for.
    assert!(!hooks.prepare_second_front());
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_lock_another_call_took_or_an_ended_approval_refuses_and_keeps_nothing() {
    let lock = FrontingLock::isolated();
    let screen = Screen::new(&mail_desk());
    let (mut hooks, _) = measured(&screen, &lock, true).await;
    let asked = allow(&hooks, &lock, true);
    let other = lock.try_take().unwrap();
    assert!(!hooks.prepare_second_front());
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    drop(other);
    assert!(!lock.held());

    let (mut hooks, _) = measured(&screen, &lock, true).await;
    let asked = allow(&hooks, &lock, false);
    assert!(!hooks.prepare_second_front());
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(!lock.held(), "a refused front gives the lock back at once");

    // A caller that never offered one gets none.
    let (mut hooks, _) = measured(&screen, &lock, true).await;
    assert!(!hooks.prepare_second_front());
}

/// An activation the first front never saw land can still arrive: its late
/// watch owns the front, so the call must not ask for another one.
#[tokio::test]
async fn a_first_front_with_a_late_watch_pending_refuses_the_second() {
    let lock = FrontingLock::isolated();
    let screen = Screen::new(&mail_desk());
    let (mut hooks, _) = measured(&screen, &lock, false).await;
    assert!(hooks.cell().unwrap().late_watch_pending());
    let asked = allow(&hooks, &lock, true);
    assert!(!hooks.prepare_second_front());
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}
