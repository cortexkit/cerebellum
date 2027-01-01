use super::*;

fn edited() -> (Harness, (String, String)) {
    let mut h = Harness::new(7);
    let (position, batch_ref) = batch(
        h.poll(request(7), complete(START, &[item(1), item(2)]), START),
        2,
        START,
    );
    h.edit(8);
    h.edit(9);
    (h, (position, batch_ref))
}

fn settle<'a>(revision: u64, old: (&'a str, &'a str), disposition: Disposition) -> Request<'a> {
    Request {
        settle_previous: Some(SettlementRequest {
            revision: 7,
            position: old.0,
            batch_ref: old.1,
            disposition,
        }),
        ..request(revision)
    }
}

#[test]
fn edited_twice_and_wrong_old_tuple_report_the_actual_unsettled_range_only() {
    let (mut h, old) = edited();
    let before = h.state.clone();
    let changed = || NotNow::BatchChanged {
        revision: Some(7),
        position: old.0.clone(),
        batch_ref: old.1.clone(),
    };
    not_now(
        h.poll(request(9), Observation::Unavailable, START + 10),
        changed(),
    );

    for (revision, position, batch_ref) in [
        (7, old.0.as_str(), "different-reference"),
        (7, "different-position", old.1.as_str()),
        (8, old.0.as_str(), old.1.as_str()),
    ] {
        let req = Request {
            settle_previous: Some(SettlementRequest {
                revision,
                position,
                batch_ref,
                disposition: Disposition::Discard,
            }),
            ..request(9)
        };
        not_now(
            h.poll(req, complete(START + 1, &[item(3)]), START + 10),
            changed(),
        );
    }
    assert!(before == h.state);
    assert!(matches!(
        h.attempt(
            settle(8, (&old.0, &old.1), Disposition::Accepted),
            complete(START, &[]),
            START
        ),
        Err(Refusal::StaleRevision)
    ));
    assert!(matches!(
        h.state.next_batch(
            Scope {
                binding: [33; 32],
                revision: 9
            },
            settle(9, (&old.0, &old.1), Disposition::Accepted),
            complete(START, &[]),
            START
        ),
        Err(Refusal::WrongBinding)
    ));
    let mut invalid = settle(9, (&old.0, &old.1), Disposition::Accepted);
    invalid.accepted_position = Some(&old.0);
    assert!(matches!(
        h.attempt(invalid, complete(START, &[]), START),
        Err(Refusal::WrongRequest)
    ));
    let mut invalid = settle(9, (&old.0, &old.1), Disposition::Accepted);
    invalid.discard_batch_ref = Some(&old.1);
    assert!(matches!(
        h.attempt(invalid, complete(START, &[]), START),
        Err(Refusal::WrongRequest)
    ));
    assert!(before == h.state);
}

#[test]
fn delivered_and_delivered_repeat_acknowledge_the_old_items_once() {
    let (mut h, old) = edited();
    let accept = || settle(9, (&old.0, &old.1), Disposition::Accepted);
    let contradictory = || settle(9, (&old.0, &old.1), Disposition::Discard);
    let before = h.state.clone();
    not_now(
        h.poll(accept(), Observation::Unavailable, START + 1),
        NotNow::Unavailable,
    );
    assert!(h.state == before);

    let previous = [item(2), item(1)];
    nothing(
        h.poll(accept(), complete(START + 2, &previous), START + 2),
        None,
    );
    nothing(
        h.poll(accept(), complete(START + 3, &previous), START + 3),
        None,
    );
    assert!(matches!(
        h.attempt(contradictory(), complete(START + 3, &previous), START + 3),
        Err(Refusal::SettlementRefused)
    ));
    assert!(matches!(
        h.attempt(
            settle(9, (&old.0, "unknown"), Disposition::Accepted),
            complete(START + 3, &previous),
            START + 3
        ),
        Err(Refusal::SettlementRefused)
    ));

    let newer = [item(2), item(3), item(1)];
    let current = batch(
        h.poll(accept(), complete(START + 4, &newer), START + 4),
        1,
        START + 4,
    );
    assert!(h.identities() == [item(3).identity]);
    assert!(
        batch(
            h.poll(accept(), complete(START + 5, &newer), START + 5),
            1,
            START + 4
        ) == current
    );
}

#[test]
fn closed_and_closed_repeat_reoffer_only_freshly_eligible_items_at_a_new_position() {
    let (mut h, old) = edited();
    let discard = || settle(9, (&old.0, &old.1), Disposition::Discard);
    let still_eligible = [Item {
        evidence: [43; 32],
        ..item(2)
    }];
    let other_arrival = [
        item(3),
        Item {
            evidence: [43; 32],
            ..item(2)
        },
    ];
    let mut uninterrupted = h.clone();
    let normal = batch(
        uninterrupted.poll(discard(), complete(START + 1, &still_eligible), START + 2),
        1,
        START + 1,
    );
    let first = h
        .attempt(discard(), complete(START + 1, &still_eligible), START + 2)
        .unwrap();
    let Handoff::Proposed(proposal) = first else {
        panic!("discard and freeze must be durable together")
    };
    h.state = round_trip(proposal.next());
    drop(proposal); // Committed before the process stopped, reply lost.
    let retry = batch(
        h.poll(discard(), complete(START + 3, &other_arrival), START + 4),
        1,
        START + 1,
    );
    assert!(retry == normal && retry.0 != old.0 && retry.1 != old.1);
    assert!(h.identities() == [item(2).identity]);
    assert!(matches!(
        h.attempt(
            settle(9, (&old.0, &old.1), Disposition::Accepted),
            complete(START + 4, &other_arrival),
            START + 4
        ),
        Err(Refusal::SettlementRefused)
    ));

    let later = batch(
        h.poll(
            ack(9, &normal.0),
            complete(START + 5, &other_arrival),
            START + 5,
        ),
        1,
        START + 5,
    );
    assert!(h.identities() == [item(3).identity]);
    assert!(
        batch(
            h.poll(discard(), complete(START + 6, &other_arrival), START + 6),
            1,
            START + 5
        ) == later
    );

    h.edit(10);
    let old_retry = settle(10, (&old.0, &old.1), Disposition::Discard);
    not_now(
        h.poll(old_retry, complete(START + 7, &other_arrival), START + 7),
        NotNow::BatchChanged {
            revision: Some(9),
            position: later.0,
            batch_ref: later.1,
        },
    );
}

