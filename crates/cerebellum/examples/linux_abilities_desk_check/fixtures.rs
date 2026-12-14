use std::collections::BTreeSet;

use cerebellum_ability::Token;
use serde_json::{json, Value};

use super::Check;

#[derive(Clone, Copy)]
pub(super) struct Family {
    pub token: Token,
    pub label: &'static str,
    pub suffix: &'static str,
    pub ability: &'static str,
    pub action: &'static str,
}

pub(super) const FAMILIES: [Family; 3] = [
    Family {
        token: Token::Calendar,
        label: "Calendar (3 events, 4 occurrences)",
        suffix: "calendar",
        ability: "@cortexkit/ability-calendar",
        action: "events.list",
    },
    Family {
        token: Token::Reminders,
        label: "Reminders / Tasks (2 tasks)",
        suffix: "tasks",
        ability: "@cortexkit/ability-reminders",
        action: "reminders.list",
    },
    Family {
        token: Token::Contacts,
        label: "Contacts (3 contacts)",
        suffix: "contacts",
        ability: "@cortexkit/ability-contacts",
        action: "contacts.list",
    },
];

const JAN_1: i64 = 1_893_456_000_000; // 2030-01-01 00:00 UTC
const HOUR: i64 = 3_600_000;
const DAY: i64 = HOUR * 24;

impl Family {
    pub fn input(self) -> Value {
        match self.token {
            Token::Calendar => json!({"from_ms": JAN_1, "to_ms": JAN_1 + 4 * DAY}),
            Token::Reminders => json!({"include_completed": true}),
            Token::Contacts => json!({}),
            _ => unreachable!("only Linux EDS families"),
        }
    }

    pub fn expected(self, uid: &str) -> Vec<Value> {
        match self.token {
            Token::Calendar => [
                ("Fixture Alpha", JAN_1 + 9 * HOUR, false),
                ("Fixture Beta", JAN_1 + 11 * HOUR, false),
                ("Fixture Repeat", JAN_1 + DAY + 9 * HOUR, true),
                ("Fixture Repeat", JAN_1 + 2 * DAY + 9 * HOUR, true),
            ]
            .map(|(title, start, recurring)| {
                json!({"calendar": uid, "title": title, "start_ms": start,
                    "end_ms": start + HOUR, "all_day": false, "start_date": null,
                    "end_date": null, "location": "Fixture Room", "notes": "Fixture note",
                    "recurring": recurring, "truncated": []})
            })
            .into(),
            Token::Reminders => [
                ("Fixture Open", 0, None),
                ("Fixture Done", DAY, Some(JAN_1 + DAY + 10 * HOUR)),
            ]
            .map(|(title, offset, completed)| {
                json!({"list": uid, "title": title, "notes": "Fixture task",
                    "due_ms": JAN_1 + offset + 12 * HOUR, "completed": completed.is_some(),
                    "completed_ms": completed, "truncated": []})
            })
            .into(),
            Token::Contacts => [("Alpha", "alpha"), ("Beta", "beta"), ("Gamma", "gamma")]
                .map(|(given, mailbox)| {
                    json!({"groups": [uid], "given_name": given, "family_name": "Fixture",
                        "organization": "Fixture Organization", "phones": [], "truncated": [],
                        "emails": [{"label": "work", "value": format!("{mailbox}@example.invalid")}]})
                })
                .into(),
            _ => unreachable!("only Linux EDS families"),
        }
    }
}

pub(super) fn check_items(result: &Value, mut expected: Vec<Value>) -> Check {
    let items = result["items"]
        .as_array()
        .ok_or("read did not return items")?;
    if items.len() != expected.len() || result.get("next_cursor").is_some() {
        return Err("wrong number of items or incomplete page");
    }
    let mut ids = BTreeSet::new();
    for mut item in items.iter().cloned() {
        let id = item.as_object_mut().and_then(|item| item.remove("id"));
        if !matches!(id, Some(Value::String(id)) if !id.is_empty() && ids.insert(id.clone())) {
            return Err("missing or duplicate item ID");
        }
        let index = expected
            .iter()
            .position(|wanted| wanted == &item)
            .ok_or("item fields do not match synthetic fixture")?;
        expected.swap_remove(index);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_check_rejects_an_extra_item_wrong_fields_or_duplicate_id() {
        let expected = vec![json!({"title": "Alpha"}), json!({"title": "Beta"})];
        let correct =
            json!({"items": [{"id": "b", "title": "Beta"}, {"id": "a", "title": "Alpha"}]});
        assert!(check_items(&correct, expected.clone()).is_ok());
        let mut wrong = correct.clone();
        wrong["items"][0]["title"] = json!("Alpha");
        assert!(check_items(&wrong, expected.clone()).is_err());
        let mut duplicate = correct.clone();
        duplicate["items"][0]["id"] = json!("a");
        assert!(check_items(&duplicate, expected.clone()).is_err());
        let mut paginated = correct.clone();
        paginated["next_cursor"] = json!("not finished");
        assert!(check_items(&paginated, expected.clone()).is_err());
        let mut extra = correct;
        extra["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "c", "title": "Gamma"}));
        assert!(check_items(&extra, expected).is_err());
    }
}
