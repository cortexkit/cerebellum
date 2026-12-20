use serde::Serialize;
use serde_json::Value;

use crate::{
    caps,
    cursor::{CursorContext, MailChoicesCursor},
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

impl From<ScopeChoice> for Choice {
    fn from(choice: ScopeChoice) -> Self {
        Self {
            id: choice.id,
            label: choice.label,
            detail: choice.detail,
            kind: choice.kind,
            account: choice.account,
        }
    }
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
    let (mut last, mail_cursor) = if token == Token::Mail {
        let cursor = cursor
            .map(|cursor| MailChoicesCursor::decode(key, cursor))
            .transpose()
            .map_err(failed)?;
        if cursor.as_ref().is_some_and(MailChoicesCursor::is_terminal) {
            return Err(ErrorCode::AbilitySourceFailed);
        }
        (None, cursor)
    } else {
        (context.seek(cursor).map_err(failed)?, None)
    };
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
        choices.push(ScopeChoice {
            id,
            label,
            detail,
            kind,
            account,
        });
    }
    choices.sort_by(|a, b| a.id.as_bytes().cmp(b.id.as_bytes()));
    let revision = (token == Token::Mail).then(|| MailChoicesCursor::revision_for(key, &choices));
    if let Some(cursor) = mail_cursor {
        if Some(cursor.revision()) != revision {
            return Err(ErrorCode::AbilitySourceFailed);
        }
        let id = cursor.last_id().ok_or(ErrorCode::AbilitySourceFailed)?;
        let index = choices
            .binary_search_by(|choice| choice.id.as_str().cmp(id))
            .map_err(|_| ErrorCode::AbilitySourceFailed)?;
        if index + 1 == choices.len() {
            return Err(ErrorCode::AbilitySourceFailed);
        }
        last = Some(SortKey {
            time_ms: None,
            id: id.into(),
        });
    }
    let choices = choices.into_iter().map(Choice::from).collect();
    let (choices, next_cursor) = cut_page(
        choices,
        limit,
        &context,
        last.as_ref(),
        |choice: &Choice| SortKey {
            time_ms: None,
            id: choice.id.clone(),
        },
    )
    .map_err(failed)?;
    let next_cursor = match revision {
        Some(revision) => Some(
            MailChoicesCursor::encode(
                key,
                revision,
                choices.last().map(|choice| choice.id.as_str()),
                next_cursor.is_none(),
            )
            .map_err(failed)?,
        ),
        None => next_cursor,
    };
    serde_json::to_value(ChoicePage {
        choices,
        next_cursor,
    })
    .map_err(|_| ErrorCode::AbilitySourceFailed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mailboxes::MacMailPick;

    const FIRST_UUID: &str = "00000000-0000-0000-0000-000000000001";
    const SECOND_UUID: &str = "00000000-0000-0000-0000-000000000002";

    fn mail_pick(uuid: &str, name: &str) -> ScopeChoice {
        let address = "account@example.invalid";
        ScopeChoice {
            id: MacMailPick::encode(uuid, name, address).unwrap(),
            label: name.into(),
            detail: Some(address.into()),
            kind: None,
            account: Some(name.into()),
        }
    }

    fn mail_page(choices: Vec<ScopeChoice>, cursor: Option<&str>) -> Result<Value, ErrorCode> {
        choice_page(
            Token::Mail,
            Token::Mail.info().scope_key,
            Some(1),
            cursor,
            || Ok(choices),
        )
    }

    #[test]
    fn mail_choices_refuse_renames_and_disappearance_between_pages() {
        let mut renamed = [
            mail_pick(FIRST_UUID, "First"),
            mail_pick(FIRST_UUID, "Renamed"),
        ];
        renamed.sort_by(|a, b| a.id.cmp(&b.id));
        let second = mail_pick(SECOND_UUID, "Second");
        for (offered, replacement) in [(&renamed[0], &renamed[1]), (&renamed[1], &renamed[0])] {
            let first = mail_page(vec![second.clone(), offered.clone()], None).unwrap();
            assert_eq!(first["choices"][0]["id"], offered.id);
            let cursor = first["next_cursor"].as_str().unwrap();
            let renamed = mail_page(vec![second.clone(), replacement.clone()], Some(cursor));
            assert!(
                matches!(renamed, Err(ErrorCode::AbilitySourceFailed)),
                "an account rename must invalidate the previous page: {renamed:?}"
            );
            let disappeared = mail_page(vec![second.clone()], Some(cursor));
            assert!(
                matches!(disappeared, Err(ErrorCode::AbilitySourceFailed)),
                "a disappeared account must invalidate the previous page: {disappeared:?}"
            );
        }
    }

    #[test]
    fn mail_choices_bind_raw_metadata_even_when_ids_do_not_change() {
        let first = mail_pick(FIRST_UUID, "First");
        let second = mail_pick(SECOND_UUID, "Second");
        let first_page = mail_page(vec![second.clone(), first.clone()], None).unwrap();
        let cursor = first_page["next_cursor"].as_str().unwrap();
        // Change only one field at a time, including fields on the page already sent.
        for changed in [
            ScopeChoice {
                label: "Changed".into(),
                ..first.clone()
            },
            ScopeChoice {
                detail: None,
                ..first.clone()
            },
            ScopeChoice {
                account: Some(String::new()),
                ..first.clone()
            },
        ] {
            let reply = mail_page(vec![changed, second.clone()], Some(cursor));
            assert!(
                matches!(reply, Err(ErrorCode::AbilitySourceFailed)),
                "{reply:?}"
            );
        }
    }

    #[test]
    fn mail_choices_only_resume_from_a_valid_nonterminal_position() {
        let first = mail_pick(FIRST_UUID, "First");
        let second = mail_pick(SECOND_UUID, "Second");
        let choices = vec![first.clone(), second.clone()];
        let page = mail_page(choices.clone(), None).unwrap();
        let raw = page["next_cursor"].as_str().unwrap();
        let key = Token::Mail.info().scope_key;
        let cursor = MailChoicesCursor::decode(key, raw).unwrap();
        assert_eq!(cursor.last_id(), Some(first.id.as_str()));
        assert!(!cursor.is_terminal());

        let last = mail_page(vec![second.clone(), first.clone()], Some(raw)).unwrap();
        assert_eq!(last["choices"][0]["id"], second.id);
        let terminal = last["next_cursor"].as_str().unwrap();
        let proof = MailChoicesCursor::decode(key, terminal).unwrap();
        assert_eq!(proof.revision(), cursor.revision());
        assert_eq!(proof.last_id(), Some(second.id.as_str()));
        assert!(proof.is_terminal());

        let legacy = CursorContext::for_choices(Token::Mail, key).unwrap();
        assert!(legacy.validate_choice_position(raw, &first.id).is_err());
        assert!(legacy
            .validate_choice_position(terminal, &second.id)
            .is_err());
        let legacy = legacy
            .encode(SortKey {
                time_ms: None,
                id: first.id,
            })
            .unwrap();
        let absent = mail_pick(FIRST_UUID, "Not offered");
        let wrong_position =
            MailChoicesCursor::encode(key, cursor.revision(), Some(&absent.id), false).unwrap();
        let after_end =
            MailChoicesCursor::encode(key, cursor.revision(), Some(&second.id), false).unwrap();
        for invalid in ["!", &legacy, &wrong_position, &after_end, terminal] {
            let reply = mail_page(choices.clone(), Some(invalid));
            assert!(
                matches!(reply, Err(ErrorCode::AbilitySourceFailed)),
                "{reply:?}"
            );
        }
    }
}
