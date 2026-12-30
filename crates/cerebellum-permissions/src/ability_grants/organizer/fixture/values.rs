use super::{ability_changes, image, mutations, store, withdrawals};

pub use ability_changes::{Phase, Step};
pub use image::{Labels, StoredAbility};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreState {
    Fresh,
    Usable,
    Recovering,
    Unreadable { newer: bool },
}

impl From<store::StoreState> for StoreState {
    fn from(state: store::StoreState) -> Self {
        match state {
            store::StoreState::Fresh => Self::Fresh,
            store::StoreState::Usable => Self::Usable,
            store::StoreState::Recovering => Self::Recovering,
            store::StoreState::Unreadable { newer } => Self::Unreadable { newer },
        }
    }
}

pub struct Rule {
    pub id: String,
    pub(super) inner: image::Rule,
}

impl Rule {
    pub(super) fn new(inner: image::Rule) -> Self {
        Self {
            id: inner.id.clone(),
            inner,
        }
    }
    pub fn key(&self) -> super::RuleKey {
        self.inner.key.to_rule_key()
    }
    pub fn labels(&self) -> Labels {
        self.inner.labels.clone()
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum SaveError {
    Unavailable,
    Unconfirmed,
}

impl From<ability_changes::SaveError> for SaveError {
    fn from(error: ability_changes::SaveError) -> Self {
        match error {
            ability_changes::SaveError::Unavailable => Self::Unavailable,
            ability_changes::SaveError::Unconfirmed => Self::Unconfirmed,
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum RuleSaveError {
    StaleGrant,
    AlreadyPresent,
    Store(SaveError),
}

impl From<mutations::RuleSaveError> for RuleSaveError {
    fn from(error: mutations::RuleSaveError) -> Self {
        match error {
            mutations::RuleSaveError::StaleGrant => Self::StaleGrant,
            mutations::RuleSaveError::AlreadyPresent => Self::AlreadyPresent,
            mutations::RuleSaveError::Store(error) => Self::Store(error.into()),
        }
    }
}

pub struct Attempt(pub(super) withdrawals::Attempt);

impl Attempt {
    pub async fn withdrawn(&self) {
        self.0.withdrawn().await;
    }
}
