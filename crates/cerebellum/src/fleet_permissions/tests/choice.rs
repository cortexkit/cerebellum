//! The phone reads and signs the actual choices offered for websites and email.

use cingulate_grant::RecordFacts;

use super::*;

pub(crate) fn bytes(text: &Value) -> Vec<u8> {
    URL_SAFE_NO_PAD.decode(text.as_str().unwrap()).unwrap()
}

/// Decode the grant record and its payload from the choice on the card.
pub(crate) fn read(grant: &Value) -> (GrantRecord, GrantPayload) {
    let Ok(Record::Grant(record)) = Record::decode(&bytes(&grant["record_b64url"])) else {
        panic!("not a permission: {grant}");
    };
    let Computers::Listed(computers) = &record.computers else {
        panic!("a permission names its computers");
    };
    let facts = RecordFacts {
        id: &record.id,
        computers,
        payload_digest: &record.payload_digest,
        issued_at_ms: record.issued_at_ms as i64,
    };
    let payload = GrantPayload::decode(&bytes(&grant["payload_b64url"]), facts).unwrap();
    (record, payload)
}

pub(crate) fn signed_with(grant: &Value, key: &SigningKey) -> Vec<u8> {
    let record = Record::Grant(read(grant).0);
    by_device(&record, key, Some(&bytes(&grant["payload_b64url"])))
}

pub(crate) fn signed_by_the_phone(grant: &Value) -> Vec<u8> {
    signed_with(grant, &phone())
}

pub(crate) fn enclosed(container: &[u8]) -> Value {
    let read: Value = serde_json::from_slice(container).unwrap();
    json!({
        "grant_id": read["record"]["id"],
        "container_b64url": URL_SAFE_NO_PAD.encode(container),
    })
}

/// The keys and labels of the rows, with the level of each.
pub(crate) fn rows_of(payload: &GrantPayload) -> Vec<(String, String)> {
    let rows = payload.rows().iter();
    rows.map(|row| (row.row_key().to_owned(), row.actions()[0].id.clone()))
        .collect()
}

/// Removes this row of every permission given before now, on all computers.
pub(crate) fn removal_by_row(number: u64, row_key: &str, issued_at_ms: u64) -> Vec<u8> {
    let subject = rules::subject_of(row_key).unwrap();
    let record = Record::Revoke(Revoke {
        id: id(number),
        fleet_id: FLEET.into(),
        issuer: "cerebellum".into(),
        computers: Computers::Fleet,
        cancels: vec![Cancel::Subject {
            subject,
            row_key: Some(row_key.to_owned()),
            action_id: None,
        }],
        issued_at_ms,
    });
    by_device(&record, &phone(), None)
}
