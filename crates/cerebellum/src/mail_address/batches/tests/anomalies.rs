use super::*;

#[test]
fn notice_dates_match_the_automation_clock_range() {
    let last = 253_402_300_799_999;
    for now in [0, last] {
        let mut h = Harness::new(1);
        let receipt = Item {
            received_at_ms: now,
            ..item(1)
        };
        let _ = batch(h.poll(request(1), complete(now, &[receipt]), now), 1, now);
    }

    let mut h = Harness::new(1);
    let late = last + 1;
    assert!(matches!(
        h.attempt(request(1), complete(late, &[item(1)]), late),
        Err(Refusal::InvalidScan)
    ));
    assert!(matches!(
        Progress::missing(scope(1), late),
        Err(Refusal::InvalidScan)
    ));
    assert_eq!(h.draws, 0);
}

#[test]
fn notice_dates_cannot_be_out_of_range_after_restart() {
    let last = 253_402_300_799_999;
    let mut h = Harness::new(1);
    let receipt = Item {
        received_at_ms: last,
        ..item(1)
    };
    let _ = batch(
        h.poll(request(1), complete(last, &[receipt]), last),
        1,
        last,
    );
    let mut image = h.state.0;
    let late = last + 1;
    image.checked.as_mut().unwrap().now_ms = late;
    let invalid = |image: &Image| {
        assert!(matches!(
            Progress::decode(&serde_json::to_vec(image).unwrap(), BINDING),
            Err(Refusal::InvalidImage)
        ));
    };
    invalid(&image);
    let (state, ()) = saved(Progress::missing(scope(1), last).unwrap());
    let mut gap = state.0;
    gap.gap.as_mut().unwrap().to_ms = Some(late);
    invalid(&gap);
    let warning = gap.gap.as_mut().unwrap();
    warning.to_ms = None;
    warning.from_ms = Some(late);
    invalid(&gap);
}

#[test]
fn first_scan_expiry_boundary() {
    let items = [item(1)];
    let deadline = START + BATCH_AGE_MS;
    let mut just_valid = Harness::new(1);
    let _ = batch(
        just_valid.poll(request(1), complete(START, &items), deadline - 1),
        1,
        START,
    );

    let mut expired = Harness::new(1);
    not_now(
        expired.poll(request(1), complete(START, &items), deadline),
        NotNow::PositionReset,
    );
    assert!(expired.state.0.pending.is_none());
    assert!(expired.state.0.admissions.is_empty());
    assert!(expired.state.0.checked.is_none());
    assert!(expired.state.0.needs_baseline);
    assert!(expired.state.0.gap.unwrap().cause == GapCause::History);
    assert_eq!(expired.warning().to_ms, Some(deadline));
}

#[test]
fn expired_follow_up_scan_preserves_acknowledged_progress_without_freezing() {
    let mut h = Harness::new(1);
    let original = [item(1)];
    let (position, _) = batch(
        h.poll(request(1), complete(START, &original), START),
        1,
        START,
    );
    nothing(
        h.poll(ack(1, &position), complete(START, &original), START),
        Some(&position),
    );
    let before = h.state.clone();
    let deadline = START + BATCH_AGE_MS;
    not_now(
        h.poll(request(1), complete(START, &[item(2)]), deadline),
        NotNow::PositionReset,
    );
    assert!(h.state.0.checked == before.0.checked);
    assert!(h.state.0.accepted == before.0.accepted);
    assert!(h.state.0.admissions == before.0.admissions);
    assert!(h.state.0.pending.is_none());
    assert!(h.state.0.gap.unwrap().cause == GapCause::History);
    assert_eq!(h.warning().to_ms, Some(deadline));
}

#[test]
fn recovery_scan_expiry_boundary_preserves_the_original_gap() {
    let mut h = Harness::new(1);
    let items = [item(1)];
    let _ = batch(h.poll(request(1), complete(START, &items), START), 1, START);
    let deadline = START + BATCH_AGE_MS;
    not_now(
        h.poll(request(1), Observation::Unavailable, deadline),
        NotNow::PositionReset,
    );
    let warning = h.warning();
    let before = h.state.clone();
    let stale = || {
        Observation::Reconciled(Scan {
            oldest_undecided: None,
            checked_at_ms: START,
            eligible: &items,
        })
    };
    not_now(h.poll(request(1), stale(), deadline), NotNow::PositionReset);
    assert!(h.state == before);
    assert!(h.warning().gap_id == warning.gap_id);

    let mut dismissed = h.clone();
    let seen = dismissed
        .state
        .acknowledge_gap(scope(1), &warning.gap_id)
        .unwrap()
        .unwrap();
    (dismissed.state, ()) = saved(seen);
    not_now(
        dismissed.poll(request(1), stale(), deadline),
        NotNow::PositionReset,
    );
    assert!(dismissed.state.warning(scope(1)).unwrap().is_none());
    assert!(dismissed.state.0.needs_baseline);

    nothing(
        h.poll(
            request(1),
            Observation::Reconciled(Scan {
                oldest_undecided: None,
                checked_at_ms: START + 1,
                eligible: &items,
            }),
            deadline,
        ),
        None,
    );
    assert!(!h.state.0.needs_baseline);
    assert!(h.state.0.pending.is_none());
    assert!(h.warning().gap_id == warning.gap_id);
}

