//! Which signed permissions make sense on this computer, and what they allow.
//!
//! The guard library checks signatures, addresses, replacements and removals. It
//! asks only one question here: does this version of the program know what the
//! person was shown and allowed? The answer is yes or never. Nothing about a
//! permission can become right later, except by an update, and after one every
//! held record is looked at again.
//!
//! Two kinds are known: a website in the Fonso's own browser, and emails that
//! Apple Mail sends ([`super::mail`]). A "Don't allow" isn't asked about here: it
//! counts whatever this version knows.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use cingulate_grant::{
    resource_label, valid_row_key, Decision, GrantInput, GrantPayload, Holder, Resource,
    ResourceKind, Row, RowInput, Subject, SubjectKind,
};
use cortexkit_fleet_guard::{Grant, InEffect, Review, Rules};

use super::levels::{definition, definition_of, Definition, DEFINITIONS};
use super::mail::{self, MailRow};
use crate::agent_grants::shared_rows::{self, RecordOf, SharedRow, SharedTerms};
use crate::agent_grants::{AgentGrant, GrantSubject};
use crate::authorization::{HazardClass, Severity};
use crate::browser_standing_grants::{domain_scope, origin_is_public, MAX_ALL_SITES_LEVEL};
use crate::classification::canonical_grant_origin;
use crate::deleted_fonso::EndedAgents;
use crate::email_rules::shared::{SharedAllow, ACCOUNT_PREFIX};

/// The module id under which records are issued for this program.
pub(super) const ISSUER: &str = "cerebellum";

/// The subject of every website permission.
pub(crate) const BROWSER: &str = "browser";
/// What a person reads for it.
pub(crate) const BROWSER_NAME: &str = "the Fonso's own browser";

/// More sites than one card asks about. The sending addresses of one computer are
/// fewer.
pub(super) const MAX_ROWS: usize = 16;

// These words travel in the signed answer about a record, and the apps turn them
// into sentences. They say nothing about the site or the Fonso.
pub(super) const ACTION_UNKNOWN: &str = "action_unknown";
const AGENT_DELETED: &str = "agent_deleted";
const HOLDER_UNSUPPORTED: &str = "holder_unsupported";
const SITE_NOT_PUBLIC: &str = "site_not_public";
pub(super) const SUBJECT_UNSUPPORTED: &str = "subject_unsupported";
pub(super) const TERMS_UNSUPPORTED: &str = "terms_unsupported";

struct ReadRow {
    agent_id: String,
    allows: Allows,
}

enum Allows {
    Website {
        subject: GrantSubject,
        level: &'static Definition,
    },
    Mail(MailRow),
}

impl Allows {
    /// Whether one choice of the person can hold both. Several sites on one card
    /// have one level, and several sending addresses have the same recipients.
    fn is_one_choice_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Website { level, .. }, Self::Website { level: other, .. }) => {
                level.id == other.id
            }
            (Self::Mail(row), Self::Mail(other)) => row.recipients == other.recipients,
            _ => false,
        }
    }
}

impl ReadRow {
    /// The Fonso and the site, for a website.
    fn website(&self) -> Option<Website> {
        match &self.allows {
            Allows::Website { subject, .. } => Some((self.agent_id.clone(), subject.clone())),
            Allows::Mail(_) => None,
        }
    }
}

/// The Fonso and the site of a website permission.
pub(super) type Website = (String, GrantSubject);

/// The same for a row of a permission that doesn't count, if this version can read it.
pub(super) fn website_of(row: &Row) -> Option<Website> {
    read_row(row).ok()?.website()
}

/// The Fonso and the site that the key of a row names. It works for any key, also of a row
/// that isn't here.
pub(super) fn website_of_key(row_key: &str) -> Option<Website> {
    let mut parts = row_key.split('|').map(plain);
    let (agent, subject, site) = (parts.next()?, parts.next()?, parts.next()?);
    let known =
        subject == format!("ability:{BROWSER}") && parts.next().is_none() && valid_row_key(row_key);
    let agent = agent.strip_prefix("agent:")?;
    let site = site_of_key(site.strip_prefix("website:")?)?;
    known.then(|| (agent.to_owned(), site))
}

/// The Fonso and the sending address of the row with this key, if it's about emails.
pub(super) fn sender_of_key(row_key: &str) -> Option<(String, String)> {
    let mut parts = row_key.split('|').map(plain);
    let (agent, subject) = (parts.next()?, parts.next()?);
    let sender = subject.strip_prefix(&format!("connection:{ACCOUNT_PREFIX}"))?;
    let agent = agent.strip_prefix("agent:")?;
    valid_row_key(row_key).then(|| (agent.to_owned(), sender.to_owned()))
}

