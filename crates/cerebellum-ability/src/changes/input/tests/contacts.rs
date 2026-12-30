use super::{decode_value, CONTACTS};
use crate::changes::{Change, ChangeData, DecodeError, NullableField};
use serde_json::{json, Value};

fn request(create: bool, fields: Value) -> Result<Change, DecodeError> {
    if create {
        decode_value(
            CONTACTS,
            "contacts.create",
            &json!({"group":"G","fields":fields}),
        )
    } else {
        decode_value(
            CONTACTS,
            "contacts.edit",
            &json!({"group":"G","id":"I","revision":"R","fields":fields}),
        )
    }
}

fn fields(create: bool, key: &str, value: Value) -> Value {
    let mut fields = if create {
        json!({"given_name":"A"})
    } else {
        json!({})
    };
    fields[key] = value;
    fields
}

fn address() -> Value {
    json!({"label":null,"street":"","city":"Town","region":"","postal_code":"","country":""})
}

#[test]
fn contact_create_needs_a_name_but_edit_only_checks_submitted_names() {
    for key in ["given_name", "family_name", "organization"] {
        let mut input = json!({"phones":[]});
        input[key] = json!("A");
        assert!(request(true, input.clone()).is_ok());
        input[key] = Value::Null;
        assert_eq!(request(true, input.clone()), Err(DecodeError::FieldInvalid));
        assert!(request(false, input.clone()).is_ok());
        input[key] = json!("\u{2003}");
        assert_eq!(request(false, input), Err(DecodeError::FieldInvalid));
    }
    let change = request(false, json!({"given_name":null})).unwrap();
    assert!(matches!(change.data(), ChangeData::Contacts(f)
        if matches!(f.given_name, NullableField::Clear) && matches!(f.family_name, NullableField::Absent)));
}

#[test]
fn labeled_entries_require_label_and_value_and_are_ordered() {
    for key in ["phones", "emails"] {
        let first = json!({"label":null,"value":"contact A"});
        let second = json!({"label":"work","value":"contact B"});
        let kept = request(false, json!({"organization":"A"})).unwrap();
        let mut cleared = json!({"organization":"A"});
        cleared[key] = json!([]);
        let cleared = request(false, cleared).unwrap();
        assert_ne!(kept, cleared);
        let ChangeData::Contacts(f) = cleared.data() else {
            panic!("expected contact fields")
        };
        let entries = if key == "phones" {
            &f.phones
        } else {
            &f.emails
        };
        assert!(entries.as_ref().is_some_and(Vec::is_empty));

        let forward = request(false, fields(false, key, json!([first, second]))).unwrap();
        let reverse = request(false, fields(false, key, json!([second, first]))).unwrap();
        assert_ne!(forward, reverse);
        assert!(request(false, fields(false, key, json!(vec![first.clone(); 32]))).is_ok());
        assert_eq!(
            request(false, fields(false, key, json!(vec![first; 33]))),
            Err(DecodeError::FieldTooLong)
        );
        assert_eq!(
            request(false, fields(false, key, Value::Null)),
            Err(DecodeError::Shape)
        );
        for entry in [
            json!({"value":"A"}),
            json!({"label":null}),
            json!({"label":null,"value":null}),
            json!({"label":null,"value":"A","other":"B"}),
            json!("A"),
        ] {
            assert_eq!(
                request(false, fields(false, key, json!([entry]))),
                Err(DecodeError::Shape)
            );
        }
        for entry in [
            json!({"label":"","value":"A"}),
            json!({"label":null,"value":"\u{a0}"}),
        ] {
            assert_eq!(
                request(false, fields(false, key, json!([entry]))),
                Err(DecodeError::FieldInvalid)
            );
        }
    }
}

#[test]
fn postal_addresses_preserve_on_omission_and_replace_on_presence() {
    for create in [true, false] {
        let kept = request(create, json!({"organization":"A"})).unwrap();
        let cleared = request(create, json!({"organization":"A","addresses":[]})).unwrap();
        let replaced =
            request(create, json!({"organization":"A","addresses":[address()]})).unwrap();
        assert!(matches!(kept.data(), ChangeData::Contacts(f) if f.addresses.is_none()));
        assert!(
            matches!(cleared.data(), ChangeData::Contacts(f) if f.addresses.as_ref().is_some_and(Vec::is_empty))
        );
        assert!(matches!(replaced.data(), ChangeData::Contacts(f)
            if matches!(f.addresses.as_deref(), Some([a]) if a.city == "Town" && a.label.is_none())));
        assert_ne!(kept, cleared);
        assert_ne!(cleared, replaced);
        assert_eq!(
            request(create, fields(create, "addresses", Value::Null)),
            Err(DecodeError::Shape)
        );
        assert!(request(
            create,
            fields(create, "addresses", json!(vec![address(); 32]))
        )
        .is_ok());
        assert_eq!(
            request(
                create,
                fields(create, "addresses", json!(vec![address(); 33]))
            ),
            Err(DecodeError::FieldTooLong)
        );
    }
}

#[test]
fn postal_addresses_require_exact_keys_and_content_other_than_the_label() {
    let edit = |entry| request(false, json!({"addresses":[entry]}));
    let mut named = address();
    named["label"] = json!("home");
    assert!(edit(named.clone()).is_ok());
    named["city"] = json!("");
    assert_eq!(edit(named), Err(DecodeError::FieldInvalid));

    for key in [
        "label",
        "street",
        "city",
        "region",
        "postal_code",
        "country",
    ] {
        let mut missing = address();
        missing.as_object_mut().unwrap().remove(key);
        assert_eq!(edit(missing), Err(DecodeError::Shape));
        let mut wrong_type = address();
        wrong_type[key] = json!(7);
        assert_eq!(edit(wrong_type), Err(DecodeError::Shape));
    }
    let mut extra = address();
    extra["extra"] = json!("value");
    assert_eq!(edit(extra), Err(DecodeError::Shape));
    let mut blank_label = address();
    blank_label["label"] = json!("");
    assert_eq!(edit(blank_label), Err(DecodeError::FieldInvalid));

    let mut only_whitespace = address();
    only_whitespace["city"] = json!("\u{2003}");
    only_whitespace["street"] = json!("\t\n");
    assert_eq!(edit(only_whitespace), Err(DecodeError::FieldInvalid));
}

#[test]
fn debug_redacts_the_whole_validated_change() {
    let change = decode_value(CONTACTS, "contacts.edit", &json!({
        "group":"markerPlace", "id":"markerId", "revision":"markerRevision",
        "fields":{
            "given_name":"markerGiven", "family_name":"markerFamily", "organization":"markerOrg",
            "phones":[{"label":"markerPhoneLabel","value":"markerPhone"}],
            "emails":[{"label":"markerEmailLabel","value":"markerEmail"}],
            "addresses":[{"label":"markerAddressLabel","street":"markerStreet","city":"markerCity",
                "region":"markerRegion","postal_code":"markerPostal","country":"markerCountry"}]
        }
    })).unwrap();
    assert!(!format!("{change:?}").contains("marker"));
}
