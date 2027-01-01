use serde_json::{json, Value};

use super::samples;
use crate::cingulate_client::card::CardKind;

#[test]
fn the_approved_examples_show_the_whole_question_and_short_answers() {
    let cards = samples::all();
    let check = |name, title, prompt, facts: Value, answers: &[(&str, Option<&str>)]| {
        let body = &cards.iter().find(|card| card.name == name).unwrap().body["params"];
        assert_eq!(body["title"], title, "{name}");
        assert_eq!(body["prompt"], prompt, "{name}");
        assert_eq!(body["facts"], facts, "{name}");
        let shown: Vec<_> = body["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| (option["label"].as_str().unwrap(), option["detail"].as_str()))
            .collect();
        assert_eq!(shown, answers, "{name}");
    };
    let whole_computer = (
        "Allow the whole computer for 30 minutes",
        Some(
            "Every app, with your mouse and keyboard. In a terminal it can run any command as you.",
        ),
    );
    let apart_from_terminals = (
        "Always allow the whole computer, except terminals",
        Some("Every other app, with your mouse and keyboard."),
    );
    let deny = ("Don't allow", None);
    let timed = ("Allow for 30 minutes", None);
    let site_always = ("Always allow", Some("Also on its subdomains."));
    check(
        "app-for-a-named-fonso",
        "Let Cedar use Editor?",
        "It can read this app and act in it.",
        json!([{"label":"Publisher","value":"Example Publisher"}, {"label":"App","value":"com.example.Editor"}]),
        &[
            timed,
            ("Always allow", None),
            whole_computer,
            apart_from_terminals,
            deny,
        ],
    );
    check("mouse-and-keyboard-for-a-named-fonso", "Let Cedar use your mouse and keyboard?",
        "It can bring any app to the front, type, and move your pointer. Move the mouse or press a key to stop it.", json!([]),
        &[("Allow once", None), whole_computer, apart_from_terminals, deny]);
    #[cfg(takeover_timed_approval_reviewed)]
    check(
        "mouse-in-one-app",
        "Let this Fonso use your mouse in Editor for 30 minutes?",
        "Editor may come to the front. Move the mouse or press a key to stop it.",
        json!([{"label":"Publisher","value":"Fixture Publisher"}, {"label":"App","value":"com.example.Editor"}]),
        &[timed, whole_computer, deny],
    );
    check("your-chrome-browse", "Let Cedar browse example.com?",
        "In your Chrome, signed in as you. It can read pages and use ordinary links and buttons. A click can already save something on some sites.", json!([]),
        &[timed, site_always, ("Allow on all public websites for 30 minutes", None), ("Always allow on all public websites", None), deny]);
    check("your-chrome-full", "Let Cedar do everything on example.com?",
        "In your Chrome, signed in as you. Everything you can do there, including signing in, paying, sending and posting.", json!([]),
        &[timed, site_always, deny]);

    let app_rows = |app: &str| {
        json!([
            {"label":"Publisher","value":"Example Publisher"}, {"label":"App","value":app}
        ])
    };
    check("app-changed", "Let this Fonso use Editor?",
        "This app's signature has changed since you allowed it. It may not be the same app any more. It can read this app and act in it.",
        app_rows("com.example.Editor"), &[timed, deny]);
    check("running-app", "Let this Fonso use Editor?",
        "It can read this app and act in it. Other programs can change this app's files, so this ends when it closes.",
        app_rows("com.example.Editor"), &[("Allow until it closes", None), deny]);
    check("shared-runtime", "Let this Fonso use Python?",
        "It can read this app and act in it. Different apps can run in Python. Your yes covers all of them.",
        app_rows("com.apple.python3"), &[timed, whole_computer, deny]);
    check(
        "terminal-for-a-named-fonso",
        "Let Cedar use Ghostty?",
        "It can read this app and act in it. In a terminal it can run any command as you.",
        app_rows(crate::computer_grants::terminal_apps::FIXTURE),
        &[
            timed,
            (
                whole_computer.0,
                Some("Every app, with your mouse and keyboard."),
            ),
            deny,
        ],
    );
    #[cfg(target_os = "linux")]
    check(
        "app-with-accessibility",
        "Let this Fonso use Editor?",
        "It can read this app and act in it.",
        json!([{"label":"Publisher","value":"Example Publisher"}, {"label":"App","value":"com.example.Editor"},
            {"label":"Accessibility","value":"This also switches on your desktop's accessibility support. Without it, Fonsos can't see your apps."}]),
        &[timed, deny],
    );

    const EDIT: &str = "In its own browser. It can read, click and fill in fields. It asks again before it sends a form, as far as the browser can tell. Clicks and typing can already save something on some sites.";
    check("website-edit-more-site", "Let Cedar type on example.com?",
        "In its own browser. So far it can only browse there. It can read, click and fill in fields. It asks again before it sends a form, as far as the browser can tell. Clicks and typing can already save something on some sites.",
        json!([]), &[timed, site_always, deny]);
    check("website-with-a-local-page", "Let Cedar type on example.com?",
        "In its own browser. It can read, click and fill in fields. It asks again before it sends a form, as far as the browser can tell. The page also shows content from your own network. Cedar would see that, too. Clicks and typing can already save something on some sites.",
        json!([]), &[timed, site_always, deny]);
    check(
        "website-exact",
        "Let Cedar type on http://localhost:3000?",
        EDIT,
        json!([]),
        &[timed, ("Always allow", None), deny],
    );
    check(
        "websites-with-subdomains",
        "Let Cedar type on example.com and example.org?",
        EDIT,
        json!([]),
        &[
            timed,
            ("Always allow", Some("Also on their subdomains.")),
            deny,
        ],
    );
    check(
        "websites-one-with-subdomains",
        "Let Cedar type on example.com and http://localhost:3000?",
        EDIT,
        json!([]),
        &[
            timed,
            (
                "Always allow",
                Some("Also on the subdomains of example.com."),
            ),
            deny,
        ],
    );
    check(
        "website-on-this-computer",
        "Let Cedar type on example.com?",
        EDIT,
        json!([]),
        &[
            timed,
            ("Always allow, on this computer only", site_always.1),
            ("Allow on all public websites for 30 minutes", None),
            (
                "Always allow on all public websites, on this computer only",
                None,
            ),
            deny,
        ],
    );
    let long_names = (0..9)
        .map(|i| format!("a-rather-long-name-of-a-shop-{i}.example:8443"))
        .collect::<Vec<_>>();
    let sites = format!("{} and {}", long_names[..8].join(", "), long_names[8]);
    check(
        "websites-too-long-exact",
        "Let Cedar type on these 9 sites?",
        EDIT,
        json!([{"label":"Sites", "value":sites}]),
        &[timed, ("Always allow", None), deny],
    );

    check(
        "login-import-by-hand-only",
        "Copy your shop.example login into the Fonso browser?",
        "This Fonso can then use this site as you. It can't read the cookies themselves.",
        json!([{"label":"Safari", "value":"can't be copied from Safari"}, {"label":"From", "value":"A browser on this computer."}]),
        &[("I'll sign in myself", None), deny],
    );
    #[cfg(not(all(windows, windows_agent_browser_reviewed)))]
    check(
        "login-capture",
        "Save your shop.example login in the Credential Vault?",
        "You sign in yourself, in a new browser window. Some sites then sign you out in your other browsers. Your own browser is not touched.",
        json!([{"label":"Account", "value":"work"}, {"label":"Storage", "value":"In the Credential Vault on this computer."}]),
        &[("Allow", None), deny],
    );

    check(
        "browser-profiles-moved",
        "Use the Fonso browser profiles at their new location?",
        "Keeps 3 browser profiles. Only Fonso browser profiles are affected.",
        json!([{"label":"New location", "value":"/home/ada/browser/profiles"}]),
        &[("Use them here", None), deny],
    );
    check("stuck-browser-with-an-old-lock", "Forget the last Fonso browser, so that a new one can open?",
        "After a restart, CortexKit couldn't confirm that the last one had closed. It checks once more before it forgets it.",
        json!([{"label":"Started", "value":"Time not recorded"}, {"label":"What the check found", "value":"No running program is using the Fonso browser profile; The browser's lock points to a program that has closed"}]),
        &[("Forget it", None), ("Keep it locked", None)]);
}

fn uses_phrase(words: &Value, codes: &[&str]) -> bool {
    words["code"]
        .as_str()
        .is_some_and(|code| codes.contains(&code))
        || words["of"]
            .as_array()
            .is_some_and(|parts| parts.iter().any(|part| uses_phrase(part, codes)))
}

fn occurrences(text: &str, name: &str) -> usize {
    text.match_indices(name)
        .filter(|&(start, _)| {
            let before = text[..start].chars().next_back();
            let mut after = text[start + name.len()..].chars();
            let next = after.next();
            // A host embedded inside a longer host is not another mention of it.
            !before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
                && !next.is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
                && !(next == Some('.') && after.next().is_some_and(char::is_alphanumeric))
        })
        .count()
}

#[test]
fn the_recorded_approval_cards_put_the_question_in_the_title_without_repeating_names() {
    for sample in samples::all() {
        if !matches!(
            sample.kind,
            Some(
                CardKind::WebsiteAccessInCall
                    | CardKind::WebsiteAccessInAdvance
                    | CardKind::UserBrowserSite
                    | CardKind::AppControl
                    | CardKind::Takeover
                    | CardKind::LoginImport
                    | CardKind::LoginCapture
                    | CardKind::ProfileReidentification
                    | CardKind::StuckProfileClearance
            )
        ) {
            continue;
        }
        let params = &sample.body["params"];
        let words = &sample.body["words"];
        let title = params["title"].as_str().unwrap();
        let prompt = params["prompt"].as_str().unwrap();
        assert!(title.ends_with('?'), "{}: {title}", sample.name);
        assert!(
            !prompt.ends_with('?') && !prompt.contains(['\n', '\r']),
            "{}: {prompt}",
            sample.name
        );
        let target = &params["target"];
        let named_target = matches!(target["kind"].as_str(), Some("app" | "site"));
        let origins = params["scope"]["origins"].as_array();
        let names = origins
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(crate::website_grants::website_offer::exact_site_label)
            .chain(
                target["label"]
                    .as_str()
                    .filter(|_| named_target && origins.is_none()),
            );
        let count_title = params["facts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|fact| fact["label"] == "Sites");
        for name in names {
            assert_eq!(
                occurrences(title, name),
                usize::from(!count_title),
                "{}: {title}: {name}",
                sample.name
            );
            let prompt_exception = uses_phrase(
                &words["prompt"],
                &["card_mouse_app_front", "card_shared_runtime"],
            );
            assert!(
                occurrences(prompt, name) <= usize::from(prompt_exception),
                "{}: {prompt}: {name}",
                sample.name
            );
            for option in params["options"].as_array().unwrap() {
                let id = option["id"].as_str().unwrap();
                for field in ["label", "local_label", "detail"] {
                    let Some(text) = option[field].as_str() else {
                        continue;
                    };
                    let detail_exception = field == "detail"
                        && uses_phrase(
                            &words["options"][id][field],
                            &[
                                "card_site_subdomains_some",
                                "card_site_subdomains_of_domains",
                            ],
                        );
                    assert!(
                        occurrences(text, name)
                            <= usize::from(detail_exception || (count_title && field == "detail")),
                        "{}: {text}: {name}",
                        sample.name
                    );
                }
            }
        }
    }
}
