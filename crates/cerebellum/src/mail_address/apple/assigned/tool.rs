use std::{collections::HashSet, sync::Mutex};

use super::{AppleMail, Failure, Loopback, RawMail, Result, Session};
use crate::mail_address::{
    apple::QuestionMode,
    assigned::{
        open::Opened,
        scan::{Reference, Revision, Row, Scan, ScanPage},
        Decide, Decision,
    },
    source::{
        checks::identity,
        tool::{Learned, NonMatch, Query, Question, Reading, Slot},
    },
};

pub(super) struct Selection {
    batch: Option<Arc<HashSet<[u8; 32]>>>,
    memory: Arc<Mutex<Slot>>,
    seen: Arc<HashSet<[u8; 32]>>,
    now: u64,
    excluded: Learned,
}

use std::{sync::Arc, time::Instant};

impl Selection {
    pub(super) fn includes(&self, account: &str, number: u64, second: i64) -> bool {
        let Ok(second) = u64::try_from(second) else {
            return false;
        };
        let id = identity(account, (number, second));
        self.batch
            .as_ref()
            .is_none_or(|members| members.contains(&id))
            && !self.seen.contains(&id)
            && !self.memory.lock().unwrap().excludes(&id, self.now)
    }

    pub(super) fn learn(
        &mut self,
        account: &str,
        keys: impl Iterator<Item = (u64, i64, NonMatch)>,
    ) {
        self.excluded.extend(
            keys.map(|(number, second, fact)| (identity(account, (number, second as u64)), fact)),
        );
    }
}

impl<R: RawMail> AppleMail<R> {
    pub(in crate::mail_address) fn read_assignment(
        &mut self,
        question: Question,
        deadline: Instant,
    ) -> Result<Reading> {
        if !(question.open)() {
            return Err(Failure::Deadline);
        }
        let mode = QuestionMode::Source(Arc::clone(&question.open));
        if !(question.authorize)() {
            return Ok(Reading::AuthorityChanged);
        }
        self.assigned_question_in_mode(
            deadline,
            mode,
            |result| matches!(result, Ok(Reading::Page(..) | Reading::Open(_))),
            |session| session.read_assignment(question),
        )
    }
}

impl<R: RawMail> Session<'_, R> {
    fn read_assignment(&self, question: Question) -> Result<Reading> {
        let binding = self
            .inventory(Loopback::Refuse)?
            .checked_address(&question.machine, &question.address_id, &question.address)
            .map_err(Failure::Selection)?;
        let revision = Revision(question.revision.to_string());
        let address = question.address;
        let rules = question.rules;
        let decide: Box<Decide> = Box::new(move |facts, second| {
            if rules.admits(&address, facts, second) {
                Decision::Match
            } else {
                Decision::NoMatch
            }
        });
        match question.query {
            Query::List {
                range,
                resume,
                batch,
                memory,
                seen,
                now,
            } => {
                let scan = Scan {
                    binding,
                    revision,
                    query: range,
                    continuation: resume.as_deref().cloned(),
                    decide,
                };
                let start = scan.start()?;
                let mut selection = Selection {
                    batch,
                    memory,
                    seen,
                    now,
                    excluded: Vec::new(),
                };
                let page = self.scan(&scan, Loopback::Refuse, &start, Some(&mut selection))?;
                Ok(match page {
                    ScanPage::Complete(page) => Reading::Page(page.rows, None, selection.excluded),
                    ScanPage::More(page, next) => {
                        Reading::Page(page.rows, Some(Arc::new(next)), selection.excluded)
                    }
                    ScanPage::Incomplete(..) => Reading::Progress(selection.excluded),
                })
            }
            Query::Open(proof) => {
                let (mail, body) = self.open_again(&binding, proof, decide.as_ref())?;
                Ok(Reading::Open(Box::new(Opened {
                    row: Row {
                        reference: Reference {
                            binding,
                            #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
                            revision,
                            checked: mail,
                        },
                    },
                    body,
                })))
            }
        }
    }
}
