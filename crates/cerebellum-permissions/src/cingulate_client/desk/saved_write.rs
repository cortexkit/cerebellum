//! What an answer to a card would write, saved with the card.
//!
//! The question that a card asks lives in memory. Without this, an answer that
//! came after a restart would be thrown away, and so would one that came after the
//! chat was over. So the finished write of each option is saved when the card goes
//! out: whose permission it is, what it covers and whether it ends by itself. Its
//! time isn't in it, because that counts from the answer.
//!
//! **When a chat is over,** its open cards go on: what the person allows "always" or
//! for 30 minutes belongs to the Fonso, not to the chat, and a card that they still
//! see and answer is an answer. We aren't told why a chat ended, and it makes no
//! difference. Three things end with it all the same. A yes for a single action has
//! nobody left who could do it. The card of a worker ends with the worker's session,
//! like its permissions. And a card that we decided to take back
//! ([`super::CardLifecycle::taken_back`]) allows nothing, whatever the person chooses before
//! Approvals has withdrawn it.
//!
//! The write is never trusted by itself. The card says independently which options
//! it had and what they were about, and a write that differs from that, that is
//! damaged, or that has a format this version doesn't know allows nothing. Then the
//! card is taken back and the Fonso asks again.

use serde::{Deserialize, Deserializer, Serialize};

use super::{agent_website_kind, lock, CardKind, ConsentDesk, RaisedCard};
use crate::agent_grants::{AgentGrant, GrantHolder, GrantSubject};
use crate::authorization::HazardClass;
use crate::cingulate_client::answer_time::Moment;
use crate::cingulate_client::live_call::SessionKey;
use crate::computer_grants::{app_writes, AppIdentity};
use crate::website_grants::website_writes;

const FORMAT: u64 = 1;

/// The write of one option. Without subjects it allows only the call that waits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OptionWrite {
    pub(crate) option: String,
    pub(crate) subjects: Vec<GrantSubject>,
    pub(crate) level: u8,
    pub(crate) hazards: Vec<HazardClass>,
    /// Whether it lasts until the person removes it. Otherwise it lasts for 30
    /// minutes from the answer.
    pub(crate) lasting: bool,
}

/// The app as it was signed when the card went out. Another program under the same
/// name doesn't get its permission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignedApp {
    pub(crate) team_id: Option<String>,
    pub(crate) designated_requirement: String,
    pub(crate) ad_hoc: bool,
    pub(crate) apple_anchored: bool,
}

impl From<&AppIdentity> for SignedApp {
    fn from(identity: &AppIdentity) -> Self {
        Self {
            team_id: identity.team_id.clone(),
            designated_requirement: identity.designated_requirement.clone(),
            ad_hoc: identity.ad_hoc,
            apple_anchored: identity.apple_anchored,
        }
    }
}

