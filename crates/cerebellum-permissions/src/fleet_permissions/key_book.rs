//! The key book of Connected Devices: whose signatures count, and which group this
//! computer is in.
//!
//! It's watched for as long as the module runs. A computer that has left its group
//! hears of it here and nowhere else, because nobody delivers anything to it any more.
//! While there is no watch, nobody would hear that a device was removed, so no step has
//! keys then: what was proven stays, and what comes waits.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::watch;
use tokio::time::Instant;

use super::store::{is_computer_id, Computer};
use super::{carrier, Fleet, Records};
use crate::agent_grants::AgentGrants;

const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LAST_PAUSE: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MailMembership {
    pub(crate) machine: String,
    pub(crate) group: String,
    pub(crate) membership: String,
    generation: u64,
}

pub(super) struct MailMembershipWatch(watch::Sender<Option<MailMembership>>);

impl Default for MailMembershipWatch {
    fn default() -> Self {
        Self(watch::Sender::new(None))
    }
}

impl Records {
    fn mail_membership(&self) -> Option<MailMembership> {
        if !self.current_group {
            return None;
        }
        Some(MailMembership {
            machine: self.computer_id.clone()?,
            group: self.book.fleet_id()?.to_owned(),
            membership: self.book.env("", 0).membership?.to_owned(),
            generation: self.group_changes,
        })
    }

    /// This computer and its group, as far as Connected Devices has ever said. The
    /// group stays known when the watch ends.
    pub(super) fn computer(&self) -> Option<Computer> {
        let saved = self.saved.as_ref().map(|saved| &saved.computer.id);
        let id = self.computer_id.as_ref().or(saved)?;
        self.group_known.then(|| Computer {
            id: id.clone(),
            fleet_id: self.book.fleet_id().map(str::to_owned),
        })
    }

    /// Take one message in. A step that follows has the new keys and the new group.
    fn hear(&mut self, message: &[u8]) {
        self.no_book_since = None;
        let current = std::mem::take(&mut self.current_group);
        let waiting = self.book.awaits_first_book();
        let group = |records: &Self| records.book.fleet_id().map(str::to_owned);
        // The membership changes each time the computer comes back to an account, even to the same group.
        let membership = |records: &Self| {
            let env = records.book.env("", 0);
            env.membership.map(str::to_owned)
        };
        let before = group(self);
        let was_member = membership(self);
        let taken = Arc::make_mut(&mut self.book).take(message);
        self.signer_unread = taken
            .as_ref()
            .map_or(true, |taken| !taken.unread.is_empty());
        let Ok(taken) = taken else {
            return;
        };
        // The library doesn't tell "in no group" from "not known yet" if it never knew
        // a group, and it doesn't pass on which computer the book is for.
        let message: Value = serde_json::from_slice(message).unwrap_or_default();
        let named = message["box_id"].as_str().filter(|id| is_computer_id(id));
        self.current_group = named.is_some() && message["fleet_id"].is_string();
        if let Some(id) = named {
            self.computer_id = Some(id.to_owned());
        }
        let came_back = was_member.is_some() && was_member != membership(self);
        let moved = self.group_known && (before != group(self) || came_back);
        let held = self.book.hold().is_some();
        if moved || taken.hold_changed || (held && self.current_group && !current) {
            // While it was away, nobody brought it the removals of the group. So what was
            // asked before is no answer any more, also if it comes back to the same one.
            self.group_changes += 1;
            self.group_changed |= moved;
            self.asked = None;
            self.asked_for_all = None;
        }
        let learned = !self.group_known && message.get("fleet_id").is_some();
        self.group_known |= learned;
        // Even a computer with no records must durably pause before it can
        // acknowledge recovery. An ordinary book alone still creates no file.
        let something_there =
            self.saved.is_some() || self.something_was_shared || self.restore_note.is_some();
        let first = waiting && !self.book.awaits_first_book();
        if (taken.changed() || learned || first || held && !current)
            && (something_there || held && self.current_group)
            && self.computer().is_some()
        {
            self.look_again = true;
        }
    }
}

