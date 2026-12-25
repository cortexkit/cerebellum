//! The key book, as Connected Devices really answers. The file is one of its
//! recorded samples and stays byte for byte as it was published.

use cortexkit_fleet_guard::cortexkit_fleet_records::KeyBook as _;

use super::super::carrier::{Book, Group};
use super::*;

const SAMPLES: &str = include_str!("../../../tests/vectors/tap-key-v1-pretag/key-book.json");
const SHA256: &str = "fe5cca73fdf4d8ffe41a84dbe09a71d0889451e4b03073288ba543e27136422e";

fn samples() -> Value {
    assert_eq!(fingerprint(SAMPLES.as_bytes()), SHA256);
    serde_json::from_str(SAMPLES).unwrap()
}

#[test]
fn the_group_is_named_absent_or_not_said() {
    let samples = samples();
    let read = |name: &str| {
        let cases = samples["fleets"].as_array().unwrap();
        let case = cases.iter().find(|case| case["name"] == name).unwrap();
        Book::decode(&case["reply"]).unwrap().group
    };
    assert_eq!(read("the_vault_has_not_answered"), Group::NotSaid);
    assert_eq!(read("no_group"), Group::None);
    assert_eq!(read("in_a_group"), Group::In("fixture-fleet".into()));
}

#[test]
fn a_computer_keeps_its_keys_after_it_was_unpaired() {
    let samples = samples();
    for case in samples["computers"].as_array().unwrap() {
        let book = Book::decode(&case["reply"]).unwrap();
        assert_eq!(book.computer_id.as_deref(), Some(HERE));
        assert_eq!(book.computer(ELSEWHERE).len(), 1, "{}", case["name"]);
        assert!(book.computer(HERE).is_empty());
    }
}

/// A phone has two keys: one signs only after the person confirmed with their face,
/// finger or code, the other after a mere tap. This version can't treat the two
/// differently, so it doesn't ask for the second kind. If such keys come all the
/// same, none of them is a signer it knows.
#[test]
fn a_key_that_signs_without_a_check_is_no_known_signer() {
    let samples = samples();
    let mut taps = 0;
    for case in samples["cases"].as_array().unwrap() {
        let Some(reply) = case.get("reply") else {
            assert!(Book::decode(&case["error"]).is_none());
            continue;
        };
        let book = Book::decode(reply).unwrap();
        let first = reply["devices"][0]["fingerprint"].as_str().unwrap();
        assert_eq!(fingerprint(&book.device(first).unwrap().public_key), first);
        for tap in reply["tap_devices"].as_array().into_iter().flatten() {
            assert!(book.device(tap["fingerprint"].as_str().unwrap()).is_none());
            taps += 1;
        }
    }
    assert!(taps > 0);
}
