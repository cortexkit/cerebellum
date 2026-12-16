use super::*;

fn ready() -> Arc<Mutex<Slots<()>>> {
    let slots = Arc::new(Mutex::new(Slots::default()));
    Slots::lock(&slots).set_support(Support::advertised(true, true, true));
    slots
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
        let mut state = Slots::lock(&slots);
        assert!(Reservation::activate_create(&mut state, corr));
        let waiter = state.take_create(corr, true).unwrap().unwrap();
        assert!(state.expected(corr + 1).is_none());
        assert!(!Reservation::activate_settle(&mut state, corr));
        assert!(state.take_create(corr, true).is_none());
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
        assert!(Reservation::activate_create(
            &mut Slots::lock(&slots),
            reservation.corr
        ));
        drop(reservation);
    }
    assert!(Slots::reserve(&slots).is_none());
    let corr = 1 << 52;
    let mut state = Slots::lock(&slots);
    assert_eq!(state.expected(corr), Some(Expected::Create));
    assert_eq!(state.expected(corr + 1), None);
    assert!(!Reservation::activate_settle(&mut state, corr));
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
    assert!(Reservation::activate_create(&mut state, reservation.corr));
    let waiter = state.take_create(reservation.corr, false).unwrap().unwrap();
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
    let mut state = Slots::lock(&slots);
    assert!(Reservation::activate_create(&mut state, corr));
    assert!(state.take_create(corr, false).is_some());
    assert!(Reservation::activate_settle(&mut state, corr));
    drop(state);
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
    let mut state = Slots::lock(&slots);
    assert!(Reservation::activate_create(&mut state, reservation.corr));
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
