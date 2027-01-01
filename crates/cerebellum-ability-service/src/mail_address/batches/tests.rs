mod anomalies;
mod edits;
mod window;

use super::super::PAGE_SIZE;
use super::*;

const START: u64 = 20_000;
const BINDING: Fingerprint = [91; 32];

fn scope(revision: u64) -> Scope {
    Scope {
        binding: BINDING,
        revision,
    }
}

fn request(revision: u64) -> Request<'static> {
    Request {
        revision,
        accepted_position: None,
        discard_batch_ref: None,
        settle_previous: None,
    }
}

fn item(number: u32) -> Item {
    let mut identity = [0; 32];
    identity[..4].copy_from_slice(&number.to_be_bytes());
    Item {
        identity,
        evidence: [42; 32],
        received_at_ms: START - 1,
    }
}

fn complete(checked_at_ms: u64, eligible: &[Item]) -> Observation<'_> {
    Observation::Complete(Scan {
        oldest_undecided: None,
        checked_at_ms,
        eligible,
    })
}

fn round_trip(state: &Progress) -> Progress {
    let loaded =
        Progress::decode(&state.encode().expect("encode"), BINDING).expect("validate image");
    assert!(loaded == *state);
    loaded
}

fn saved<T>(proposal: Proposal<T>) -> (Progress, T) {
    let loaded = round_trip(proposal.next());
    let (published, reply) = proposal.publish();
    assert!(loaded == published);
    (loaded, reply)
}

#[derive(Clone)]
struct Harness {
    state: Progress,
    draws: u128,
}

impl Harness {
    fn new(revision: u64) -> Self {
        Self {
            state: Progress::new(scope(revision)),
            draws: 0,
        }
    }

    fn edit(&mut self, revision: u64) {
        (self.state, ()) = saved(self.state.revise(scope(revision)).expect("checked edit"));
    }

    fn attempt(
        &mut self,
        request: Request<'_>,
        observation: Observation<'_>,
        now_ms: u64,
    ) -> Result<Handoff, Refusal> {
        self.state.with_entropy(
            scope(self.state.0.revision),
            request,
            observation,
            now_ms,
            || {
                self.draws += 1;
                Ok(self.draws.to_be_bytes())
            },
        )
    }

    fn poll(&mut self, request: Request<'_>, observation: Observation<'_>, now_ms: u64) -> Reply {
        match self
            .attempt(request, observation, now_ms)
            .expect("checked transition")
        {
            Handoff::Unchanged(reply) => {
                self.state = round_trip(&self.state);
                reply
            }
            Handoff::Proposed(proposal) => {
                let (state, reply) = saved(*proposal);
                self.state = state;
                reply
            }
        }
    }

    fn warning(&self) -> Warning {
        self.state
            .warning(scope(self.state.0.revision))
            .unwrap()
            .expect("visible gap")
    }

    fn identities(&self) -> Vec<Fingerprint> {
        self.state
            .0
            .pending
            .as_ref()
            .unwrap()
            .members
            .iter()
            .map(|member| member.identity)
            .collect()
    }
}

fn batch(reply: Reply, expected_count: usize, expected_check: u64) -> (String, String) {
    let Reply::Batch {
        position,
        batch_ref,
        count,
        checked_at_ms,
    } = reply
    else {
        panic!("expected a batch")
    };
    assert_eq!(count, expected_count);
    assert_eq!(checked_at_ms, expected_check);
    assert!(position.starts_with("mp-"));
    assert!(batch_ref.starts_with("mb-"));
    for token in [&position, &batch_ref] {
        assert_eq!(URL_SAFE_NO_PAD.decode(&token[3..]).unwrap().len(), 16);
        assert!(token.len() < 256);
    }
    (position, batch_ref)
}

fn not_now(reply: Reply, expected: NotNow) {
    assert!(
        reply == Reply::NotNow(expected),
        "wrong not_now result or fields"
    );
}

fn nothing(reply: Reply, position: Option<&str>) {
    assert!(
        reply
            == Reply::Nothing {
                position: position.map(str::to_owned),
                more: false
            }
    );
}

fn ack(revision: u64, position: &str) -> Request<'_> {
    Request {
        accepted_position: Some(position),
        ..request(revision)
    }
}

fn discard<'a>(revision: u64, base: Option<&'a str>, batch_ref: &'a str) -> Request<'a> {
    Request {
        accepted_position: base,
        discard_batch_ref: Some(batch_ref),
        ..request(revision)
    }
}

