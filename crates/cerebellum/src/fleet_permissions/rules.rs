//! Which signed permissions make sense on this computer, and what they allow.
//!
//! The guard library checks signatures, addresses, replacements and removals. It
//! asks only one question here: does this version of the program know what the
//! person was shown and allowed? The answer is yes or never. Nothing about a
//! website permission can become right later, except by an update, and after one
//! every held record is looked at again.

use std::cell::RefCell;
use std::collections::BTreeMap;

use cingulate_grant::{Decision, Holder, Resource, ResourceKind, Row, SubjectKind};
use cortexkit_fleet_guard::{Grant, InEffect, Review, Rules};

use super::levels::{definition, Definition};
use crate::agent_grants::shared_rows::{RecordOf, SharedRow, SharedTerms};
use crate::agent_grants::GrantSubject;
use crate::browser_standing_grants::{domain_scope, origin_is_public, MAX_ALL_SITES_LEVEL};
use crate::classification::canonical_grant_origin;
use crate::deleted_fonso::EndedAgents;

/// The module id under which records are issued for this program.
pub(super) const ISSUER: &str = "cerebellum";

/// The subject of every website permission.
const BROWSER: &str = "browser";

/// More sites than one card asks about.
const MAX_ROWS: usize = 16;

// These words travel in the signed answer about a record, and the apps turn them
// into sentences. They say nothing about the site or the Fonso.
const ACTION_UNKNOWN: &str = "action_unknown";
const AGENT_DELETED: &str = "agent_deleted";
const HOLDER_UNSUPPORTED: &str = "holder_unsupported";
const SITE_NOT_PUBLIC: &str = "site_not_public";
const SUBJECT_UNSUPPORTED: &str = "subject_unsupported";
const TERMS_UNSUPPORTED: &str = "terms_unsupported";

struct ReadRow {
    agent_id: String,
    subject: GrantSubject,
    level: &'static Definition,
}

/// What the library's list of rows in effect leaves out.
struct ReadGrant {
    issued_at_ms: u64,
    computers: Vec<String>,
    /// The row's place in the record, by its key.
    rows: BTreeMap<String, (usize, ReadRow)>,
}

pub(super) struct Website<'a> {
    ended: &'a EndedAgents,
    /// Every grant that made sense during this step. The library looks at each
    /// grant that it counts, so each of those is in here.
    read: RefCell<BTreeMap<String, ReadGrant>>,
}

impl<'a> Website<'a> {
    pub(super) fn new(ended: &'a EndedAgents) -> Self {
        Self {
            ended,
            read: RefCell::default(),
        }
    }

    /// The rows in effect as this program enforces them. Each grant gets rows of
    /// its own, also where two allow the same, so that each can be removed by
    /// itself.
    pub(super) fn rows(&self, in_effect: &InEffect, machine_uuid: &str) -> Vec<SharedRow> {
        let read = self.read.borrow();
        let mut rows = Vec::new();
        for row in &in_effect.rows {
            for grant in &row.grants {
                let Some(known) = read.get(&grant.id) else {
                    continue;
                };
                let Some((index, terms)) = known.rows.get(&row.row_key) else {
                    continue;
                };
                rows.extend(SharedRow::new(
                    machine_uuid,
                    SharedTerms {
                        index: *index,
                        agent_id: terms.agent_id.clone(),
                        subject: terms.subject.clone(),
                        severity: terms.level.severity,
                        hazards: terms.level.hazards,
                        granted_at_ms: known.issued_at_ms,
                    },
                    RecordOf {
                        grant_id: grant.id.clone(),
                        record_digest: grant.digest.clone(),
                        row_key: row.row_key.clone(),
                        computers: known.computers.clone(),
                    },
                    row.paused,
                ));
            }
        }
        rows
    }

    fn read_grant(&self, grant: &Grant) -> Result<ReadGrant, &'static str> {
        let payload = grant.payload();
        if payload.decision() != Decision::Use
            || payload.expires_at_ms().is_some()
            || !(1..=MAX_ROWS).contains(&payload.rows().len())
        {
            return Err(TERMS_UNSUPPORTED);
        }
        let mut rows = BTreeMap::new();
        for (index, row) in payload.rows().iter().enumerate() {
            rows.insert(row.row_key().to_owned(), (index, read_row(row)?));
        }
        // Several sites on one card are one answer: one Fonso, one level.
        let mut read = rows.values().map(|(_, row)| row);
        let same = read.next().is_some_and(|first| {
            read.all(|row| row.agent_id == first.agent_id && row.level.id == first.level.id)
        });
        if !same {
            return Err(TERMS_UNSUPPORTED);
        }
        if rows
            .values()
            .any(|(_, row)| self.ended.contains(&row.agent_id))
        {
            return Err(AGENT_DELETED);
        }
        Ok(ReadGrant {
            issued_at_ms: grant.issued_at_ms(),
            computers: payload.computers().to_vec(),
            rows,
        })
    }
}

impl Rules for Website<'_> {
    const ISSUER: &'static str = ISSUER;

    fn review(&self, grant: &Grant) -> Review {
        match self.read_grant(grant) {
            Ok(read) => {
                self.read.borrow_mut().insert(grant.id().to_owned(), read);
                Review::Known
            }
            Err(reason) => Review::Never(reason),
        }
    }
}

fn read_row(row: &Row) -> Result<ReadRow, &'static str> {
    // A worker's permission lasts 30 minutes at most, so it's never a record.
    let Holder::Agent {
        agent_id,
        workers: None,
    } = row.holder()
    else {
        return Err(HOLDER_UNSUPPORTED);
    };
    let website = row
        .resource()
        .filter(|resource| resource.kind == ResourceKind::Website);
    let (SubjectKind::Ability, BROWSER, Some(website)) =
        (row.subject().kind, row.subject().id.as_str(), website)
    else {
        return Err(SUBJECT_UNSUPPORTED);
    };
    if row.methods().is_some() {
        return Err(TERMS_UNSUPPORTED);
    }
    let [action] = row.actions() else {
        return Err(TERMS_UNSUPPORTED);
    };
    let level = definition(action).ok_or(ACTION_UNKNOWN)?;
    let subject = public_subject(website).ok_or(SITE_NOT_PUBLIC)?;
    if subject == GrantSubject::AllSites
        && (level.severity.tier > MAX_ALL_SITES_LEVEL || !level.hazards.is_empty())
    {
        return Err(TERMS_UNSUPPORTED);
    }
    Ok(ReadRow {
        agent_id: agent_id.clone(),
        subject,
        level,
    })
}

/// The site, if it's public by the rule that also decides about "eligible public
/// sites". The name of a machine in somebody's own network means another machine
/// on every computer.
fn public_subject(website: &Resource) -> Option<GrantSubject> {
    let key = website.key.as_str();
    if key == "public" {
        return Some(GrantSubject::AllSites);
    }
    if let Some(domain) = key.strip_prefix("domain:") {
        return (domain_scope(&format!("https://{domain}")).as_deref() == Some(domain))
            .then(|| GrantSubject::Domain(domain.into()));
    }
    let origin = key.strip_prefix("site:")?;
    (canonical_grant_origin(origin).as_deref() == Some(origin) && origin_is_public(origin))
        .then(|| GrantSubject::Origin(origin.into()))
}
