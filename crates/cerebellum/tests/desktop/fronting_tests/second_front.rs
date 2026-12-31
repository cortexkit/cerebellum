//! What the hooks ask for before they let a call go on after a front that
//! only measured the restore.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn allow(hooks: &CellHooks, rig_lock: &FrontingLock, approved: bool) -> Arc<AtomicUsize> {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    hooks.allow_second_front(super::super::fronting::SecondFront::retaking(
        rig_lock.clone(),
        Arc::default(),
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
    assert!(hooks
        .begin_front_attempt(0, hooks.front_permission().unwrap())
        .is_some());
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
        decided_fronting(&hooks.peek()).is_none(),
        "the first decision is not this front's"
    );
    assert!(hooks
        .begin_front_attempt(1, hooks.front_permission().unwrap())
        .is_some());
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

/// Another call can take the lock between the two fronts and leave a key down.
#[tokio::test]
async fn a_key_that_may_be_down_refuses_the_second_front() {
    use super::super::held_input::{HeldInput, HeldPress};
    let action = cerebellum_computer::platform::SyntheticAction::key_combination(
        cerebellum_computer::platform::SyntheticKey::C,
        cerebellum_computer::platform::SyntheticKeyModifiers::NONE,
    );
    for held_state in [
        HeldStateDisposition::NoneHeld,
        HeldStateDisposition::Unknown,
    ] {
        let lock = FrontingLock::isolated();
        let screen = Screen::new(&mail_desk());
        let (mut hooks, _) = measured(&screen, &lock, true).await;
        let held = Arc::new(HeldInput::default());
        hooks.allow_second_front(super::super::fronting::SecondFront::retaking(
            lock.clone(),
            Arc::clone(&held),
            || true,
        ));
        let released = held_state == HeldStateDisposition::NoneHeld;
        let press = HeldPress::per_process(&support::grant(), &action).unwrap();
        book_key_for(&held, press, None).settle(held_state, |_| false);
        assert_eq!(hooks.prepare_second_front(), released);
        assert_eq!(lock.held(), released);
    }
}

/// A password manager moves the focus into its password field as it comes
/// forward for the first time.
#[tokio::test]
async fn a_password_field_focused_by_the_first_front_refuses_the_second() {
    const FIELD: u64 = 20;
    for (role, allowed) in [("AXTextField", true), ("AXSecureTextField", false)] {
        let lock = FrontingLock::isolated();
        let desk = mail_desk().with_element(
            FIELD,
            support::DeskElement {
                facts: support::facts(role, &[]),
                ..support::DeskElement::default()
            },
        );
        let screen = Screen::new(&desk);
        let (mut hooks, _) = measured(&screen, &lock, true).await;
        hooks.allow_second_front(
            super::super::fronting::SecondFront::retaking(lock.clone(), Arc::default(), || true)
                .unless_focus_is_secure(
                    Arc::new(desk.clone()),
                    support::grant(),
                    super::super::quarantine::CallWork::current(),
                ),
        );
        desk.state().focus = support::DeskFocus::Element(FIELD);
        assert_eq!(hooks.prepare_second_front(), allowed, "{role}");
        assert_eq!(lock.held(), allowed, "{role}");
    }
}

/// An application that hangs between the two fronts answers no accessibility
/// message, so each one takes as long as macOS lets it wait.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_app_that_hangs_between_the_fronts_costs_the_calls_own_time_only() {
    use cerebellum_computer::app_state::source::{
        AppStateReadError, ElementActionError, ElementHandle, RawAppState, ReadBounds,
    };
    use cerebellum_macos::ax_budget;

    /// Writes down how long macOS would wait for each answer, and gives none.
    #[derive(Default)]
    struct Hung(StdMutex<Vec<Duration>>);
    impl Hung {
        fn wait(&self) {
            let wait = ax_budget::messaging_timeout(Duration::from_secs(6));
            self.0.lock().unwrap().push(wait);
        }
    }
    impl AppStateSource for Hung {
        fn focused_element(
            &self,
            _: &ProcessGrant,
        ) -> Result<Option<ElementHandle>, ElementActionError> {
            self.wait();
            Err(ElementActionError::Failed)
        }
        fn read_app_state(
            &self,
            _: &ProcessGrant,
            _: ReadBounds,
        ) -> Result<RawAppState, AppStateReadError> {
            panic!("nothing more is asked once the focus is unreadable")
        }
    }

    // The call's time is over, so macOS may wait only for the shortest time
    // that it can be given.
    let work = super::super::quarantine::CallWork::new(None, Duration::ZERO, None, None);
    let lock = FrontingLock::isolated();
    let (mut hooks, _) = measured(&Screen::new(&mail_desk()), &lock, true).await;
    let hung = Arc::new(Hung::default());
    hooks.allow_second_front(
        super::super::fronting::SecondFront::retaking(lock.clone(), Arc::default(), || {
            panic!("an unreadable focus is not approved")
        })
        .unless_focus_is_secure(hung.clone(), support::grant(), work),
    );
    assert!(!hooks.prepare_second_front());
    assert_eq!(
        *hung.0.lock().unwrap(),
        [ax_budget::MINIMUM_MESSAGING_TIMEOUT]
    );
    assert!(!lock.held(), "other calls can bring an app to the front");
    assert_eq!(
        ax_budget::remaining(),
        None,
        "the limit ends with the check"
    );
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
