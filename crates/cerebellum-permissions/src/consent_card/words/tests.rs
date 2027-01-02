use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::json;

use super::super::{ConsentOption, Fact, LateExecution, Scope, Target, TargetKind, Urgency};
use super::*;

/// Check that `words` has a valid text for each text of a filed card and no others, as
/// the table in Cingulate's `consent-requester-v2` (0.89.0) lists them.
pub fn assert_words_cover(card: &str, params: &Value, words: &Value) {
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
    if let Some(notes) = words.get("preview_notes") {
        assert!(
            params["preview"]["text"].is_string()
                || params["transient_preview"]["text"].is_string(),
            "{card}: notes need a preview"
        );
        let notes = notes.as_array().expect("preview notes are an array");
        assert!((1..=8).contains(&notes.len()), "{card}: preview note count");
        for (index, note) in notes.iter().enumerate() {
            assert!(note["code"].is_string(), "{card}: note must be a phrase");
            texts.insert(format!("preview_notes/{index}"));
        }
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
    cortexkit_causes::CauseList::parse(crate::causes::printed_list()).unwrap()
}

#[test]
fn preview_notes_need_a_preview_and_fit_at_most_eight() {
    let title = Said::from(Phrase::ChangeItem {
        change: Operation::EventsDelete,
    });
    let prompt = Said::from(Phrase::AskToChangeItem {
        change: Operation::EventsDelete,
    });
    let target = Said::as_written("Calendar");
    let label = Said::from(Phrase::Change);
    let notes = [const { Phrase::InviteesMayBeNotified }; 9];
    let mut texts = Texts {
        title: &title,
        prompt: &prompt,
        target: &target,
        facts: &[],
        options: vec![],
        transient_preview: Some(&label),
        preview_notes: &[],
        picks: vec![],
    };
    assert!(texts.words().unwrap().get("preview_notes").is_none());
    texts.preview_notes = &notes[..8];
    assert_eq!(
        texts.words().unwrap()["preview_notes"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    texts.preview_notes = &notes;
    assert!(texts.words().is_none());
    texts.preview_notes = &notes[..1];
    texts.transient_preview = None;
    assert!(texts.words().is_none());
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

/// The sources that can put a phrase on a card or row, without the tests and the list
/// of phrases itself, by their path.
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
                let text = std::fs::read_to_string(&path).unwrap();
                found.insert(path.to_string_lossy().into_owned(), text);
            }
        }
    }
    let mut found = BTreeMap::new();
    for sources in [
        "../cerebellum/src",
        "../cerebellum-ability-service/src",
        "../cerebellum-browser/src",
        "../cerebellum-chrome/src",
        "src",
    ] {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(sources);
        let before = found.len();
        read(&root, root.clone(), &mut found);
        assert!(found.len() > before + 30, "{sources}");
    }
    found
}

/// Older senders still use these phrases, even if current cards no longer do.
const SUPERSEDED_CARD_PHRASES: &[&str] = &[
    "ABrowserOnThisComputer",
    "AccessOnListedSites",
    "AccessOnPublicSites",
    "AllowAccessInYourChrome",
    "AllowAppControl",
    "AllowBrowserAccess",
    "AllowInAppForAWhile",
    "AllowMouseAndKeyboard",
    "AllowMouseInApp",
    "AllowOnListedSitesForAWhile",
    "AllowOnPublicSitesForAWhile",
    "AllowOnSitesForAWhile",
    "AllowThisCallOnce",
    "AllowThisTakeoverOnce",
    "AllowUntilAppCloses",
    "AlwaysAllowApp",
    "AlwaysAllowComputer",
    "AlwaysAllowOnListedSites",
    "AlwaysAllowOnPublicSites",
    "AlwaysAllowOnSites",
    "ApplicationChanged",
    "AskForApp",
    "AskForMoreWebsiteAccess",
    "AskForMouseAndKeyboard",
    "AskForMouseInApp",
    "AskForWebsiteAccess",
    "AskToClearTheRecord",
    "AskToCopyLogin",
    "AskToSaveLogin",
    "AskToUseProfilesHere",
    "BeforeClearing",
    "Browser",
    "BrowserLaunched",
    "BrowserProfilesMoved",
    "CardComputerAlways",
    "CardComputerAlwaysDetail",
    "ChecksRunAgain",
    "Commands",
    "CopyALogin",
    "Covers",
    "CoversEveryApp",
    "CoversEveryAppButTerminals",
    "DifferentAppsRunInIt",
    "DomainsAre",
    "EndsEarlyAfterARestart",
    "FixTheFonsoBrowser",
    "From",
    "FrontAndPointerInAnyApp",
    "InANewEmptyWindow",
    "InYourLoginStore",
    "KeepsProfiles",
    "LastBrowserNotConfirmedClosed",
    "Limit",
    "MaySignYouOutElsewhere",
    "MouseInAppCovers",
    "NamedAccessCovers",
    "NoCookieIsRead",
    "NumberOfProfiles",
    "OnlyFonsoProfiles",
    "OnlyOverHttps",
    "OtherBrowsers",
    "OtherProgramsCanChangeIt",
    "Privacy",
    "ProfilesAffected",
    "PublicSitesAskAgain",
    "ReadingAndActingInApp",
    "SaveALogin",
    "ShowsYourOwnNetwork",
    "SignatureHasChanged",
    "Site",
    "SiteCanSaveByItself",
    "SitesAre",
    "Storage",
    "SubdomainsOnlyOverHttps",
    "TerminalRunsCommands",
    "ToStop",
    "TouchMouseOrKeyboard",
    "UseAppForAWhile",
    "UseComputerForAWhile",
    "Warning",
    "WhatAccessCovers",
    "Why",
    "YourOwnChrome",
    "YourOwnNetwork",
];

#[test]
fn the_list_preserves_old_phrases_and_current_senders_use_the_rest() {
    let mut sources = sources();
    // The type itself uses one of them. In the list the names stand without `Phrase::`.
    let own = include_str!("../words.rs");
    sources.insert("consent_card/words.rs".into(), own.to_owned());
    for retired in SUPERSEDED_CARD_PHRASES {
        assert!(
            NAMES.contains(retired),
            "missing historical phrase: {retired}"
        );
    }
    for name in NAMES {
        let used = format!("Phrase::{name}");
        let is_used = |text: &String| {
            text.match_indices(&used).any(|(at, _)| {
                let next = text[at + used.len()..].chars().next();
                !next.is_some_and(|next| next.is_alphanumeric())
            })
        };
        assert!(
            SUPERSEDED_CARD_PHRASES.contains(name) || sources.values().any(is_used),
            "{name}"
        );
    }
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