/// What the library's list of rows in effect leaves out.
struct ReadGrant {
    issued_at_ms: u64,
    computers: Vec<String>,
    /// The row's place in the record, by its key.
    rows: BTreeMap<String, (usize, ReadRow)>,
}

pub(super) struct Known<'a> {
    ended: &'a EndedAgents,
    /// Every grant that made sense during this step. The library looks at each
    /// grant that it counts, so each of those is in here.
    read: RefCell<BTreeMap<String, ReadGrant>>,
}

impl<'a> Known<'a> {
    pub(super) fn new(ended: &'a EndedAgents) -> Self {
        Self {
            ended,
            read: RefCell::default(),
        }
    }

    /// The rows in effect as this program enforces them: those for websites, and
    /// those for Apple Mail. Each grant gets rows of its own, also where two allow
    /// the same, so that each can be removed by itself. Without this computer's own
    /// id no website is allowed, as with its own answers.
    pub(super) fn rows(
        &self,
        in_effect: &InEffect,
        machine_uuid: Option<&str>,
    ) -> (Vec<SharedRow>, Vec<SharedAllow>) {
        let read = self.read.borrow();
        let (mut websites, mut mail) = (Vec::new(), Vec::new());
        for row in &in_effect.rows {
            for grant in &row.grants {
                let Some(known) = read.get(&grant.id) else {
                    continue;
                };
                let Some((index, terms)) = known.rows.get(&row.row_key) else {
                    continue;
                };
                let record = RecordOf {
                    grant_id: grant.id.clone(),
                    record_digest: grant.digest.clone(),
                    row_key: row.row_key.clone(),
                    computers: known.computers.clone(),
                };
                match &terms.allows {
                    Allows::Website { subject, level } => {
                        websites.extend(machine_uuid.and_then(|machine_uuid| {
                            SharedRow::new(
                                machine_uuid,
                                SharedTerms {
                                    index: *index,
                                    agent_id: terms.agent_id.clone(),
                                    subject: subject.clone(),
                                    severity: level.severity,
                                    hazards: level.hazards,
                                    granted_at_ms: known.issued_at_ms,
                                },
                                record,
                                row.paused,
                            )
                        }));
                    }
                    Allows::Mail(allowed) => mail.push(SharedAllow {
                        id: shared_rows::row_id(&grant.id, *index),
                        agent_id: terms.agent_id.clone(),
                        sender: allowed.sender.clone(),
                        recipients: allowed.recipients.clone(),
                        granted_at_ms: known.issued_at_ms,
                        record,
                        paused: row.paused,
                    }),
                }
            }
        }
        (websites, mail)
    }

    /// The place of this row in a permission that counts, and what it's about.
    pub(super) fn place_of(&self, grant_id: &str, key: &str) -> Option<(usize, Option<Website>)> {
        let read = self.read.borrow();
        let (index, row) = read.get(grant_id)?.rows.get(key)?;
        Some((*index, row.website()))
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
        // Several rows are one answer to one card: one Fonso, and one choice.
        let mut read = rows.values().map(|(_, row)| row);
        let same = read.next().is_some_and(|first| {
            read.all(|row| {
                row.agent_id == first.agent_id && row.allows.is_one_choice_with(&first.allows)
            })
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

impl Rules for Known<'_> {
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

/// The Fonso that a row is for.
pub(super) fn agent_of(row: &Row) -> Result<&String, &'static str> {
    match row.holder() {
        Holder::Agent {
            agent_id,
            workers: None,
        } => Ok(agent_id),
        // A worker's permission lasts 30 minutes at most, so it's never a record.
        _ => Err(HOLDER_UNSUPPORTED),
    }
}

fn read_row(row: &Row) -> Result<ReadRow, &'static str> {
    let agent_id = agent_of(row)?;
    let allows = if row.subject().kind == SubjectKind::Connection {
        Allows::Mail(mail::read_row(row)?)
    } else {
        read_website(row)?
    };
    Ok(ReadRow {
        agent_id: agent_id.clone(),
        allows,
    })
}

fn read_website(row: &Row) -> Result<Allows, &'static str> {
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
    Ok(Allows::Website { subject, level })
}

/// One lasting choice on a card about websites: which Fonso may do what, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WebsiteChoice {
    pub(crate) agent_id: String,
    /// Each of them once.
    pub(crate) sites: Vec<GrantSubject>,
    pub(crate) severity: Severity,
    pub(crate) hazards: BTreeSet<HazardClass>,
}