impl Fleet {
    pub fn mail_membership(&self) -> watch::Receiver<Option<MailMembership>> {
        self.mail_membership.0.subscribe()
    }

    fn publish_mail_membership(&self, records: &Records) {
        let next = records.mail_membership();
        self.mail_membership.0.send_if_modified(|current| {
            if *current == next {
                return false;
            }
            *current = next;
            true
        });
    }

    pub(crate) fn awaiting_first_book(&self) -> bool {
        let records = self.records();
        records.book.awaits_first_book() && !records.paused && records.saved.is_some()
    }

    #[cfg(any(mail_command_worker, test, all(permission_fixtures, mail_reviewed)))]
    pub async fn wait_for_shared_mail(&self, scope: crate::email_rules::matching::SendScope<'_>) {
        if self.awaiting_first_book() && self.mail().waiting_for_book(scope).await {
            self.wait_for_first_book().await;
        }
    }

    /// Subscribe before inspecting the book. Whether the watch answers or
    /// times out, only the ordinary permission check can authorize a call.
    pub(crate) async fn wait_for_first_book(&self) {
        let next = self.first_book.notified();
        if self.awaiting_first_book() {
            let _ = tokio::time::timeout(Duration::from_secs(5), next).await;
        }
    }

    pub(super) fn key_book_lost(&self) {
        let mut records = self.records();
        Arc::make_mut(&mut records.book).lost();
        records.current_group = false;
        records.group_changes += 1;
        self.publish_mail_membership(&records);
        records.asked = None;
        // The lost watch invalidated the question. Its retry delay must not
        // postpone the first question on the replacement watch.
        records.asked_for_all = None;
        records.no_book_since.get_or_insert_with(Instant::now);
        self.show_health(&records);
    }
}

impl AgentGrants {
    /// Follow the key book, and open the watch again whenever it has ended.
    pub(super) async fn run_key_book_watch(&self) {
        let mut pause = FIRST_PAUSE;
        loop {
            let opened = Instant::now();
            self.follow_key_book().await;
            // Also when it never opened, so that health can say how long that lasts.
            self.fleet.key_book_lost();
            // One that ends again at once is no reason to begin with the short pauses.
            if opened.elapsed() > LAST_PAUSE {
                pause = FIRST_PAUSE;
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(LAST_PAUSE);
        }
    }

    async fn follow_key_book(&self) {
        let Some(carrier) = self.fleet.carrier.get() else {
            return;
        };
        let Ok(mut watch) = carrier.watch_key_book().await else {
            return;
        };
        // The book comes at once. If it doesn't, nobody is there who would send it.
        let first = tokio::time::timeout(carrier::LIMIT, watch.next()).await;
        let mut next = first.ok().flatten();
        while let Some(message) = next {
            self.take_key_book(&message).await;
            next = watch.next().await;
        }
    }

    /// If the message changed something, every record is looked at again in the same
    /// step, and a new group is saved with the result. A save that fails is tried again
    /// by the outbox.
    pub(super) async fn take_key_book(&self, message: &[u8]) {
        // The email rules first, then the records, as for every step.
        let mut mail = self.fleet.mail().lock().await;
        crate::blocking_permits::block_in_place_if_supported(|| {
            let mut records = self.fleet.records();
            let waiting = records.book.awaits_first_book();
            records.hear(message);
            self.fleet.publish_mail_membership(&records);
            if records.look_again {
                let step = self.fleet_step_locked(&mut mail, &mut records, None, |_| Ok(()));
                if step.is_err() && records.book.hold().is_some() {
                    // A full disk must not let yesterday's rows keep counting.
                    // If the hold disappears before the retry, the next saved
                    // step must still require a new delivery of all removals.
                    records.group_changed = true;
                    records.paused = true;
                    mail.pause_shared_rows();
                    self.pause_shared_rows();
                }
            }
            if waiting && !records.book.awaits_first_book() {
                self.fleet.first_book.notify_waiters();
            }
            self.fleet.show_health(&records);
        });
        drop(mail);
        self.fleet.work.notify_one();
    }
}
