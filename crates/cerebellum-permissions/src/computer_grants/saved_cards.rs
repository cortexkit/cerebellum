//! An app's card outlives a restart of this module: what its answer writes is saved
//! with the card, and its question is put together again from that.
//!
//! The mouse and keyboard, a sign-in window and an app that is allowed only until it
//! closes end with the process, so their cards are taken back after a restart.

use super::*;
use crate::agent_grants::GrantSubject;
use crate::cingulate_client::desk::{OptionWrite, SavedWrite};
use crate::cingulate_client::subject::app_parts;

const OPTIONS: [&str; 5] = [
    ALLOW_ONCE,
    ALLOW_30M,
    ALLOW_ALWAYS,
    COMPUTER_30M,
    COMPUTER_ALWAYS,
];

fn option_write(option: &'static str, app: &str) -> OptionWrite {
    OptionWrite {
        option: option.into(),
        subjects: match option {
            ALLOW_ONCE => Vec::new(),
            COMPUTER_30M | COMPUTER_ALWAYS => vec![GrantSubject::WholeComputer],
            _ => vec![GrantSubject::App(app.to_owned())],
        },
        level: 4,
        hazards: Vec::new(),
        lasting: matches!(option, ALLOW_ALWAYS | COMPUTER_ALWAYS),
    }
}

/// What each option of an app's card writes, in the card's order. `None` for a card
/// about something else, or with an option that this version doesn't know.
pub(crate) fn app_writes(subject: &str, grant_ids: &[String]) -> Option<Vec<OptionWrite>> {
    let (_, app, _) = app_parts(subject)?;
    grant_ids
        .iter()
        .map(|id| {
            let option = OPTIONS.into_iter().find(|option| option == id)?;
            Some(option_write(option, &app))
        })
        .collect()
}

impl ComputerGrants {
    /// Save with the card what its answer writes, if it's a card about an app.
    pub(super) fn save_app_write(&self, desk: &ConsentDesk, ask_id: &str) {
        let write = {
            let state = lock(&self.state);
            let Some(question) = state.questions.get(ask_id) else {
                return;
            };
            let Subject::App {
                bundle_identity, ..
            } = &question.subject
            else {
                return;
            };
            let options = question.offered.iter().filter(|option| **option != DENY);
            let options = options.map(|option| option_write(option, bundle_identity));
            let known = question.holder.clone().zip(question.identity.as_ref());
            known
                .zip(self.agent_grants.machine_uuid())
                .map(|((holder, identity), machine)| {
                    let raised = self.agent_grants.moment();
                    SavedWrite::app(holder, machine, raised, options.collect(), identity)
                })
        };
        if let Some(write) = write {
            desk.save_write(ask_id, write);
        }
    }

    /// Put the question of a card together again whose memory is gone. From here on it
    /// is answered and joined like any other.
    pub(super) fn restore_question(&self, card: &RaisedCard) -> bool {
        let Some(write) = card.write() else {
            return false;
        };
        let (Some(identity), Some((conversation_key, bundle_identity, device_check))) =
            (write.app.clone(), app_parts(&card.subject))
        else {
            return false;
        };
        if self.agent_grants.machine_uuid() != Some(&write.machine) {
            return false;
        }
        let subject = Subject::App {
            conversation_key,
            bundle_identity,
        };
        let known = |id: &String| OPTIONS.into_iter().find(|option| option == id);
        let mut offered: Vec<_> = card.grant_ids.iter().filter_map(known).collect();
        offered.push(DENY);
        let mut state = lock(&self.state);
        if !card.lifecycle.chat_over {
            // A chat that comes later can have the same conversation. It gets a card of
            // its own.
            state
                .open_by_subject
                .insert((subject.clone(), device_check), card.elicitation_id.clone());
        }
        state.questions.insert(
            card.elicitation_id.clone(),
            OpenQuestion {
                device_check,
                #[cfg(any(windows, test, permission_fixtures))]
                process_code: None,
                holder: Some(write.holder.clone()),
                subject,
                offered,
                identity: Some(identity.into()),
                parked: BTreeSet::new(),
                next_waiter: 0,
                settled: watch::channel(None).0,
                completion: Arc::new(watch::channel(false).0),
                login: None,
                restored: true,
            },
        );
        true
    }

    /// Whether the time of this answer can be measured. The elapsed clock starts anew
    /// with the computer, so after a restart both clocks have to agree about it.
    pub(super) fn can_be_timed(&self, open: &AnsweredQuestion) -> bool {
        !open.restored
            || crate::cingulate_client::answer_time::answered_in_this_run(
                self.agent_grants.moment(),
            )
    }
}