impl WebsiteChoice {
    /// The choice as the rows of a record. `None` if [`read_website`] would refuse
    /// one of them, so nothing is offered that no computer would take in.
    pub(super) fn rows(&self) -> Option<Vec<RowInput>> {
        let level = definition_of(self.severity, &self.hazards)?;
        if !(1..=MAX_ROWS).contains(&self.sites.len()) {
            return None;
        }
        self.sites
            .iter()
            .map(|site| {
                let key = website_key(site)?;
                let website = Resource {
                    kind: ResourceKind::Website,
                    label: resource_label(ResourceKind::Website, &key)?,
                    key,
                };
                (public_subject(&website).as_ref() == Some(site)).then(|| RowInput {
                    holder: Holder::Agent {
                        agent_id: self.agent_id.clone(),
                        workers: None,
                    },
                    subject: Subject {
                        kind: SubjectKind::Ability,
                        id: BROWSER.into(),
                        destination: None,
                    },
                    resource: Some(website),
                    actions: vec![level.action()],
                    groups: Vec::new(),
                    methods: None,
                })
            })
            .collect()
    }

    /// Whether this row allows its Fonso nothing more than the choice does: it's for one of
    /// the same sites, with the same or a lower level.
    pub(super) fn covers(&self, row: &AgentGrant) -> bool {
        row.holder.agent_id() == self.agent_id
            && self.sites.contains(&row.subject)
            && self.severity.covers(row.browser_severity())
            && row.hazards.iter().all(|one| self.hazards.contains(one))
    }

    /// Whether a signed permission says exactly this and nothing else.
    pub(super) fn is_said_by(&self, payload: &GrantPayload) -> bool {
        let Some(level) = definition_of(self.severity, &self.hazards) else {
            return false;
        };
        let mut said = Vec::new();
        for row in payload.rows() {
            match read_row(row) {
                Ok(ReadRow {
                    agent_id,
                    allows:
                        Allows::Website {
                            subject,
                            level: other,
                        },
                }) if agent_id == self.agent_id && other.id == level.id => said.push(subject),
                _ => return false,
            }
        }
        payload.decision() == Decision::Use
            && payload.expires_at_ms().is_none()
            && said.len() == self.sites.len()
            && self.sites.iter().all(|site| said.contains(site))
    }
}

/// What each row of a signed permission allows, and the row's key. Only for one that is a
/// choice about websites.
pub(super) fn sites_of(payload: &GrantPayload) -> Vec<(GrantSubject, String)> {
    let rows = payload.rows().iter();
    rows.filter_map(|row| match read_row(row).ok()?.allows {
        Allows::Website { subject, .. } => Some((subject, row.row_key().to_owned())),
        Allows::Mail(_) => None,
    })
    .collect()
}

/// The key of the row in which a permission allows this Fonso this site, at whatever level.
/// `None` if this version takes in no permission for the site.
pub(super) fn row_key_of(agent_id: &str, site: &GrantSubject) -> Option<String> {
    // The key names no level, so any of them gives it.
    let level = DEFINITIONS.first()?;
    let choice = WebsiteChoice {
        agent_id: agent_id.to_owned(),
        sites: vec![site.clone()],
        severity: level.severity,
        hazards: level.hazards.iter().copied().collect(),
    };
    // Only the library writes keys, and only as a part of a whole permission. Nobody gets
    // this one.
    const NOBODY: &str = "00000000000000000000000000000000";
    let payload = GrantPayload::encode(
        GrantInput {
            grant_id: NOBODY.into(),
            issuer: ISSUER.into(),
            decision: Decision::Use,
            rows: choice.rows()?,
            computers: vec![NOBODY.into()],
            expires_at_ms: None,
            replaces: Vec::new(),
        },
        0,
    );
    Some(payload.ok()?.rows().first()?.row_key().to_owned())
}

/// The opposite of [`public_subject`].
fn website_key(site: &GrantSubject) -> Option<String> {
    match site {
        GrantSubject::AllSites => Some("public".into()),
        GrantSubject::Domain(domain) => Some(format!("domain:{domain}")),
        GrantSubject::Origin(origin) => Some(format!("site:{origin}")),
        GrantSubject::App(_) | GrantSubject::WholeComputer => None,
    }
}

/// The subject of the rows with this key, as a removal names it. `None` for a key
/// that no row of this program can have.
pub(super) fn subject_of(row_key: &str) -> Option<String> {
    let subject = row_key.split('|').nth(1)?;
    let known = subject == format!("ability:{BROWSER}")
        || subject.starts_with(&format!("connection:{ACCOUNT_PREFIX}"));
    (known && valid_row_key(row_key)).then(|| plain(subject))
}

/// A part of a key as it was before it became one. A key writes these three characters
/// differently, and an address may have each of them. The percent sign has to come last.
fn plain(part: &str) -> String {
    part.replace("%7C", "|")
        .replace("%2A", "*")
        .replace("%25", "%")
}

/// The site, if it's public by the rule that also decides about "eligible public
/// sites". The name of a machine in somebody's own network means another machine
/// on every computer.
fn public_subject(website: &Resource) -> Option<GrantSubject> {
    site_of_key(&website.key)
}

fn site_of_key(key: &str) -> Option<GrantSubject> {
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
