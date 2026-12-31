use super::*;

const DAY: u64 = 24 * 60 * 60 * 1_000;
const FIRST: u64 = 10 * DAY;

fn received(number: u32, at: u64) -> Item {
    Item {
        received_at_ms: at,
        ..item(number)
    }
}

#[test]
fn an_outstanding_group_pins_the_window_until_accepted() {
    let mut h = Harness::new(1);
    let items = [received(1, FIRST - 1)];
    let (position, reference) = batch(h.poll(request(1), complete(FIRST, &items), FIRST), 1, FIRST);
    let edge = (FIRST - WINDOW_MS) / MS_PER_SECOND;
    assert_eq!(h.state.window_cutoff_second(FIRST), Some(edge));

    let later = FIRST + 8 * DAY;
    assert_eq!(h.state.window_cutoff_second(later), Some(edge));
    assert_eq!(
        batch(h.poll(request(1), complete(later, &items), later), 1, FIRST),
        (position.clone(), reference.clone())
    );
    assert_eq!(h.state.0.admissions.len(), 1);
    nothing(
        h.poll(ack(1, &position), complete(later, &items), later),
        Some(&position),
    );
    assert!(h.state.0.admissions.is_empty());
    assert_eq!(
        h.state.members(&reference, later),
        Some(vec![items[0].identity])
    );

    let old_arrival = [received(2, FIRST), received(1, FIRST - 1)];
    nothing(
        h.poll(request(1), complete(later + 1, &old_arrival), later + 1),
        Some(&position),
    );
    assert!(h.state.0.admissions.is_empty());
}

#[test]
fn an_absent_unconfirmed_mail_keeps_its_whole_receipt_second_in_the_window() {
    let mut h = Harness::new(1);
    let receipt = FIRST - MS_PER_SECOND + 5;
    let items: Vec<_> = (0..=PAGE_SIZE as u32)
        .map(|id| received(id, receipt))
        .collect();
    let (position, _) = batch(
        h.poll(request(1), complete(FIRST, &items), FIRST),
        PAGE_SIZE,
        FIRST,
    );
    let later = FIRST + 8 * DAY;
    nothing(
        h.poll(ack(1, &position), complete(later, &[]), later),
        Some(&position),
    );
    assert!(h.state.0.pending.is_none());
    assert_eq!(
        h.state.window_cutoff_second(later),
        Some(receipt / MS_PER_SECOND - 1)
    );
    assert_eq!(h.state.0.admissions.len(), PAGE_SIZE + 1);

    let (next, _) = batch(
        h.poll(request(1), complete(later + 1, &items), later + 1),
        1,
        later + 1,
    );
    assert_eq!(
        h.identities(),
        [received(PAGE_SIZE as u32, receipt).identity]
    );
    nothing(
        h.poll(ack(1, &next), complete(later + 2, &items), later + 2),
        Some(&next),
    );
    assert!(h.state.0.admissions.is_empty());
}

#[test]
fn five_hundred_mails_per_day_keep_one_window_and_are_announced_only_once() {
    let mut h = Harness::new(1);
    let mut announced = HashSet::new();
    let mut items = Vec::new();
    let mut position = None;
    for day in 0..30 {
        let now = FIRST + day * DAY;
        let before = items.len() as u32;
        items.extend((before..before + 500).map(|id| received(id, now)));
        // Supply a full history so the check can detect accidental migration
        // of a previously announced receipt back into the candidate window.
        for _ in 0..=500 / PAGE_SIZE {
            let request = Request {
                accepted_position: position.as_deref(),
                ..request(1)
            };
            let reply = match h.attempt(request, complete(now, &items), now).unwrap() {
                Handoff::Unchanged(reply) => reply,
                Handoff::Proposed(proposal) => {
                    let (next, reply) = proposal.publish();
                    h.state = next;
                    reply
                }
            };
            match reply {
                Reply::Batch { position: new, .. } => {
                    for identity in h.identities() {
                        assert!(announced.insert(identity));
                    }
                    position = Some(new);
                }
                reply => nothing(reply, position.as_deref()),
            }
        }
        h.state = round_trip(&h.state);
        assert_eq!(announced.len(), (day as usize + 1) * 500);
        assert!(h.state.0.admissions.len() <= 7 * 500);
        assert!(h.state.0.kept.len() <= MAX_KEPT);
    }
}

