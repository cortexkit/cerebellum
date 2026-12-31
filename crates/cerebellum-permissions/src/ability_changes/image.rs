use std::collections::{HashMap, HashSet};

use cerebellum_ability::changes::approval::RuleKey;
use cerebellum_ability::changes::target::{Caller, GrantGeneration, Sharing, SharingBinding};
use cerebellum_ability::changes::{Ability, Operation};
use cerebellum_ability::package::parse_json_with_unique_members;
use serde::{Deserialize, Serialize};

use super::{ReadError, FORMAT};

#[derive(Clone, Copy, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredAbility {
    Calendar,
    Contacts,
    Reminders,
    Notes,
}

impl StoredAbility {
    pub(crate) const ALL: [Self; 4] =
        [Self::Calendar, Self::Contacts, Self::Reminders, Self::Notes];

    pub(crate) fn is_offered(self) -> bool {
        self != Self::Notes || cfg!(all(notes_reviewed, organizer_changes_reviewed))
    }

    pub(crate) fn for_grant(name: &str) -> Option<Self> {
        match name {
            "@cortexkit/ability-calendar" => Some(Self::Calendar),
            "@cortexkit/ability-contacts" => Some(Self::Contacts),
            "@cortexkit/ability-reminders" => Some(Self::Reminders),
            "@cortexkit/ability-notes" => Some(Self::Notes),
            _ => None,
        }
    }
}

impl TryFrom<Ability> for StoredAbility {
    type Error = ();

    fn try_from(ability: Ability) -> Result<Self, Self::Error> {
        match ability {
            Ability::Calendar => Ok(Self::Calendar),
            Ability::Contacts => Ok(Self::Contacts),
            Ability::Reminders => Ok(Self::Reminders),
            Ability::Notes => Ok(Self::Notes),
        }
    }
}

impl From<StoredAbility> for Ability {
    fn from(ability: StoredAbility) -> Self {
        match ability {
            StoredAbility::Calendar => Self::Calendar,
            StoredAbility::Contacts => Self::Contacts,
            StoredAbility::Reminders => Self::Reminders,
            StoredAbility::Notes => Self::Notes,
        }
    }
}

