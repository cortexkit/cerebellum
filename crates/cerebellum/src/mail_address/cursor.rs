//! The cursors of `messages.list`, and the permission that these and the cursor
//! of `mail_address_new` belong to.

use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::page::Position;

/// SHA-256 as unpadded base64.
pub(super) const GRANT_DIGEST_BYTES: usize = 43;

/// Names one saved permission without revealing it. Saving an address again,
/// even the same one, is a new permission with another digest.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct GrantDigest(String);

impl GrantDigest {
    pub(crate) fn new(agent_id: &str, address: &str, granted_at_ms: u64) -> Self {
        // JSON keeps the three apart, whatever characters they contain.
        let grant =
            serde_json::to_vec(&("mail-address-grant-v1", agent_id, address, granted_at_ms))
                .expect("text and a number serialize");
        Self(URL_SAFE_NO_PAD.encode(Sha256::digest(grant)))
    }

    /// The digest's text, which has [`GRANT_DIGEST_BYTES`].
    pub(super) fn bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// Longer than a Fonso takes from one page of a list to the next.
const KEPT_FOR: Duration = Duration::from_secs(60 * 60);
/// So that a Fonso that lists without end doesn't drop the cursors of others.
const MOST_OF_ONE_GRANT: usize = 100;
const MOST: usize = 2_000;

/// What the cursors of `messages.list` stand for. A cursor itself is a random
/// text: its position can be that of a mail the Fonso may not see, and would tell
/// when other mail arrived. In memory only, so that a restart ends every list.
#[derive(Default)]
pub(super) struct ListCursors(Mutex<VecDeque<ListCursor>>);

struct ListCursor {
    text: String,
    grant: GrantDigest,
    after: Position,
    made: Instant,
}

impl ListCursors {
    pub(super) fn make(&self, grant: &GrantDigest, after: Position, now: Instant) -> String {
        let mut random = [0; 16];
        getrandom::getrandom(&mut random).expect("a cursor requires OS randomness");
        let text = URL_SAFE_NO_PAD.encode(random);
        let mut kept = self.kept(now);
        // The oldest stand in front.
        let of_grant = |cursor: &ListCursor| cursor.grant == *grant;
        if kept.iter().filter(|cursor| of_grant(cursor)).count() >= MOST_OF_ONE_GRANT {
            let oldest = kept.iter().position(of_grant);
            oldest.and_then(|oldest| kept.remove(oldest));
        } else if kept.len() >= MOST {
            kept.pop_front();
        }
        kept.push_back(ListCursor {
            text: text.clone(),
            grant: grant.clone(),
            after,
            made: now,
        });
        text
    }

    /// None for a text that is no cursor, or none any more, or one that belongs to
    /// another permission. A cursor can be used again, because a reply can get
    /// lost.
    pub(super) fn find(&self, grant: &GrantDigest, text: &str, now: Instant) -> Option<Position> {
        let kept = self.kept(now);
        let mut kept = kept.iter();
        let found = kept.find(|cursor| cursor.text == text && cursor.grant == *grant)?;
        Some(found.after)
    }

    fn kept(&self, now: Instant) -> MutexGuard<'_, VecDeque<ListCursor>> {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.retain(|cursor| now.duration_since(cursor.made) < KEPT_FOR);
        kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(agent: usize) -> GrantDigest {
        GrantDigest::new(&format!("agent-{agent}"), "billing@example.com", 1)
    }

    fn position(second: i64) -> Position {
        Position {
            received_second: second,
            tie_breaker: [7; 32],
        }
    }

    #[test]
    fn a_cursor_is_random_and_good_for_an_hour_and_one_permission() {
        let cursors = ListCursors::default();
        let now = Instant::now();
        let first = cursors.make(&grant(1), position(10), now);
        let second = cursors.make(&grant(1), position(10), now);
        assert_ne!(first, second);
        assert_eq!(URL_SAFE_NO_PAD.decode(&first).unwrap().len(), 16);
        let last = now + KEPT_FOR - Duration::from_millis(1);
        for _ in 0..2 {
            assert_eq!(cursors.find(&grant(1), &first, last), Some(position(10)));
        }
        assert_eq!(cursors.find(&grant(2), &first, now), None);
        assert_eq!(cursors.find(&grant(1), "", now), None);
        assert_eq!(cursors.find(&grant(1), &first, now + KEPT_FOR), None);
        assert!(cursors.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_fonso_that_lists_without_end_loses_only_its_own_oldest_cursors() {
        let cursors = ListCursors::default();
        let now = Instant::now();
        let other = cursors.make(&grant(0), position(1), now);
        let own: Vec<_> = (0..MOST)
            .map(|_| cursors.make(&grant(1), position(2), now))
            .collect();
        assert_eq!(cursors.0.lock().unwrap().len(), 1 + MOST_OF_ONE_GRANT);
        let is_kept = |text: &String| cursors.find(&grant(1), text, now).is_some();
        let (dropped, kept) = own.split_at(MOST - MOST_OF_ONE_GRANT);
        assert!(!dropped.iter().any(is_kept) && kept.iter().all(is_kept));
        assert!(cursors.find(&grant(0), &other, now).is_some());

        for agent in 0..MOST + 5 {
            cursors.make(&grant(agent), position(3), now);
        }
        assert_eq!(cursors.0.lock().unwrap().len(), MOST);
    }
}
