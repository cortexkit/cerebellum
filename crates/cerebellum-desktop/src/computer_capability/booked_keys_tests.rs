//! When a key that a call left down is released outside any call: on unlock,
//! once the person is idle, and when the module ends. What a release may do to
//! the keyboard is decided and tested in the Windows driver; here the driver's
//! answers are scripted.

use super::held_input::{BookedKeys, HeldInput, HeldPress};
use cerebellum_computer::platform::{
    BookedRelease, HeldStateDisposition, ProcessGrant, SyntheticAction, SyntheticKey,
    SyntheticKeyModifiers,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::time::Duration;
use tokio::time::Instant;
#[cfg(test)]
use BookedRelease::{Ended, PersonActive, Unconfirmed};

/// Bookings whose release answers with the next of `answers`, and the time of
/// each release attempt since the script was made.
pub struct Script {
    held: Arc<HeldInput>,
    keys: BookedKeys,
    #[cfg(test)]
    answers: Arc<Mutex<VecDeque<BookedRelease>>>,
    asked: Arc<Mutex<Vec<u128>>>,
}

impl Script {
    pub fn new(answers: impl IntoIterator<Item = BookedRelease>) -> Self {
        let held = Arc::new(HeldInput::default());
        let answers = Arc::new(Mutex::new(answers.into_iter().collect::<VecDeque<_>>()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let started = Instant::now();
        let keys = BookedKeys::new(Arc::clone(&held), {
            let (answers, asked) = (Arc::clone(&answers), Arc::clone(&asked));
            move |_| {
                asked
                    .lock()
                    .unwrap()
                    .push(Instant::now().duration_since(started).as_millis());
                answers
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("one more release attempt than the script has")
            }
        });
        Self {
            held,
            keys,
            #[cfg(test)]
            answers,
            asked,
        }
    }

    /// A shortcut ended with its keys possibly down, and its own release was
    /// not confirmed.
    pub fn book(&self) {
        let grant = ProcessGrant {
            pid: 42,
            bundle_identity: "com.example.Editor".into(),
            process_generation_evidence: "generation-42".into(),
        };
        let chord = SyntheticAction::key_combination(
            SyntheticKey::C,
            SyntheticKeyModifiers {
                control: true,
                ..SyntheticKeyModifiers::NONE
            },
        );
        self.held
            .begin_send(HeldPress::for_session(&grant, &chord).unwrap(), None)
            .settle(HeldStateDisposition::Unknown, |_| false);
    }

    pub fn asked(&self) -> Vec<u128> {
        self.asked.lock().unwrap().clone()
    }

    /// Let everything that is due happen: the clock is paused, so this moves
    /// only once nothing else can run.
    #[cfg(test)]
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

impl Script {
    pub fn booked_keys(&self) -> BookedKeys {
        self.keys.clone()
    }

    pub fn is_clear(&self) -> bool {
        self.held.is_clear()
    }
}

#[tokio::test(start_paused = true)]
async fn unlocking_releases_a_booked_key_without_another_call() {
    // The screen is locked when the key is booked.
    let script = Script::new([Unconfirmed, Ended]);
    let task = tokio::spawn(script.keys.clone().release_whenever_woken());
    script.book();
    script.settle().await;
    assert_eq!(script.asked().len(), 1);
    assert!(!script.held.is_clear(), "still locked");

    let unlocked = script.keys.waker();
    unlocked();
    script.settle().await;
    assert_eq!(script.asked().len(), 2);
    assert!(script.held.is_clear());

    // Nothing is booked now, so a later unlock asks for no key.
    unlocked();
    script.settle().await;
    assert_eq!(script.asked().len(), 2);
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn an_unlock_that_came_before_the_booking_is_not_lost() {
    let script = Script::new([Ended]);
    let task = tokio::spawn(script.keys.clone().release_whenever_woken());
    script.keys.waker()();
    script.settle().await;
    assert!(script.asked().is_empty());
    script.book();
    script.settle().await;
    assert!(script.held.is_clear());
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn a_release_waits_until_the_person_can_have_been_idle_long_enough() {
    let script = Script::new([
        PersonActive(Duration::from_millis(700)),
        PersonActive(Duration::from_millis(1_000)),
        Ended,
    ]);
    script.book();
    let task = tokio::spawn(script.keys.clone().release_whenever_woken());
    script.settle().await;
    assert_eq!(script.asked(), [0, 700, 1_700]);
    assert!(script.held.is_clear());
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn an_unlock_reported_during_the_wait_for_the_person_is_looked_at_now() {
    let script = Script::new([PersonActive(Duration::from_millis(1_000)), Ended]);
    script.book();
    let task = tokio::spawn(script.keys.clone().release_whenever_woken());
    tokio::time::sleep(Duration::from_millis(20)).await;
    script.keys.waker()();
    script.settle().await;
    assert_eq!(script.asked(), [0, 20]);
    assert!(script.held.is_clear());
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn a_call_that_waits_too_long_for_the_person_leaves_the_key_booked() {
    let second = Duration::from_millis(1_000);
    let script = Script::new([
        PersonActive(Duration::from_millis(600)),
        PersonActive(second),
    ]);
    script.book();
    assert!(!script.keys.release_within(second).await);
    assert_eq!(script.asked(), [0, 600], "no wait beyond the limit");
    assert!(!script.held.is_clear());

    script.answers.lock().unwrap().push_back(Ended);
    assert!(script.keys.release_within(second).await);
    assert!(script.held.is_clear());
}