macro_rules! stored_operations {
    ($($operation:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
        pub(crate) enum StoredOperation {
            $(#[serde(rename = $name)] $operation),+
        }

        impl From<StoredOperation> for Operation {
            fn from(operation: StoredOperation) -> Self {
                match operation {
                    $(StoredOperation::$operation => Self::$operation),+
                }
            }
        }

        impl TryFrom<Operation> for StoredOperation {
            type Error = ();

            fn try_from(operation: Operation) -> Result<Self, Self::Error> {
                match operation {
                    $(Operation::$operation => Ok(Self::$operation),)+
                    _ => Err(()),
                }
            }
        }
    };
}

stored_operations! {
    RemindersComplete => "reminders.complete",
    RemindersReopen => "reminders.reopen",
    RemindersCreate => "reminders.create",
    RemindersEdit => "reminders.edit",
    RemindersDelete => "reminders.delete",
    EventsCreate => "events.create",
    EventsEdit => "events.edit",
    EventsDelete => "events.delete",
    ContactsCreate => "contacts.create",
    ContactsEdit => "contacts.edit",
    ContactsDelete => "contacts.delete",
    NotesCreate => "notes.create",
    NotesAppend => "notes.append",
    NotesEdit => "notes.edit",
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OptIn {
    pub agent_id: String,
    pub ability: StoredAbility,
    pub generation: u64,
    pub grant_digest: String,
}

impl OptIn {
    pub(super) fn pair(&self) -> (&str, StoredAbility) {
        (&self.agent_id, self.ability)
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredCaller {
    pub computer: String,
    pub agent_id: String,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredKey {
    pub caller: StoredCaller,
    pub ability: StoredAbility,
    pub operation: StoredOperation,
    pub place: String,
    pub generation: u64,
    pub sharing: SharingBinding,
}

impl StoredKey {
    pub(super) fn from_rule_key(key: &RuleKey) -> Option<Self> {
        let operation = key.operation().try_into().ok()?;
        if key.ability() != key.operation().ability() {
            return None;
        }
        Some(Self {
            caller: StoredCaller {
                computer: key.caller().computer.clone(),
                agent_id: key.caller().fonso.clone(),
            },
            ability: key.ability().try_into().ok()?,
            operation,
            place: key.place().into(),
            generation: key.generation().0,
            sharing: key.sharing().clone(),
        })
    }

    pub(super) fn pair(&self) -> (&str, StoredAbility) {
        (&self.caller.agent_id, self.ability)
    }

    pub fn to_rule_key(&self) -> RuleKey {
        RuleKey::new(
            Caller {
                computer: self.caller.computer.clone(),
                fonso: self.caller.agent_id.clone(),
            },
            self.ability.into(),
            self.operation.into(),
            self.place.clone(),
            GrantGeneration(self.generation),
            self.sharing.clone(),
        )
    }

    pub(super) fn valid(&self) -> bool {
        Operation::from(self.operation).ability() == self.ability.into()
            && nonblank(&self.caller.computer)
            && self.sharing.contains_key(&self.place)
            && self.sharing.iter().all(|(place, sharing)| {
                nonblank(place)
                    && match sharing {
                        Sharing::Unknown => true,
                        Sharing::VerifiedShared(fact) | Sharing::VerifiedPrivate(fact) => {
                            nonblank(&fact.identity) && nonblank(&fact.revision)
                        }
                    }
            })
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Labels {
    pub place: String,
    pub account: String,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rule {
    pub id: String,
    pub rule_version: u64,
    pub created_at_ms: u64,
    pub key: StoredKey,
    pub labels: Labels,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document<O, R> {
    format: u64,
    highest_generation: u64,
    opt_ins: O,
    rules: R,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub(crate) struct Image {
    pub highest_generation: u64,
    pub opt_ins: Vec<OptIn>,
    pub rules: Vec<Rule>,
}

impl Image {
    pub(super) fn decode(bytes: &[u8]) -> Result<Self, ReadError> {
        let value = parse_json_with_unique_members(bytes).map_err(|_| ReadError::Invalid)?;
        if value["format"].as_u64().is_some_and(|v| v > FORMAT.version) {
            return Err(ReadError::Newer);
        }
        let doc: Document<Vec<OptIn>, Vec<Rule>> =
            serde_json::from_value(value).map_err(|_| ReadError::Invalid)?;
        let mut image = Self {
            highest_generation: doc.highest_generation,
            opt_ins: doc.opt_ins,
            rules: doc.rules,
        };
        if doc.format != FORMAT.version || !image.valid() {
            return Err(ReadError::Invalid);
        }
        image.sort_rows();
        Ok(image)
    }

    pub fn encode(&self) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec_pretty(&Document {
            format: FORMAT.version,
            highest_generation: self.highest_generation,
            opt_ins: &self.opt_ins,
            rules: &self.rules,
        })
    }

    pub fn sort_rows(&mut self) {
        self.opt_ins
            .sort_unstable_by(|a, b| a.pair().cmp(&b.pair()));
        self.rules.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    }

    pub fn valid(&self) -> bool {
        let mut opt_ins = HashMap::new();
        if !self.opt_ins.iter().all(|row| {
            nonblank(&row.agent_id)
                && nonblank(&row.grant_digest)
                && (1..=self.highest_generation).contains(&row.generation)
                && opt_ins.insert(row.pair(), row.generation).is_none()
        }) {
            return false;
        }

        let mut ids = HashSet::new();
        let mut keys = HashSet::new();
        self.rules.iter().all(|rule| {
            nonblank(&rule.id)
                && rule.rule_version != 0
                && rule.key.valid()
                && bound_to(&rule.key, &opt_ins)
                && ids.insert(&rule.id)
                && serde_json::to_vec(&rule.key).is_ok_and(|key| keys.insert(key))
        })
    }

    /// An interrupted write has authority only where both images agree. A
    /// rule cannot outlive the opt-in that made it possible.
    pub fn intersect(&mut self, other: &Self) {
        self.highest_generation = self.highest_generation.max(other.highest_generation);
        let other_opt_ins: HashMap<_, _> = other.opt_ins.iter().map(|r| (r.pair(), r)).collect();
        self.opt_ins
            .retain(|row| other_opt_ins.get(&row.pair()) == Some(&row));
        let opt_ins = self
            .opt_ins
            .iter()
            .map(|r| (r.pair(), r.generation))
            .collect();
        let other_rules: HashMap<_, _> = other.rules.iter().map(|r| (&r.id, r)).collect();
        self.rules
            .retain(|row| other_rules.get(&row.id) == Some(&row) && bound_to(&row.key, &opt_ins));
    }
}

fn bound_to(key: &StoredKey, opt_ins: &HashMap<(&str, StoredAbility), u64>) -> bool {
    opt_ins.get(&(key.caller.agent_id.as_str(), key.ability)) == Some(&key.generation)
}

fn nonblank(text: &str) -> bool {
    !text.trim().is_empty()
}
