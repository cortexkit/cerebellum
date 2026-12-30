use serde_json::{json, Value};

use super::{fixtures::*, CONTACTS};
use crate::changes::{
    approval::{decide, Choice, Outcome, Provenance, RuleLookup},
    decode,
    target::{KnownBool, PostalFacts, TargetFacts},
    Ability, Change, ChangeData, DecodeError, Refuse,
};

const EDIT: Request = Request(CONTACTS, "contacts.edit", br#"{"group":"L","id":"I","revision":"R","fields":{"addresses":[{"label":null,"street":"A","city":"","region":"","postal_code":"","country":""}]}}"#);
const PRESERVE: Request = Request(
    CONTACTS,
    "contacts.edit",
    br#"{"group":"L","id":"I","revision":"R","fields":{"family_name":"A"}}"#,
);
const CLEAR: Request = Request(
    CONTACTS,
    "contacts.edit",
    br#"{"group":"L","id":"I","revision":"R","fields":{"addresses":[]}}"#,
);

fn address() -> Value {
    json!({"label":null,"street":"A","city":"","region":"","postal_code":"","country":""})
}

fn contact(create: bool, addresses: Option<Value>) -> Result<Change, DecodeError> {
    let mut fields = json!({"given_name":"A"});
    if let Some(addresses) = addresses {
        fields["addresses"] = addresses;
    }
    let (action, input) = if create {
        ("contacts.create", json!({"group":"L", "fields":fields}))
    } else {
        (
            "contacts.edit",
            json!({"group":"L", "id":"I", "revision":"R", "fields":fields}),
        )
    };
    let bytes = input.to_string();
    assert!(bytes.len() < 128 * 1024);
    decode(CONTACTS, action, bytes.as_bytes())
}

fn address_count(change: &Change) -> Option<usize> {
    let ChangeData::Contacts(fields) = change.data() else {
        panic!("expected contact fields")
    };
    fields.addresses.as_ref().map(Vec::len)
}

#[test]
fn address_omission_clear_and_replace_survive_from_bytes_to_commit() {
    for create in [true, false] {
        let facts = if create {
            creating(Ability::Contacts, GROUP)
        } else {
            existing(Ability::Contacts)
        };
        for count in [None, Some(0), Some(1), Some(32)] {
            let addresses = count.map(|count| json!(vec![address(); count]));
            let change = contact(create, addresses.clone()).unwrap();
            let candidate = contact(create, addresses).unwrap();
            assert_eq!(address_count(&change), count);
            assert_once(once(change, &candidate, &facts, true));
        }
        assert_eq!(
            contact(create, Some(json!(vec![address(); 33]))),
            Err(DecodeError::FieldTooLong)
        );
        assert_eq!(contact(create, Some(Value::Null)), Err(DecodeError::Shape));
    }
}

#[test]
fn each_address_is_a_closed_record_with_its_own_string_rules() {
    use DecodeError::{FieldInvalid, FieldTooLong, Shape};
    let keys = [
        "label",
        "street",
        "city",
        "region",
        "postal_code",
        "country",
    ];
    for create in [true, false] {
        for key in keys {
            let mut entry = address();
            entry.as_object_mut().unwrap().remove(key);
            assert_eq!(
                contact(create, Some(json!([entry]))),
                Err(Shape),
                "missing {key}"
            );
            let mut entry = address();
            entry[key] = json!(17);
            assert_eq!(
                contact(create, Some(json!([entry]))),
                Err(Shape),
                "wrong type for {key}"
            );
        }
        let mut entry = address();
        entry["extra"] = json!("A");
        assert_eq!(contact(create, Some(json!([entry]))), Err(Shape));

        for (label, error) in [
            (Value::Null, None),
            (json!("Office"), None),
            (json!(""), Some(FieldInvalid)),
            (json!(" \u{2003}"), Some(FieldInvalid)),
            (json!("A\nB"), Some(FieldInvalid)),
            (json!("A\u{2028}B"), Some(FieldInvalid)),
            (json!("A\u{2029}B"), Some(FieldInvalid)),
            (json!("a".repeat(256)), None),
            (json!("a".repeat(257)), Some(FieldTooLong)),
        ] {
            let mut entry = address();
            entry["label"] = label;
            assert_eq!(
                contact(create, Some(json!([entry]))).err(),
                error,
                "address label"
            );
        }
        for key in keys.into_iter().skip(1) {
            for (value, error) in [
                ("".to_owned(), None),
                ("a".repeat(1024), None),
                ("a".repeat(1025), Some(FieldTooLong)),
            ] {
                let mut entry = address();
                entry["country"] = json!("B");
                entry["street"] = json!("A");
                entry[key] = json!(value);
                assert_eq!(
                    contact(create, Some(json!([entry]))).err(),
                    error,
                    "address {key}"
                );
            }
        }
        for key in keys {
            for value in ["A\tB", "A\nB"] {
                let mut entry = address();
                entry[key] = json!(value);
                let result = contact(create, Some(json!([entry])));
                if key == "street" {
                    let change = result.unwrap();
                    let ChangeData::Contacts(fields) = change.data() else {
                        panic!("expected contact fields")
                    };
                    assert_eq!(fields.addresses.as_ref().unwrap()[0].street, value);
                } else {
                    assert_eq!(result, Err(FieldInvalid), "address {key}");
                }
            }
        }
        let mut whitespace = address();
        whitespace["label"] = json!("A label does not make an address");
        whitespace["street"] = json!("\t\n \u{2003}");
        whitespace["city"] = json!("\u{a0}");
        assert_eq!(
            contact(create, Some(json!([whitespace]))),
            Err(FieldInvalid)
        );
    }
}

#[test]
fn each_postal_prerequisite_is_independently_required_for_replace_and_clear() {
    let flags: [fn(&mut PostalFacts) -> &mut KnownBool; 3] = [
        |postal| &mut postal.revision_covers_addresses,
        |postal| &mut postal.current_addresses_displayable,
        |postal| &mut postal.replacement_preserves_other_content,
    ];
    for flag in flags {
        for state in [KnownBool::No, KnownBool::Unknown] {
            for request in [EDIT, CLEAR] {
                let mut facts = existing(Ability::Contacts);
                let candidate = request.decode();
                assert_once(once(request.decode(), &candidate, &facts, true));
                *flag(&mut contact_mut(&mut facts).postal) = state;
                let decision = decide(
                    request.decode(),
                    &facts,
                    RuleLookup::Readable(&[]),
                    attempt(),
                );
                assert!(
                    matches!(
                        decision,
                        crate::changes::approval::Decision::Refuse(Refuse::PostalFacts)
                    ),
                    "{decision:?}"
                );
                assert_once(once(PRESERVE.decode(), &PRESERVE.decode(), &facts, true));
            }
        }
    }
}

#[test]
fn postal_revision_substitution_refuses_through_both_finalizers() {
    fn finish(candidate: &Change, fresh: &TargetFacts) -> [Outcome; 2] {
        let original = existing(Ability::Contacts);
        let rows = [row(&EDIT.decode(), &original, &[GROUP, ACCOUNT])];
        let prompt = prompted(
            decide(
                EDIT.decode(),
                &original,
                RuleLookup::Readable(&[]),
                attempt(),
            ),
            true,
        );
        let standing = standing(decide(
            EDIT.decode(),
            &original,
            RuleLookup::Readable(&rows),
            attempt(),
        ));
        [
            prompt.finalize_answer(
                candidate,
                fresh,
                RuleLookup::Readable(&[]),
                &context(),
                10,
                &answer(Choice::Once),
            ),
            standing.finalize_standing(
                candidate,
                fresh,
                RuleLookup::Readable(&rows),
                &context(),
                10,
            ),
        ]
    }

    let candidate = EDIT.decode();
    let mut facts = existing(Ability::Contacts);
    let [prompted, standing] = finish(&candidate, &facts);
    assert_once(prompted);
    assert!(
        matches!(standing, Outcome::Commit { provenance: Provenance::StandingRule { rule_version } } if rule_version == VERSION),
        "{standing:?}"
    );

    contact_mut(&mut facts).postal.revision_covers_addresses = KnownBool::No;
    for outcome in finish(&candidate, &facts) {
        assert_outcome_refuse(outcome, Refuse::PostalFacts);
    }

    let mut facts = existing(Ability::Contacts);
    fresh_mut(&mut facts).revision = "new-contact-revision".into();
    for outcome in finish(&candidate, &facts) {
        assert_outcome_refuse(outcome, Refuse::StaleRead);
    }

    // Even a new candidate backed by a matching, authorized read is not the
    // revision that the original prompt or standing decision was bound to.
    read_mut(&mut facts).revision = "new-contact-revision".into();
    let revised = decode(CONTACTS, "contacts.edit", br#"{"group":"L","id":"I","revision":"new-contact-revision","fields":{"addresses":[{"label":null,"street":"A","city":"","region":"","postal_code":"","country":""}]}}"#).unwrap();
    assert_once(once(revised_from_bytes(), &revised, &facts, true));
    for outcome in finish(&revised, &facts) {
        assert_outcome_refuse(outcome, Refuse::Diverged);
    }
}

fn revised_from_bytes() -> Change {
    let original = std::str::from_utf8(EDIT.2).unwrap();
    let input = original.replace(r#""revision":"R""#, r#""revision":"new-contact-revision""#);
    decode(CONTACTS, "contacts.edit", input.as_bytes()).unwrap()
}