impl From<SignedApp> for AppIdentity {
    fn from(app: SignedApp) -> Self {
        Self {
            team_id: app.team_id,
            designated_requirement: app.designated_requirement,
            ad_hoc: app.ad_hoc,
            apple_anchored: app.apple_anchored,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedWrite {
    format: u64,
    pub(crate) holder: GrantHolder,
    pub(crate) machine: String,
    /// When the card went out, on both clocks. It places the answer after it.
    pub(crate) raised: Moment,
    pub(crate) options: Vec<OptionWrite>,
    pub(crate) app: Option<SignedApp>,
    /// The lasting website permissions that stood where this card would write when it
    /// went out. The answer replaces only these.
    pub(crate) before: Vec<AgentGrant>,
}

impl SavedWrite {
    pub(crate) fn app(
        holder: GrantHolder,
        machine: &str,
        raised: Moment,
        options: Vec<OptionWrite>,
        app: &AppIdentity,
    ) -> Self {
        Self {
            format: FORMAT,
            holder,
            machine: machine.to_owned(),
            raised,
            options,
            app: Some(app.into()),
            before: Vec::new(),
        }
    }

    pub(crate) fn websites(
        holder: GrantHolder,
        machine: &str,
        raised: Moment,
        options: Vec<OptionWrite>,
        before: Vec<AgentGrant>,
    ) -> Self {
        Self {
            format: FORMAT,
            holder,
            machine: machine.to_owned(),
            raised,
            options,
            app: None,
            before,
        }
    }

    /// Whether this is what the card offers, and nothing beyond it.
    fn fits(&self, card: &RaisedCard) -> bool {
        let owner = card.lifecycle.agent_id.as_deref() == Some(self.holder.agent_id())
            && match &self.holder {
                GrantHolder::Head { .. } => true,
                GrantHolder::Worker { scope_ref, .. } => {
                    *scope_ref == card.session.scope_ref
                        && self.options.iter().all(|option| !option.lasting)
                }
            };
        let offered = if agent_website_kind(card.kind) {
            website_writes(&card.subject, &card.grant_ids)
        } else if card.kind == CardKind::AppControl {
            app_writes(&card.subject, &card.grant_ids)
        } else {
            None
        };
        self.format == FORMAT
            && owner
            && offered.as_ref() == Some(&self.options)
            && self.app.is_some() == (card.kind == CardKind::AppControl)
            && self.before.iter().all(|row| {
                row.holder == self.holder
                    && row.machine_uuid == self.machine
                    && row.expires_at_ms.is_none()
            })
    }
}

/// One that can't be read counts as none. It must never make the other cards
/// unreadable.
pub(super) fn tolerant<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<SavedWrite>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

impl RaisedCard {
    /// What the card's answer writes, if that is known and is what the card offered.
    pub fn write(&self) -> Option<&SavedWrite> {
        self.lifecycle
            .saved_write
            .as_ref()
            .filter(|write| write.fits(self))
    }

    /// Whether an answer still counts after the chat is over.
    fn outlives_its_chat(&self) -> bool {
        let head = |holder: &GrantHolder| matches!(holder, GrantHolder::Head { .. });
        !self.applied
            && !self.lifecycle.taken_back
            && !self.lifecycle.answer_lost
            && if self.kind == CardKind::UserBrowserSite {
                self.lifecycle.deferred_use
                    && self
                        .lifecycle
                        .user_browser_grant
                        .as_ref()
                        .is_some_and(|grant| head(&grant.holder))
            } else {
                self.write().is_some_and(|write| head(&write.holder))
            }
    }
}

impl ConsentDesk {
    /// Save with a card what its answer writes. A write that doesn't fit the card isn't
    /// saved. Without one the card counts only in this run of the module.
    pub fn save_write(&self, id: &str, write: SavedWrite) {
        let kept = lock(&self.registry).get_mut(id).is_some_and(|card| {
            let fits = !card.applied && write.fits(card);
            if fits {
                card.lifecycle.saved_write = Some(write);
            }
            fits
        });
        if kept {
            let _ = self.save();
        }
    }

    /// What becomes of an open card whose chat is over. `false` when it is forgotten,
    /// as with an Approvals that lets only the chat itself read its answers.
    pub(super) fn keep_after_chat(&self, card: &mut RaisedCard, agent_gone: bool) -> bool {
        if card.applied || self.only_chats_read() || !super::writes_permission(card.kind) {
            return false;
        }
        if !agent_gone && card.outlives_its_chat() {
            card.lifecycle.chat_over = true;
            return true;
        }
        let takes_back = self.reads_own_cards();
        if takes_back {
            // The person can still see it. The module's reader takes it back.
            card.lifecycle.ended = true;
            card.lifecycle.taken_back = true;
        }
        takes_back
    }

    /// Whether nothing is lost with a restart while this card waits: its answer counts
    /// all the same. A program's call ends with the restart, though.
    #[cfg(any(test, permission_fixtures, target_os = "macos"))]
    pub(super) fn outlives_a_restart(&self, card: &RaisedCard) -> bool {
        self.reads_own_cards() && !card.lifecycle.program_waits && card.write().is_some()
    }

    /// Forget the open cards that went on after their chat. Nobody can read their
    /// answers from an older Approvals.
    pub fn forget_cards_without_a_chat(&self) {
        let ids: Vec<_> = lock(&self.registry)
            .values()
            .filter(|card| !card.applied && (card.lifecycle.chat_over || card.lifecycle.ended))
            .map(|card| card.elicitation_id.clone())
            .collect();
        if !ids.is_empty() {
            self.forget(&ids);
        }
    }

    /// Two chats can have the same conversation, one after the other. A card
    /// from the earlier chat, or one taken back, cannot answer the new call.
    pub(crate) fn can_join(&self, id: &str, session: &SessionKey) -> bool {
        self.raised(id)
            .is_some_and(|card| card.session == *session && !self.is_lost_to_a_call(&card))
    }
}