#[test]
fn reconciliation_extends_the_gap_and_renews_a_seen_warning() {
    let reset = START + BATCH_AGE_MS;
    let restart = reset + 60_000;
    let (state, ()) = saved(Progress::missing(scope(1), reset).unwrap());
    let old = state.warning(scope(1)).unwrap().unwrap();
    for seen in [false, true] {
        let mut h = Harness::new(1);
        h.state = if seen {
            saved(
                state
                    .acknowledge_gap(scope(1), &old.gap_id)
                    .unwrap()
                    .unwrap(),
            )
            .0
        } else {
            state.clone()
        };
        nothing(
            h.poll(
                request(1),
                Observation::Reconciled(Scan {
                    oldest_undecided: None,
                    checked_at_ms: restart,
                    eligible: &[],
                }),
                restart,
            ),
            None,
        );
        let warning = h.warning();
        assert_eq!(warning.from_ms, old.from_ms);
        assert_eq!(warning.to_ms, Some(restart));
        assert_eq!(warning.gap_id != old.gap_id, seen);
    }
}

#[test]
fn regressing_scan_cannot_disrupt_a_younger_pending_batch() {
    let mut h = Harness::new(1);
    let items = [item(1)];
    let deadline = START + BATCH_AGE_MS;
    let (position, _) = batch(
        h.poll(request(1), complete(START + 1, &items), START + 1),
        1,
        START + 1,
    );
    let before = h.state.clone();
    assert!(matches!(
        h.attempt(ack(1, &position), complete(START, &items), deadline),
        Err(Refusal::InvalidScan)
    ));
    assert!(h.state == before);
    assert!(h.state.warning(scope(1)).unwrap().is_none());
    nothing(
        h.poll(ack(1, &position), complete(deadline, &items), deadline),
        Some(&position),
    );
}

#[test]
fn dismissed_stale_position_warning_does_not_hide_the_next_gap() {
    let mut h = Harness::new(1);
    let items = [item(1)];
    let (position, _) = batch(h.poll(request(1), complete(START, &items), START), 1, START);
    not_now(
        h.poll(
            ack(1, "first-stale-position"),
            complete(START + 1, &items),
            START + 1,
        ),
        NotNow::PositionReset,
    );
    let old_gap = h.warning().gap_id;
    let seen = h
        .state
        .acknowledge_gap(scope(1), &old_gap)
        .unwrap()
        .unwrap();
    (h.state, ()) = saved(seen);
    assert!(h.state.warning(scope(1)).unwrap().is_none());

    not_now(
        h.poll(
            ack(1, "next-stale-position"),
            complete(START + 2, &items),
            START + 2,
        ),
        NotNow::PositionReset,
    );
    let new_gap = h.warning().gap_id;
    assert!(old_gap != new_gap);
    not_now(
        h.poll(
            ack(1, "next-stale-position"),
            Observation::Unavailable,
            START + 3,
        ),
        NotNow::PositionReset,
    );
    assert!(h.warning().gap_id == new_gap);
    assert!(matches!(
        h.state.acknowledge_gap(scope(1), &old_gap),
        Err(Refusal::WrongRequest)
    ));
    nothing(
        h.poll(ack(1, &position), complete(START + 4, &items), START + 4),
        Some(&position),
    );
    assert!(h.warning().gap_id == new_gap);
}

#[test]
fn bad_position_warns_without_erasing_good_pending_progress() {
    let mut h = Harness::new(1);
    let items = [item(1)];
    let original = batch(h.poll(request(1), complete(START, &items), START), 1, START);
    let checked = h.state.0.checked;
    not_now(
        h.poll(
            ack(1, "foreign-position"),
            complete(START + 1, &items),
            START + 1,
        ),
        NotNow::PositionReset,
    );
    let first_gap = h.warning().gap_id;
    assert!(h.state.0.checked == checked);
    not_now(
        h.poll(
            ack(1, "foreign-position"),
            Observation::Unavailable,
            START + 2,
        ),
        NotNow::PositionReset,
    );
    assert!(h.warning().gap_id == first_gap);
    assert!(
        batch(
            h.poll(request(1), complete(START + 3, &items), START + 3),
            1,
            START
        ) == original
    );

    not_now(
        h.poll(request(1), Observation::ProofLost, START + 4),
        NotNow::PositionReset,
    );
    let newer_gap = h.warning().gap_id;
    assert!(newer_gap != first_gap);
    assert!(matches!(
        h.state.acknowledge_gap(scope(1), &first_gap),
        Err(Refusal::WrongRequest)
    ));
    assert!(matches!(
        h.state.acknowledge_gap(scope(0), &newer_gap),
        Err(Refusal::StaleRevision)
    ));
    let seen = h
        .state
        .acknowledge_gap(scope(1), &newer_gap)
        .unwrap()
        .unwrap();
    (h.state, ()) = saved(seen);
    assert!(h.state.warning(scope(1)).unwrap().is_none());
    not_now(
        h.poll(request(1), complete(START + 5, &items), START + 5),
        NotNow::PositionReset,
    );
    assert!(h.state.warning(scope(1)).unwrap().is_none());
    assert!(h.identities() == [item(1).identity]);
}

