use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cerebellum_ability::label::{app_name_or_identity, ANOTHER_MAIL_ACCOUNT, UNNAMED_APP};
use serde_json::{json, Value};

use super::samples;
use crate::cingulate_client::card::fixtures::FixtureCard;
use crate::cingulate_client::features::CingulateFeatures;
use crate::consent_card::words::{assert_words_cover, NAMES};
use crate::consent_card::{Name, Phrase, Said};

#[test]
fn the_facts_cover_every_text_of_each_card() {
    for sample in samples::all() {
        let words = sample.body.get("words");
        if sample.name == samples::TOO_MANY_SITES {
            assert_eq!(words, None);
            continue;
        }
        let words = words.unwrap_or_else(|| panic!("{}: only in English", sample.name));
        assert_words_cover(sample.name, &sample.body["params"], words);
        // Only these cards are filed from a body.
        let Some(kind) = sample.kind else {
            continue;
        };

        // The same for what a service gets that can't take every choice.
        for option_group in [true, false] {
            let features = CingulateFeatures {
                option_group,
                card_words: true,
                ..Default::default()
            };
            let deadline = Duration::from_secs(60);
            let filed = FixtureCard::from_body(kind, &sample.body, deadline, None, None)
                .unwrap_or_else(|error| panic!("{}: {error:?}", sample.name))
                .for_features(features);
            assert_words_cover(sample.name, &filed.params, &filed.params["words"]);
        }
    }
}

/// The person has to see in every language that it's a name, whatever the name says.
#[test]
fn a_strangers_name_stands_in_the_value_exactly_as_in_the_english() {
    let name = app_name_or_identity(samples::HOSTILE_NAME, "com.example.Editor");
    let said = Said::from(Phrase::UseAppForAWhile {
        app: Name::of_app(&name),
        time: Duration::from_secs(30 * 60),
    });
    assert_eq!(said.english(), format!("Allow {name} for 30 minutes"));
    assert_eq!(
        said.sent(),
        Some(json!({
            "code": "use_app_for_a_while",
            "values": {"app": name, "time": 1_800_000}
        }))
    );
    // Cleaning is the business of whoever makes the value. A name that wasn't cleaned
    // is never changed on the way: the card stays in English.
    for unfit in [samples::HOSTILE_NAME, "", &"a".repeat(401)] {
        let site = Name::new(unfit);
        let said = Said::from(Phrase::AskToSaveLogin { site });
        assert!(said.english().contains(unfit));
        assert_eq!(said.sent(), None);
    }
    // A site can hold brackets and marks of direction. They're no reason to change it.
    let marked = "[a]\u{200f}(b).example";
    let said = Said::from(Phrase::AskToSaveLogin {
        site: Name::new(marked),
    });
    assert_eq!(said.sent().unwrap()["values"]["site"], marked);
}

#[test]
fn a_hostile_name_is_the_same_in_every_text_of_its_card() {
    let samples = samples::all();
    let sample = samples
        .iter()
        .find(|sample| sample.name == "app-with-a-hostile-name");
    let body = &sample.unwrap().body;
    let name = body["params"]["target"]["label"].as_str().unwrap();
    assert_ne!(name, samples::HOSTILE_NAME);
    let named = [
        ("/prompt", "/words/prompt"),
        ("/options/0/label", "/words/options/allow_30m/label"),
        ("/options/1/label", "/words/options/allow_always/label"),
    ];
    for (english, words) in named {
        let english = body["params"].pointer(english).unwrap().as_str().unwrap();
        assert!(english.contains(name), "{english}");
        assert_eq!(body.pointer(words).unwrap()["values"]["app"], name);
    }
}

/// The names of the sites with their subdomains come first in the texts. The scope of the
/// card keeps the order of the request.
#[test]
fn a_mixed_list_of_sites_changes_its_order_only_in_the_texts() {
    let samples = samples::all();
    let sample = samples
        .iter()
        .find(|sample| sample.name == "websites-mixed");
    let params = &sample.unwrap().body["params"];
    let origins = [
        "http://localhost:3000",
        "https://example.com",
        "https://example.org",
        "https://10.0.0.5",
    ];
    assert_eq!(params["scope"]["origins"], json!(origins));
    assert_eq!(
        params["target"]["label"],
        "http://localhost:3000, example.com, example.org and 10.0.0.5"
    );
    let always = &params["options"][1];
    assert_eq!(
        always["label"],
        "Always allow on example.com and example.org and their subdomains, and on http://localhost:3000 and 10.0.0.5 without subdomains"
    );
    let words = &sample.unwrap().body["words"]["options"]["allow_origin_always"];
    assert_eq!(
        words["local_label"]["values"],
        json!({
            "domains": {"names": ["example.com", "example.org"], "total": 2},
            "sites": {"names": ["http://localhost:3000", "10.0.0.5"], "total": 2},
            "where": "this_computer"
        })
    );
}

