use cerebellum_ability::page::{ScopeChoice, CHOICE_LABEL_BYTES};

pub(super) mod store;
pub(crate) use store::{assert_calls, choice_store, Calls};

/// An account as the helper sends it: cut to the serialized label bound.
pub(crate) fn cut(mut account: String) -> String {
    cerebellum_ability::caps::cut_string(&mut account, CHOICE_LABEL_BYTES);
    account
}

pub(crate) fn choice(
    id: impl Into<String>,
    label: impl Into<String>,
    account: Option<String>,
) -> ScopeChoice {
    ScopeChoice {
        id: id.into(),
        label: label.into(),
        kind: None,
        account,
        detail: None,
    }
}