#[test]
fn reversed_or_unknown_clock_and_missing_history_deny_even_a_null_retry() {
    let mut h = Harness::new(1);
    let items = [item(1)];
    let _ = batch(
        h.poll(request(1), complete(START, &items), START + 100),
        1,
        START,
    );
    not_now(
        h.poll(request(1), complete(START + 1, &items), START + 99),
        NotNow::PositionReset,
    );
    let clock_gap = h.warning();
    assert_eq!(clock_gap.from_ms, None);
    assert_eq!(clock_gap.to_ms, None);
    not_now(
        h.poll(
            request(1),
            Observation::Reconciled(Scan {
                oldest_undecided: None,
                checked_at_ms: START,
                eligible: &items,
            }),
            START + 99,
        ),
        NotNow::PositionReset,
    );
    assert!(h.warning().gap_id == clock_gap.gap_id);
    nothing(
        h.poll(
            request(1),
            Observation::Reconciled(Scan {
                oldest_undecided: None,
                checked_at_ms: START + 100,
                eligible: &items,
            }),
            START + 100,
        ),
        None,
    );
    not_now(
        h.poll(
            request(1),
            Observation::ClockUncertain {
                far_in_memory: false,
            },
            START + 101,
        ),
        NotNow::PositionReset,
    );
    assert!(h.warning().gap_id != clock_gap.gap_id);

    let (state, ()) = saved(Progress::missing(scope(1), START).unwrap());
    h.state = state;
    not_now(
        h.poll(request(1), complete(START + 20, &items), START + 20),
        NotNow::PositionReset,
    );
    assert!(h.warning().from_ms.is_none());
    let mut new_assignment = Harness::new(1);
    let _ = batch(
        new_assignment.poll(request(1), complete(START, &items), START),
        1,
        START,
    );
}

#[test]
fn duplicate_or_conflicting_scan_cannot_acknowledge_pending_items() {
    let mut h = Harness::new(1);
    let original = [item(1)];
    let prior = batch(
        h.poll(request(1), complete(START, &original), START),
        1,
        START,
    );
    let before = h.state.clone();
    for bad in [
        [item(1), item(1)],
        [
            item(1),
            Item {
                evidence: [0; 32],
                ..item(1)
            },
        ],
        [
            item(2),
            Item {
                received_at_ms: START,
                ..item(1)
            },
        ],
        [
            item(2),
            Item {
                received_at_ms: START + 3,
                ..item(1)
            },
        ],
    ] {
        assert!(matches!(
            h.attempt(ack(1, &prior.0), complete(START + 1, &bad), START + 1),
            Err(Refusal::InvalidScan)
        ));
        assert!(h.state == before);
    }
    not_now(
        h.poll(ack(1, &prior.0), Observation::Unavailable, START + 1),
        NotNow::Unavailable,
    );
    assert!(h.state == before);
    assert!(
        batch(
            h.poll(request(1), complete(START + 2, &original), START + 2),
            1,
            START
        ) == prior
    );
}

#[test]
fn full_seen_set_refuses_instead_of_evicting_and_recovery_requires_a_new_cutoff() {
    let mut h = Harness::new(1);
    let all: Vec<_> = (0..MAX_SEEN as u32).map(item).collect();
    let (position, _) = batch(
        h.poll(request(1), complete(START, &all), START),
        PAGE_SIZE,
        START,
    );
    assert_eq!(h.state.0.admissions.len(), MAX_SEEN);
    let exceeded = [item(MAX_SEEN as u32)];
    not_now(
        h.poll(ack(1, &position), complete(START + 1, &exceeded), START + 1),
        NotNow::PositionReset,
    );
    assert_eq!(h.state.0.admissions.len(), MAX_SEEN);
    assert!(!h.state.0.admissions.iter().any(|entry| entry.acknowledged));
    not_now(
        h.poll(request(1), complete(START + 2, &[item(0)]), START + 2),
        NotNow::PositionReset,
    );
    let warning = h.warning();
    nothing(
        h.poll(
            request(1),
            Observation::Reconciled(Scan {
                oldest_undecided: None,
                checked_at_ms: START + 3,
                eligible: &all,
            }),
            START + 3,
        ),
        None,
    );
    nothing(
        h.poll(
            request(1),
            complete(START + 4, &[item(0), item(MAX_SEEN as u32)]),
            START + 4,
        ),
        None,
    );
    assert!(h.warning().gap_id == warning.gap_id);
}

