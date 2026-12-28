use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cerebellum_ability::label::app_name_or_identity;
use serde_json::json;

use super::super::samples;
use super::super::{ConsentOption, Fact, LateExecution, Scope, Target, TargetKind, Urgency};
use super::*;
use crate::cingulate_client::card::fixtures::FixtureCard;
use crate::cingulate_client::features::CingulateFeatures;

/// Check that `words` has a valid text for each text of a filed card and no others, as
/// the table in Cingulate's `consent-requester-v2` (0.89.0) lists them.
pub(crate) fn assert_words_cover(card: &str, params: &Value, words: &Value) {
    let mut texts = BTreeSet::new();
    let mut shown = |path: String, text: &Value| {
        if text.as_str().is_some_and(|text| !text.is_empty()) {
            texts.insert(path);
        }
    };
    for member in ["title", "prompt", "no_answer"] {
        shown(member.into(), &params[member]);
    }
    for member in ["target", "sign_in", "preview", "transient_preview"] {
        shown(format!("{member}/label"), &params[member]["label"]);
    }
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    for (index, fact) in list(&params["facts"]).iter().enumerate() {
        for member in ["label", "value"] {
            shown(format!("facts/{index}/{member}"), &fact[member]);
        }
    }
    for option in list(&params["options"]) {
        for member in ["label", "detail", "local_label"] {
            let id = option["id"].as_str().unwrap();
            shown(format!("options/{id}/{member}"), &option[member]);
        }
    }
    for section in list(&params["card_picks"]["sections"]) {
        let key = section["key"].as_str().unwrap();
        for member in ["label", "item_noun"] {
            shown(format!("picks/{key}/{member}"), &section[member]);
        }
        for row in list(&section["options"]) {
            for member in ["label", "name", "detail"] {
                let id = row["id"].as_str().unwrap();
                shown(format!("picks/{key}/rows/{id}/{member}"), &row[member]);
            }
        }
    }
    // Texts that none of our cards has, so nothing here looks at them.
    for member in [
        "inputs",
        "warnings",
        "comparison",
        "capabilities",
        "dry_run_text",
        "explanation",
        "changes",
    ] {
        assert!(params.get(member).is_none(), "{card}: {member}");
    }

    let mut said = BTreeMap::new();
    collect(String::new(), words, &mut said);
    assert_eq!(
        said.keys().cloned().collect::<BTreeSet<_>>(),
        texts,
        "{card}: the facts cover other texts than the card has"
    );
    let list = list_of_phrases();
    for (path, text) in said {
        let text = Text::from_json(&text).unwrap_or_else(|error| panic!("{card} {path}: {error}"));
        assert_eq!(list.allows_text(&text), Ok(0), "{card} {path}");
    }
}

/// Every text below `value`, by its path.
fn collect(path: String, value: &Value, texts: &mut BTreeMap<String, Value>) {
    let is_text = |value: &Value| {
        value == "as_written" || value["code"].is_string() || value["join"].is_string()
    };
    if is_text(value) {
        texts.insert(path, value.clone());
        return;
    }
    let below = |name: &str| match path.as_str() {
        "" => name.to_owned(),
        path => format!("{path}/{name}"),
    };
    match value {
        Value::Object(members) => {
            for (name, value) in members {
                collect(below(name), value, texts);
            }
        }
        Value::Array(entries) => {
            for (index, value) in entries.iter().enumerate() {
                collect(below(&index.to_string()), value, texts);
            }
        }
        other => panic!("{path}: {other} is no text"),
    }
}

fn list_of_phrases() -> cortexkit_causes::CauseList {
    cortexkit_causes::CauseList::parse(crate::printed_causes()).unwrap()
}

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

fn card(prompt: Said, facts: Vec<Fact>) -> Value {
    ConsentCard {
        title: Phrase::SaveALogin.into(),
        prompt,
        target: Target {
            kind: TargetKind::Site,
            label: Said::as_written("shop.example"),
        },
        facts,
        grants: vec![ConsentOption::grant("allow", Phrase::Allow)],
        decline: ConsentOption::decline("deny", Phrase::DontAllow),
        expires_in: Duration::from_secs(60),
        material_damage: false,
        late_execution: LateExecution::Execute,
        urgency: Urgency::Normal,
        scope: Scope::new(),
    }
    .render()
}

#[test]
fn a_text_in_a_row_can_have_32_parts_and_no_more() {
    let row = |parts| {
        let part = |_| Said::as_written("shop.example");
        Said::sentences((0..parts).map(part))
    };
    let fits = card(row(32), vec![]);
    assert_words_cover("32 parts", &fits["params"], &fits["words"]);
    assert_eq!(
        fits["words"]["prompt"]["of"][31],
        json!({"written": "shop.example"})
    );
    let over = card(row(33), vec![]);
    assert!(over.get("words").is_none());
    assert_eq!(over["params"]["prompt"], row(33).english());
}