#[test]
fn member_lookup_retains_two_acceptances_and_an_edit_clears_both() {
    let mut h = Harness::new(1);
    let first = received(1, FIRST);
    let second = received(2, FIRST + 1);
    let (position, group_one) = batch(
        h.poll(request(1), complete(FIRST, &[first]), FIRST),
        1,
        FIRST,
    );
    assert_eq!(
        h.state.members(&group_one, FIRST),
        Some(vec![item(1).identity])
    );
    let later = FIRST + 1;
    let (next, group_two) = batch(
        h.poll(ack(1, &position), complete(later, &[second]), later),
        1,
        later,
    );
    nothing(
        h.poll(ack(1, &next), complete(later, &[]), later),
        Some(&next),
    );
    assert_eq!(
        h.state.members(&group_one, later),
        Some(vec![item(1).identity])
    );
    assert_eq!(
        h.state.members(&group_two, later),
        Some(vec![item(2).identity])
    );
    assert!(h.state.members("not-a-group", later).is_none());
    h.edit(2);
    assert!(h.state.members(&group_one, later).is_none());
    assert!(h.state.members(&group_two, later).is_none());
}

#[test]
fn membership_ends_at_forty_groups_or_thirty_days_after_acceptance() {
    let mut h = Harness::new(1);
    let mut refs = Vec::new();
    for id in 0..=MAX_KEPT as u32 {
        let now = FIRST + u64::from(id) * 100;
        let messages = [received(id, now)];
        let (position, reference) =
            batch(h.poll(request(1), complete(now, &messages), now), 1, now);
        nothing(
            h.poll(ack(1, &position), complete(now + 1, &messages), now + 1),
            Some(&position),
        );
        refs.push(reference);
    }
    let deadline = FIRST + 101 + BATCH_AGE_MS;
    assert!(h.state.members(&refs[0], deadline - 1).is_none());
    assert_eq!(
        h.state.members(&refs[1], deadline - 1),
        Some(vec![item(1).identity])
    );
    assert!(h.state.members(&refs[1], deadline).is_none());
    let _ = h.poll(request(1), complete(deadline, &[]), deadline);
    assert_eq!(h.state.0.kept.len(), MAX_KEPT - 1);
}

#[test]
fn lost_identity_proof_needs_one_gap_but_an_empty_complete_inbox_does_not() {
    let mut h = Harness::new(1);
    let items = [received(1, FIRST)];
    let (position, reference) = batch(h.poll(request(1), complete(FIRST, &items), FIRST), 1, FIRST);
    nothing(
        h.poll(ack(1, &position), complete(FIRST, &items), FIRST),
        Some(&position),
    );
    let mut filed = h.clone();
    let later = FIRST + MS_PER_SECOND;
    nothing(
        filed.poll(request(1), complete(later, &[]), later),
        Some(&position),
    );
    assert!(filed.state.warning(scope(1)).unwrap().is_none());

    not_now(
        h.poll(request(1), Observation::ProofLost, later),
        NotNow::PositionReset,
    );
    let gap = h.warning().gap_id;
    not_now(
        h.poll(request(1), Observation::ProofLost, later),
        NotNow::PositionReset,
    );
    assert_eq!(h.warning().gap_id, gap);
    let renumbered = [received(2, FIRST)];
    let reconciled = Observation::Reconciled(Scan {
        oldest_undecided: None,
        eligible: &renumbered,
        checked_at_ms: later,
    });
    nothing(h.poll(request(1), reconciled, later), None);
    assert_eq!(
        h.state.members(&reference, later),
        Some(vec![items[0].identity])
    );
    nothing(
        h.poll(request(1), complete(later + 1, &renumbered), later + 1),
        None,
    );
    assert_eq!(h.warning().gap_id, gap);
}