/// Our sources without the tests and the list of phrases itself, by their path in `src`.
fn sources() -> BTreeMap<String, String> {
    fn read(root: &Path, folder: PathBuf, found: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_string_lossy();
            let name = name.replace('\\', "/");
            let last = name.rsplit('/').next().unwrap();
            if path.is_dir() {
                if last != "tests" && !last.ends_with("_tests") && name != "card_recordings" {
                    read(root, path, found);
                }
            } else if last.ends_with(".rs")
                && !last.ends_with("tests.rs")
                && !name.starts_with("consent_card/")
                && name != "card_recordings.rs"
            {
                found.insert(name, std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = BTreeMap::new();
    read(&root, root.clone(), &mut found);
    assert!(found.len() > 100);
    found
}

/// The translators work on each entry, so none stands there for nothing.
#[test]
fn every_phrase_of_the_list_is_used_on_a_card_or_permission_row() {
    let mut sources = sources();
    // The type itself uses one of them. In the list the names stand without `Phrase::`.
    let own = include_str!("../consent_card/words.rs");
    sources.insert("consent_card/words.rs".into(), own.to_owned());
    for name in NAMES {
        let used = format!("Phrase::{name}");
        let is_used = |text: &String| {
            text.match_indices(&used).any(|(at, _)| {
                let next = text[at + used.len()..].chars().next();
                !next.is_some_and(|next| next.is_alphanumeric())
            })
        };
        assert!(sources.values().any(is_used), "{name}");
    }
}

/// The words that stand for a missing name are ours. They're never sent as a name,
/// because an app would show them in English.
#[test]
fn our_words_for_a_missing_name_never_stand_as_one() {
    let nameless = [UNNAMED_APP, ANOTHER_MAIL_ACCOUNT];
    let mut seen = 0;
    for sample in samples::all() {
        let words = sample.body["words"].to_string();
        for ours in nameless {
            assert!(!words.contains(ours), "{}", sample.name);
            seen += sample.body["params"].to_string().matches(ours).count();
        }
    }
    assert!(seen > 5, "no sample has them any more");

    let app = |name| {
        Said::from(Phrase::AskForApp {
            app: Name::of_app(name),
        })
    };
    let unnamed = app(UNNAMED_APP);
    assert_eq!(
        unnamed.english(),
        "Allow access to an app without a readable name?"
    );
    assert_eq!(unnamed.sent(), Some(json!({"code": "ask_for_app"})));
    let editor = app("Editor").sent().unwrap();
    assert_eq!(editor["values"], json!({"app": "Editor"}));
}

#[test]
fn a_row_for_a_mail_account_has_its_name_and_address_as_values() {
    let samples = samples::all();
    let sample = |name| {
        let sample = samples.iter().find(|sample| sample.name == name);
        &sample.unwrap().body
    };
    let body = sample("ability-mailboxes");
    let section = &body["params"]["card_picks"]["sections"][0];
    let rows = &body["words"]["picks"]["mailbox"]["rows"];
    let words = |label: &str| {
        let options = section["options"].as_array().unwrap();
        let row = options.iter().find(|row| row["label"] == label);
        let id = row.unwrap_or_else(|| panic!("{label}"))["id"]
            .as_str()
            .unwrap();
        &rows[id]
    };
    let every = "all mailboxes except Junk, Spam and Trash";
    let covers = |values: Value| json!({"code": "account_without_junk", "values": values});
    assert_eq!(
        words(&format!("iCloud (ada@example.com) · {every}")),
        &json!({
            "label": covers(json!({"account": "iCloud", "address": "ada@example.com"})),
            "detail": "as_written",
            "name": "as_written",
        })
    );
    // Two accounts look the same, so the second row has a number.
    assert_eq!(
        words(&format!("Google · {every} · 2"))["label"],
        json!({"join": "dots", "of": [covers(json!({"account": "Google"})), {"written": "2"}]})
    );
    assert_eq!(
        words(&format!("Another account 2 · {every}")),
        &json!({
            "label": covers(json!({"number": 2})),
            "name": {"code": "another_account", "values": {"number": 2}},
        })
    );
    assert_eq!(
        words("Another account 1 · Inbox")["label"],
        json!({"join": "dots", "of": [
            {"code": "another_account", "values": {"number": 1}},
            {"written": "Inbox"},
        ]})
    );
}
