use serde::Serialize;
use serde_json::Value;

use crate::{
    caps,
    cursor::CursorContext,
    ids::validate_id,
    items::GroupKind,
    order::SortKey,
    page::{cut_page, ScopeChoice, CHOICE_LABEL_BYTES},
    schema::{DEFAULT_LIMIT, MAX_LIMIT},
    Token,
};

use super::ErrorCode;

// Unlike the public scope choices, these keep raw accounts so the host can
// qualify labels after it has seen all pages.
#[derive(Serialize)]
struct Choice {
    id: String,
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<GroupKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<String>,
}

#[derive(Serialize)]
struct ChoicePage {
    choices: Vec<Choice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

pub(super) fn choice_page(
    token: Token,
    key: &str,
    limit: Option<usize>,
    cursor: Option<&str>,
    source: impl FnOnce() -> Result<Vec<ScopeChoice>, ErrorCode>,
) -> Result<Value, ErrorCode> {
    let failed = |_| ErrorCode::AbilitySourceFailed;
    let context = CursorContext::for_choices(token, key).map_err(failed)?;
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ErrorCode::AbilitySourceFailed);
    }
    let last = context.seek(cursor).map_err(failed)?;
    let mut choices = Vec::new();
    for ScopeChoice {
        id,
        mut label,
        mut detail,
        kind,
        mut account,
    } in source()?
    {
        if validate_id("id", &id).is_err() {
            continue;
        }
        if (token == Token::Contacts) != kind.is_some() {
            return Err(ErrorCode::AbilitySourceFailed);
        }
        caps::cut_string(&mut label, CHOICE_LABEL_BYTES);
        // The host refuses a longer detail or account. The account only ever
        // qualifies a label.
        if let Some(detail) = &mut detail {
            caps::cut_string(detail, CHOICE_LABEL_BYTES);
        }
        if let Some(account) = &mut account {
            caps::cut_string(account, CHOICE_LABEL_BYTES);
        }
        choices.push(Choice {
            id,
            label,
            detail,
            kind,
            account,
        });
    }
    choices.sort_by(|a, b| a.id.as_bytes().cmp(b.id.as_bytes()));
    let (choices, next_cursor) =
        cut_page(choices, limit, &context, last.as_ref(), |choice| SortKey {
            time_ms: None,
            id: choice.id.clone(),
        })
        .map_err(failed)?;
    serde_json::to_value(ChoicePage {
        choices,
        next_cursor,
    })
    .map_err(|_| ErrorCode::AbilitySourceFailed)
}