#[test]
fn failed_randomness_or_live_and_just_retired_collisions_leave_no_proposal() {
    let mut h = Harness::new(1);
    let first_item = [item(1)];
    let later_items = [item(1), item(2)];
    let mut calls = 0;
    let result = h.state.with_entropy(
        scope(1),
        request(1),
        complete(START, &first_item),
        START,
        || {
            calls += 1;
            if calls == 1 {
                Ok([1; 16])
            } else {
                Err(Refusal::Entropy)
            }
        },
    );
    assert!(matches!(result, Err(Refusal::Entropy)));
    assert_eq!(calls, 2);
    assert!(h.state.0.pending.is_none());
    assert!(matches!(
        h.state.with_entropy(
            scope(1),
            request(1),
            complete(START, &first_item),
            START,
            || Ok([5; 16])
        ),
        Err(Refusal::Collision)
    ));

    let first = batch(
        h.poll(request(1), complete(START, &first_item), START),
        1,
        START,
    );
    let live_nonce = h.state.0.pending.as_ref().unwrap().key.batch_ref;
    let before = h.state.clone();
    assert!(matches!(
        h.state.with_entropy(
            scope(1),
            ack(1, &first.0),
            complete(START + 1, &later_items),
            START + 1,
            || Ok(live_nonce)
        ),
        Err(Refusal::Collision)
    ));
    assert!(h.state == before);
    nothing(
        h.poll(
            ack(1, &first.0),
            complete(START + 1, &first_item),
            START + 1,
        ),
        Some(&first.0),
    );
    h.edit(2);
    assert!(matches!(
        h.state.with_entropy(
            scope(2),
            request(2),
            complete(START + 2, &later_items),
            START + 2,
            || Ok(live_nonce)
        ),
        Err(Refusal::Collision)
    ));

    let Handoff::Proposed(proposal) = h
        .state
        .next_batch(
            scope(2),
            request(2),
            complete(START + 3, &later_items),
            START + 3,
        )
        .unwrap()
    else {
        panic!("expected a proposal from real OS entropy")
    };
    let (_, reply) = saved(*proposal);
    let _ = batch(reply, 1, START + 3);
}

#[test]
fn malformed_images_are_not_resumed_as_empty_or_valid() {
    let mut h = Harness::new(1);
    let _ = batch(
        h.poll(request(1), complete(START, &[item(1), item(2)]), START),
        2,
        START,
    );
    let state = h.state.encode().unwrap();
    let original: serde_json::Value = serde_json::from_slice(&state).unwrap();
    let rejected = |image| {
        let bytes = serde_json::to_vec(&image).unwrap();
        assert!(matches!(
            Progress::decode(&bytes, BINDING),
            Err(Refusal::InvalidImage)
        ));
    };
    assert!(matches!(
        Progress::decode(&state[..state.len() - 1], BINDING),
        Err(Refusal::InvalidImage)
    ));
    assert!(matches!(
        Progress::decode(&state, [0; 32]),
        Err(Refusal::WrongBinding)
    ));

    let mut image = original.clone();
    image["version"] = 2.into();
    rejected(image);
    let mut image = original.clone();
    image["unrecognized"] = true.into();
    rejected(image);
    let mut image = original.clone();
    image.as_object_mut().unwrap().remove("pending");
    rejected(image);
    let mut image = original.clone();
    image["pending"]["key"]["revision"] = 2.into();
    rejected(image);
    let mut image = original.clone();
    image["pending"]["key"]["batch_ref"] = image["pending"]["key"]["position"].clone();
    rejected(image);
    let mut image = original.clone();
    image["pending"]["members"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    rejected(image);
    let mut image = original.clone();
    image["pending"]["members"][1] = image["pending"]["members"][0].clone();
    rejected(image);
    let mut image = original.clone();
    image["admissions"][1] = image["admissions"][0].clone();
    rejected(image);
    let mut image = original.clone();
    image["admissions"][1]["acknowledged"] = true.into();
    rejected(image);
    let mut image = original.clone();
    image["pending"]["members"][0]["identity"] = serde_json::json!([1, 2, 3]);
    rejected(image);
    let mut image = original;
    image["checked"]["checked_at_ms"] = (START + 1).into();
    rejected(image);
}