#[test]
fn facts_larger_than_approvals_takes_stay_away() {
    let named = |count| {
        let fact = |_| {
            let site = Name::new("é".repeat(400));
            Fact::new(Phrase::Account, Phrase::AskToSaveLogin { site })
        };
        card(Phrase::Storage.into(), (0..count).map(fact).collect())
    };
    let size = |body: &Value| body["words"].to_string().len();
    let one = size(&named(2)) - size(&named(1));
    let most = (MAX_WORDS_BYTES - size(&named(1))) / one + 1;
    let fits = named(most);
    assert!(size(&fits) <= MAX_WORDS_BYTES);
    assert_words_cover("largest", &fits["params"], &fits["words"]);

    let mut added = fits.clone();
    super::super::add_fact(&mut added, &Fact::new(Phrase::Account, Phrase::Storage));
    assert_words_cover("with a fact", &added["params"], &added["words"]);

    let over = named(most + 1);
    assert!(over.get("words").is_none());
    let filed = over["params"]["facts"].as_array().unwrap().len();
    assert_eq!(filed, most + 1);
}

#[test]
fn a_fact_added_later_is_covered_too_or_ends_it_for_the_card() {
    let whole = || card(Phrase::Storage.into(), vec![]);
    let mut body = whole();
    super::super::add_fact(&mut body, &Fact::new(Phrase::Account, Phrase::Storage));
    assert_words_cover("covered", &body["params"], &body["words"]);

    let mut body = whole();
    let part = |_| Said::as_written("shop.example");
    let too_many = Fact::new(Phrase::Account, Said::sentences((0..33).map(part)));
    super::super::add_fact(&mut body, &too_many);
    assert!(body.get("words").is_none());
    assert_eq!(
        body["params"]["facts"],
        json!([{"label": "Account", "value": too_many.value.english()}])
    );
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

#[test]
fn numbers_and_moments_stand_in_the_values() {
    let sent = |phrase: Phrase| Said::from(phrase).sent().unwrap()["values"].clone();
    for (count, english) in [
        (0, "Keeps 0 browser profiles."),
        (1, "Keeps 1 browser profile."),
        (2, "Keeps 2 browser profiles."),
    ] {
        let phrase = Phrase::KeepsProfiles { count };
        assert_eq!(phrase.english(), english);
        assert_eq!(sent(phrase), json!({"count": count}));
    }
    let launched = Phrase::LaunchedAt {
        at: UNIX_EPOCH + Duration::from_millis(1_700_000_000_250),
    };
    assert_eq!(launched.english(), "14 Nov 2023, 22:13 UTC");
    assert_eq!(sent(launched), json!({"at": 1_700_000_000_250_u64}));
    let second_of_january = UNIX_EPOCH + Duration::from_secs(1_704_153_600);
    assert_eq!(moment(&second_of_january), "2 Jan 2024, 00:00 UTC");
    assert_eq!(minutes(&Duration::from_secs(60)), "1 minute");
}

#[test]
fn a_fonso_without_a_name_is_left_out_of_the_values() {
    let said = |fonso| Said::from(Phrase::TerminalRunsCommands { fonso });
    let nobody = said(None);
    assert_eq!(
        nobody.english(),
        "In a terminal, this Fonso can run any command as you."
    );
    assert_eq!(
        nobody.sent(),
        Some(json!({"code": "terminal_runs_commands"}))
    );
    let cedar = said(Some(Fonso {
        id: "agent-cedar".into(),
        name: "Cedar".into(),
    }));
    assert_eq!(
        cedar.english(),
        "In a terminal, Cedar can run any command as you."
    );
    assert_eq!(
        cedar.sent().unwrap()["values"],
        json!({"fonso": {"id": "agent-cedar", "name": "Cedar"}})
    );
}

#[test]
fn the_list_of_phrases_is_sorted_and_shares_no_code_with_the_causes() {
    let codes: Vec<_> = definitions().into_iter().map(|entry| entry.code).collect();
    assert!(codes.windows(2).all(|pair| pair[0] < pair[1]), "{codes:?}");
    // Reading the printed list refuses a code that stands twice in it.
    let list = list_of_phrases();
    let printed: Vec<_> = list.phrases.into_iter().map(|entry| entry.code).collect();
    assert_eq!(printed, codes);
}

#[test]
fn every_phrase_says_in_plain_words_where_it_stands() {
    for entry in definitions() {
        let about = &entry.about;
        assert!(about.ends_with('.') && about.len() > 40, "{}", entry.code);
        assert!(!about.contains('\u{2014}'), "{}", entry.code);
        assert!(entry.r#as.known(), "{}", entry.code);
    }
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
                if last != "tests" && !last.ends_with("_tests") {
                    read(root, path, found);
                }
            } else if last.ends_with(".rs")
                && !last.ends_with("tests.rs")
                && !name.starts_with("consent_card/")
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
    let own = include_str!("../words.rs");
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
