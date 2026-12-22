use super::*;

fn ready() -> Arc<Mutex<Slots<()>>> {
    let slots = Arc::new(Mutex::new(Slots::default()));
    Slots::lock(&slots).set_support(Support::advertised(true, true, true));
    slots
}

fn send_create(reservation: &Reservation<()>) {
    assert_eq!(
        reservation.handoff_create(|| Ok::<_, ()>(()), || {}),
        Some(Ok(()))
    );
}

#[test]
fn advertised_token_and_both_operations_are_independent() {
    assert_eq!(Support::advertised(false, true, true), Support::InJob);
    assert_eq!(Support::advertised(true, false, true), Support::Incomplete);
    assert_eq!(Support::advertised(true, true, false), Support::Incomplete);
    assert_eq!(Support::advertised(true, true, true), Support::Ready);
}

#[test]
fn more_than_eight_negative_creates_release_the_unused_settlement() {
    let slots = ready();
    let mut live_guards = Vec::new();
    for index in 0..12 {
        let reservation = Slots::reserve(&slots).expect("each rejection makes room");
        let corr = (1 << 52) + index * 2;
        assert_eq!(reservation.corr, corr);
        send_create(&reservation);
        let mut state = Slots::lock(&slots);
        let waiter = state.take_create(corr, true).unwrap().unwrap();
        assert!(state.expected(corr + 1).is_none());
        assert!(state.take_create(corr, true).is_none());
        drop(state);
        assert!(!reservation.handoff_settle(|| panic!("retired settlement")));
        waiter.send(CreateAnswer::Rejected).unwrap();
        assert!(matches!(
            reservation.receive.try_recv(),
            Ok(CreateAnswer::Rejected)
        ));
        // Keep the worker's guard alive: the reply, not guard teardown, freed the pair.
        live_guards.push(reservation);
    }
}

#[test]
fn eight_unanswered_creates_still_occupy_slots_after_waiter_loss() {
    let slots = ready();
    for _ in 0..8 {
        let reservation = Slots::reserve(&slots).unwrap();
        send_create(&reservation);
        drop(reservation);
    }
    assert!(Slots::reserve(&slots).is_none());
    let corr = 1 << 52;
    let mut state = Slots::lock(&slots);
    assert_eq!(state.expected(corr), Some(Expected::Create));
    assert_eq!(state.expected(corr + 1), None);
    assert!(matches!(state.take_create(corr, false), Some(None)));
    assert!(state.take_create(corr, false).is_none());
    drop(state);
    assert_eq!(Slots::reserve(&slots).unwrap().corr, corr + 16);
}

#[test]
fn early_create_is_unsolicited_and_leaves_reservation_intact() {
    let slots = ready();
    let reservation = Slots::reserve(&slots).unwrap();
    let mut state = Slots::lock(&slots);
    assert!(contains(reservation.corr));
    assert_eq!(state.expected(reservation.corr), None);
    assert!(state.take_create(reservation.corr, false).is_none());
    drop(state);
    send_create(&reservation);
    let waiter = Slots::lock(&slots)
        .take_create(reservation.corr, false)
        .unwrap()
        .unwrap();
    waiter.send(CreateAnswer::Created(())).unwrap();
    assert!(matches!(
        reservation.receive.try_recv(),
        Ok(CreateAnswer::Created(()))
    ));
}

#[test]
fn settlement_reply_needs_no_waiter_and_releases_the_pair() {
    let slots = ready();
    let reservation = Slots::reserve(&slots).unwrap();
    let corr = reservation.corr;
    send_create(&reservation);
    assert!(Slots::lock(&slots).take_create(corr, false).is_some());
    assert!(reservation.handoff_settle(|| {}));
    drop(reservation);
    let mut state = Slots::lock(&slots);
    assert_eq!(state.expected(corr + 1), Some(Expected::Settle));
    state.take_settle(corr + 1);
    assert_eq!(state.expected(corr + 1), None);
    assert!(state.pairs.is_empty());
}

#[test]
fn reserved_pairs_count_and_drop_returns_their_capacity() {
    let slots = ready();
    let mut held: Vec<_> = (0..8).map(|_| Slots::reserve(&slots).unwrap()).collect();
    assert!(Slots::reserve(&slots).is_none());
    drop(held.pop());
    assert_eq!(Slots::reserve(&slots).unwrap().corr, (1 << 52) + 16);
}

#[test]
fn disconnect_clears_slots_and_lost_reader_never_falls_back() {
    let slots = ready();
    let reservation = Slots::reserve(&slots).unwrap();
    send_create(&reservation);
    let mut state = Slots::lock(&slots);
    state.close();
    assert_eq!(state.support(), Support::LostReader);
    assert_eq!(state.expected(reservation.corr), None);
    assert!(matches!(
        reservation.receive.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    drop(state);
    assert!(Slots::reserve(&slots).is_none());
}

#[test]
fn a_refused_commit_never_activates_or_enqueues_the_create() {
    let slots = ready();
    let reservation = Slots::reserve(&slots).unwrap();
    assert_eq!(
        reservation.handoff_create(|| Err("stopped"), || panic!("unexpected handoff")),
        Some(Err("stopped"))
    );
    assert!(Slots::lock(&slots).expected(reservation.corr).is_none());
    assert!(Slots::lock(&slots).expected(reservation.corr + 1).is_none());
    drop(reservation);
    assert!(Slots::lock(&slots).pairs.is_empty());
}

#[test]
fn last_pair_stays_within_launch_range_even_after_release() {
    let slots = ready();
    let end = 1 << 56;
    Slots::lock(&slots).next = end - 2;
    let pair = Slots::reserve(&slots).unwrap();
    assert_eq!(pair.corr, end - 2);
    assert!(contains(pair.corr + 1));
    assert!(!contains(end));
    drop(pair);
    assert!(Slots::reserve(&slots).is_none());
}