#[test]
fn lost_freeze_and_accept_replies_do_not_repeat_a_range() {
    let mut h = Harness::new(1);
    let original = [item(1)];
    let expanded = [item(2), item(1)];
    let abandoned = h
        .attempt(request(1), complete(START, &original), START)
        .unwrap();
    assert!(matches!(abandoned, Handoff::Proposed(_)));
    drop(abandoned);
    assert!(h.state.0.pending.is_none());

    let (first_pos, first_ref) = batch(
        h.poll(request(1), complete(START, &original), START + 10),
        1,
        START,
    );
    assert!(h.identities() == [item(1).identity]);
    not_now(
        h.poll(request(1), Observation::Unavailable, START + 11),
        NotNow::Unavailable,
    );
    let retry = batch(
        h.poll(request(1), complete(START + 12, &expanded), START + 13),
        1,
        START,
    );
    assert!(retry == (first_pos.clone(), first_ref));

    let second = batch(
        h.poll(
            ack(1, &first_pos),
            complete(START + 14, &expanded),
            START + 15,
        ),
        1,
        START + 14,
    );
    assert!(h.identities() == [item(2).identity]);
    assert!(
        batch(
            h.poll(
                ack(1, &first_pos),
                complete(START + 16, &expanded),
                START + 17
            ),
            1,
            START + 14
        ) == second
    );
    nothing(
        h.poll(
            ack(1, &second.0),
            complete(START + 18, &expanded),
            START + 19,
        ),
        Some(&second.0),
    );
    nothing(
        h.poll(request(1), complete(START + 20, &expanded), START + 21),
        Some(&second.0),
    );
}

#[test]
fn page_size_preserves_admission_order_across_more_than_a_thousand_equal_receipts() {
    let mut h = Harness::new(1);
    let mut incoming: Vec<_> = (0..1_002).map(item).collect();
    let (first_pos, _) = batch(
        h.poll(request(1), complete(START, &incoming), START),
        PAGE_SIZE,
        START,
    );
    assert!(
        h.identities()
            == (0..PAGE_SIZE as u32)
                .map(|id| item(id).identity)
                .collect::<Vec<_>>()
    );
    incoming.reverse();
    let (second_pos, _) = batch(
        h.poll(
            ack(1, &first_pos),
            complete(START + 1, &incoming),
            START + 1,
        ),
        PAGE_SIZE,
        START + 1,
    );
    assert!(
        h.identities()
            == (PAGE_SIZE as u32..2 * PAGE_SIZE as u32)
                .map(|id| item(id).identity)
                .collect::<Vec<_>>()
    );
    assert!(second_pos != first_pos);
    assert_eq!(h.state.0.admissions.len(), 1_002);
}

#[test]
fn same_revision_changed_batch_never_reopens_and_discard_retries_use_the_current_result() {
    let mut h = Harness::new(1);
    let original = [item(1)];
    let (base, _) = batch(
        h.poll(request(1), complete(START, &original), START),
        1,
        START,
    );
    let more = [item(2), item(1)];
    let (position, reference) = batch(
        h.poll(ack(1, &base), complete(START + 1, &more), START + 1),
        1,
        START + 1,
    );
    let changed = || NotNow::BatchChanged {
        revision: None,
        position: position.clone(),
        batch_ref: reference.clone(),
    };
    let altered = [
        Item {
            evidence: [43; 32],
            ..item(2)
        },
        item(3),
    ];
    not_now(
        h.poll(ack(1, &base), complete(START + 2, &altered), START + 2),
        changed(),
    );
    assert!(h.state.members(&reference, START + 2).is_none());
    not_now(
        h.poll(request(1), complete(START + 3, &[]), START + 3),
        changed(),
    );
    not_now(
        h.poll(request(1), complete(START + 4, &more), START + 4),
        changed(),
    );
    assert!(matches!(
        h.attempt(
            discard(1, None, &reference),
            complete(START + 5, &more),
            START + 5
        ),
        Err(Refusal::WrongRequest)
    ));
    not_now(
        h.poll(
            discard(1, Some(&base), &reference),
            Observation::Unavailable,
            START + 5,
        ),
        NotNow::Unavailable,
    );

    let reordered = [item(4), item(3), item(2), item(1)];
    let replacement = batch(
        h.poll(
            discard(1, Some(&base), &reference),
            complete(START + 6, &reordered),
            START + 6,
        ),
        3,
        START + 6,
    );
    assert!(replacement.0 != position && replacement.1 != reference);
    assert!(h.identities() == [item(2).identity, item(3).identity, item(4).identity]);
    assert!(
        batch(
            h.poll(
                discard(1, Some(&base), &reference),
                complete(START + 7, &reordered),
                START + 7
            ),
            3,
            START + 6
        ) == replacement
    );
    nothing(
        h.poll(
            ack(1, &replacement.0),
            complete(START + 8, &reordered),
            START + 8,
        ),
        Some(&replacement.0),
    );
    nothing(
        h.poll(
            discard(1, Some(&base), &reference),
            complete(START + 9, &reordered),
            START + 9,
        ),
        Some(&replacement.0),
    );
}
