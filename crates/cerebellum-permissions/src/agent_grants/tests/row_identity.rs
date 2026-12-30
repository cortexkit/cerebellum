//! Rows are found by identity in a set or map. What is refused, what counts as a
//! change and what is saved stay as with a search through every row.

use super::*;
use crate::agent_grants::row_identity::COMPARISONS;

fn app_row(index: usize) -> AgentGrant {
    AgentGrant {
        id: format!("grt_{index}"),
        subject: GrantSubject::App(format!("app.number{index}")),
        ..row()
    }
}

fn state(grants: Vec<AgentGrant>) -> AgentGrantStoreState {
    AgentGrantStoreState {
        grants,
        ..Default::default()
    }
}

#[test]
fn adding_one_permission_compares_each_row_a_fixed_number_of_times() {
    for rows in [64, 128, 256] {
        let storage = InMemoryAgentGrantStorage::default();
        storage
            .save(&state((0..rows).map(app_row).collect()))
            .unwrap();
        let grants = open(Arc::new(storage.clone()), &empty_legacy());
        COMPARISONS.set(0);
        grants.upsert(row(), NOW).unwrap();
        let comparisons = COMPARISONS.get();
        // One search for a row to replace, and one lookup for each row in each
        // direction of the change. The rest allows for partly equal hashes.
        assert!(
            comparisons <= 5 * rows,
            "{comparisons} comparisons for {rows} rows"
        );
        assert_eq!(storage.load().unwrap().unwrap().grants.len(), rows + 1);
    }
}

#[test]
fn a_state_is_refused_for_its_first_bad_row() {
    let shared = AgentGrant {
        id: format!("{}one", shared_rows::ID_PREFIX),
        ..app_row(1)
    };
    let same_identity = AgentGrant {
        id: "grt_other".into(),
        ..app_row(0)
    };
    let same_id = AgentGrant {
        id: app_row(0).id,
        ..app_row(2)
    };
    let unusable = AgentGrant {
        id: String::new(),
        ..app_row(3)
    };
    let duplicate = "duplicate grant id or identity";
    let from_a_record = "a row has the id of a shared permission";
    for (rows, expected) in [
        (
            vec![app_row(0), same_identity.clone(), shared.clone()],
            duplicate,
        ),
        (
            vec![app_row(0), same_id.clone(), unusable.clone()],
            duplicate,
        ),
        (vec![app_row(0), shared, same_identity], from_a_record),
        (
            vec![app_row(0), unusable, same_id],
            "a row needs an id, holder and machine identity",
        ),
    ] {
        assert_eq!(
            state(rows).check(),
            Err(AgentGrantStoreError::Corrupt {
                detail: expected.into()
            })
        );
    }

    // Copies from another computer may repeat an id and everything else.
    let foreign = AgentGrant {
        machine_uuid: "foreign".into(),
        ..app_row(0)
    };
    assert_eq!(state(vec![app_row(0), foreign]).check(), Ok(()));
}

/// The rows of `current` that `next` still has, found by going through all rows.
fn kept_by_search(current: &[AgentGrant], next: &[AgentGrant]) -> Vec<(String, String)> {
    current
        .iter()
        .filter(|old| {
            next.iter()
                .any(|new| new.id == old.id && new.same_identity(old))
        })
        .map(|row| (row.id.clone(), row.machine_uuid.clone()))
        .collect()
}

#[test]
fn changes_and_their_first_save_are_the_same_whatever_the_order_of_the_rows() {
    let grants = open(
        Arc::new(InMemoryAgentGrantStorage::default()),
        &empty_legacy(),
    );
    let foreign = AgentGrant {
        machine_uuid: "foreign".into(),
        ..app_row(0)
    };
    let current = vec![app_row(0), foreign, app_row(1), app_row(2)];
    let mut reordered = current.clone();
    reordered.reverse();
    let without_one: Vec<_> = current
        .iter()
        .filter(|row| row.id != "grt_1")
        .cloned()
        .collect();
    let mut one_for_another = without_one.clone();
    one_for_another.insert(0, app_row(3));
    // The same id for another app is another permission.
    let mut other_subject = current.clone();
    other_subject[2].subject = GrantSubject::App("app.other".into());
    let mut temporary = current.clone();
    temporary[3].expires_at_ms = Some(NOW + 60_000);

    for (name, next, changes) in [
        ("equal", current.clone(), (false, false)),
        ("reordered", reordered, (false, false)),
        ("removed", without_one, (true, false)),
        ("one for another", one_for_another, (true, true)),
        ("another subject", other_subject, (true, true)),
        ("made temporary", temporary.clone(), (true, false)),
    ] {
        let kept: Vec<_> = kept_by_search(&current, &next)
            .into_iter()
            .filter(|(id, _)| name != "made temporary" || id != "grt_2")
            .collect();
        let (current, next) = (state(current.clone()), state(next));
        assert_eq!(grants.durable_changes(&current, &next), changes, "{name}");
        // The first save holds what both states allow, in the old order.
        let narrowed: Vec<_> = grants
            .narrowed_projection(&current, &next)
            .grants
            .into_iter()
            .map(|row| (row.id, row.machine_uuid))
            .collect();
        assert_eq!(narrowed, kept, "{name}");
    }

    // A temporary permission is never in the file, so making it lasting only
    // widens what is saved.
    assert_eq!(
        grants.durable_changes(&state(temporary), &state(current)),
        (false, true)
    );
}

#[test]
fn the_first_of_two_equal_rows_decides_the_change() {
    let grants = open(
        Arc::new(InMemoryAgentGrantStorage::default()),
        &empty_legacy(),
    );
    let lasting = app_row(0);
    let resigned = AgentGrant {
        designated_requirement: Some("another signer".into()),
        ..app_row(0)
    };
    let current = state(vec![lasting.clone()]);
    assert_eq!(
        grants.durable_changes(&current, &state(vec![lasting.clone(), resigned.clone()])),
        (false, true)
    );
    assert_eq!(
        grants.durable_changes(&current, &state(vec![resigned, lasting])),
        (true, true)
    );
}