#[test]
fn no_remembered_settlement_leaves_the_current_batch_alone() {
    let mut h = Harness::new(9);
    let current = batch(
        h.poll(request(9), complete(START, &[item(1)]), START),
        1,
        START,
    );
    let before = h.state.clone();
    for revision in [9, 10] {
        let mut req = settle(9, ("pos-7", "batch-7"), Disposition::Discard);
        req.settle_previous.as_mut().unwrap().revision = revision;
        assert!(matches!(
            h.attempt(req, Observation::ProofLost, START),
            Err(Refusal::WrongRequest)
        ));
    }
    let retry = || settle(9, ("pos-7", "batch-7"), Disposition::Discard);
    assert!(matches!(
        h.attempt(retry(), complete(START + 1, &[]), START + 1),
        Err(Refusal::SettlementRefused)
    ));
    assert!(h.state == before);
    assert_eq!(
        batch(
            h.poll(request(9), complete(START + 2, &[item(1)]), START + 2),
            1,
            START
        ),
        current
    );
    not_now(
        h.poll(retry(), Observation::Unavailable, START + BATCH_AGE_MS),
        NotNow::PositionReset,
    );
    assert_eq!(h.warning().to_ms, Some(START + BATCH_AGE_MS));
}

#[test]
fn lost_history_precedes_an_unrecognized_settlement_but_not_invalid_input() {
    let mut h = Harness::new(9);
    let retry = || settle(9, ("pos-7", "batch-7"), Disposition::Discard);
    let before = h.state.clone();
    let mut malformed = retry();
    malformed.discard_batch_ref = Some("other");
    assert!(matches!(
        h.attempt(malformed, Observation::ProofLost, START),
        Err(Refusal::WrongRequest)
    ));
    assert!(h.state == before);
    not_now(
        h.poll(retry(), Observation::ProofLost, START),
        NotNow::PositionReset,
    );
    let gap = h.warning();
    not_now(
        h.poll(retry(), complete(START + 1, &[]), START + 1),
        NotNow::PositionReset,
    );
    assert_eq!(gap.gap_id, h.warning().gap_id);
}

#[test]
fn expired_proof_has_a_gap_and_trusted_null_recovery_counts_only_subsequent_receipts() {
    let (mut h, old) = edited();
    let deadline = START + BATCH_AGE_MS;
    not_now(
        h.poll(request(9), Observation::Unavailable, deadline - 1),
        NotNow::BatchChanged {
            revision: Some(7),
            position: old.0.clone(),
            batch_ref: old.1.clone(),
        },
    );
    not_now(
        h.poll(request(9), Observation::Unavailable, deadline),
        NotNow::PositionReset,
    );
    let warning = h.warning();
    assert_eq!(warning.from_ms, Some(START));
    assert_eq!(warning.to_ms, Some(deadline));
    not_now(
        h.poll(
            settle(9, (&old.0, &old.1), Disposition::Discard),
            complete(deadline, &[item(1)]),
            deadline,
        ),
        NotNow::PositionReset,
    );

    // A null accepted position just resumes from the source's safe point.
    // Recovery also needs the service to verify the new baseline.
    let baseline_time = deadline + 100;
    not_now(
        h.poll(
            request(9),
            complete(baseline_time, &[item(1)]),
            baseline_time,
        ),
        NotNow::PositionReset,
    );
    nothing(
        h.poll(
            request(9),
            Observation::Reconciled(Scan {
                oldest_undecided: None,
                checked_at_ms: baseline_time,
                eligible: &[item(1)],
            }),
            baseline_time,
        ),
        None,
    );
    assert!(h.warning().gap_id == warning.gap_id);
    let next_items = [
        item(2), // Absent from the baseline but part of the expired group.
        Item {
            received_at_ms: deadline + 999,
            ..item(3)
        }, // Same receipt second.
        Item {
            received_at_ms: deadline + 1_000,
            ..item(4)
        },
    ];
    let (position, reference) = batch(
        h.poll(
            request(9),
            complete(deadline + 1_001, &next_items),
            deadline + 1_002,
        ),
        1,
        deadline + 1_001,
    );
    assert!(position != old.0 && reference != old.1);
    assert!(h.identities() == [item(4).identity]);
    assert!(h.warning().gap_id == warning.gap_id);
}
