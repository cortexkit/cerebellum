use super::*;
use subc_client_rs::config::{ConfigLayer, ConfigLayerSnapshot};

fn snapshot(layer: ConfigLayer, value: &str) -> ConfigLayerSnapshot {
    ConfigLayerSnapshot::file(
        "cerebellum",
        layer,
        "/fixtures/cerebellum.jsonc",
        Some(value.as_bytes().to_vec()),
    )
}

/// The approvals of a delivered view in which the person chose nothing.
fn default_approvals() -> ApprovalSettings {
    ApprovalSettings {
        #[cfg(takeover_timed_approval_reviewed)]
        takeover_timed: true,
        website_access: WebsiteAccessMode::FullSite,
        ..Default::default()
    }
}

fn review_text(text: &str, base: Option<ConfigView>) -> ConfigReviewReply {
    let generation = base.as_ref().map_or(0, |view| view.generation);
    config_review(
        "cerebellum",
        ConfigReviewRequest::new(generation, vec![snapshot(ConfigLayer::User, text)], base),
    )
}

fn defaults(status: ConfigStatus) -> ConfigView {
    let tuple = SCHEMA
        .1
        .review_tuple(&[], &ValidationContext::new("cerebellum", None))
        .unwrap();
    ConfigView::new(0, tuple.effective, tuple.sources, vec![], status)
}

#[test]
fn managed_settings_schema_passes_canonical_validation() {
    let declaration = config_declaration(Path::new("/fixtures/cerebellum.jsonc")).unwrap();
    subc_config::Schema::new(declaration.schema)
        .unwrap()
        .digest()
        .unwrap();
}

#[test]
fn settings_schema_refuses_a_looser_locked_safety_preset() {
    let mut declaration = schema_declaration();
    let presets =
        &mut declaration["properties"]["browser"]["properties"]["website_approval"]["x-ck-safety"];
    assert_eq!(presets["locked"]["value"], "each_site");
    presets["locked"]["value"] = json!("all_sites");
    let refusal = subc_config::Schema::new(declaration).unwrap_err();
    assert_eq!(refusal.code, subc_config::RefusalCode::SchemaInvalid);
    assert_eq!(refusal.path, BROWSER_WEBSITE_APPROVAL);
}

#[test]
fn safety_level_settings_are_live_simple_and_ordered_toward_tighter_values() {
    let declaration = config_declaration(Path::new("/fixtures/cerebellum.jsonc")).unwrap();
    let schema = Schema::new(declaration.schema).unwrap();
    for (group, name, order, default, presets) in [
        (
            "browser",
            "website_approval",
            json!(["all_sites", "each_site"]),
            json!("each_site"),
            json!({
                "open": {"value": "all_sites", "line": "All public websites up to Edit; Full site access only on named sites"},
                "balanced": {"value": "each_site", "line": "Each new website asks you"},
                "careful": {"value": "each_site", "line": "Each new website asks you"},
                "locked": {"value": "each_site", "line": "Each new website asks you"},
            }),
        ),
        (
            "user_browser",
            "website_approval",
            json!(["all_sites", "each_site"]),
            json!("each_site"),
            json!({
                "open": {"value": "all_sites", "line": "Your Chrome: all public websites up to Edit; Full only on named sites"},
                "balanced": {"value": "each_site", "line": "Each new website in your Chrome asks you"},
                "careful": {"value": "each_site", "line": "Each new website in your Chrome asks you"},
                "locked": {"value": "each_site", "line": "Each new website in your Chrome asks you"},
            }),
        ),
        (
            "computer_use",
            "app_approval",
            json!(["signed_apps", "each_app"]),
            json!("each_app"),
            json!({
                "open": {"value": "signed_apps", "line": "Signed apps don't ask"},
                "balanced": {"value": "each_app", "line": "Each new app asks you"},
                "careful": {"value": "each_app", "line": "Each new app asks you"},
                "locked": {"value": "each_app", "line": "Each new app asks you"},
            }),
        ),
        #[cfg(takeover_timed_approval_reviewed)]
        (
            "computer_use",
            "takeover_approval",
            json!(["timed", "each_action"]),
            json!("timed"),
            json!({
                "open": {"value": "timed", "line": "One approval allows use of your mouse in an app for 30 minutes"},
                "balanced": {"value": "timed", "line": "One approval allows use of your mouse in an app for 30 minutes"},
                "careful": {"value": "timed", "line": "One approval allows use of your mouse in an app for 30 minutes"},
                "locked": {"value": "each_action", "line": "Each use of your mouse asks you"},
            }),
        ),
        (
            "approvals",
            "website_access",
            json!(["full_site", "by_level"]),
            json!("full_site"),
            json!({
                "open": {"value": "full_site", "line": "One approval gives Full site access on named sites"},
                "balanced": {"value": "full_site", "line": "One approval gives Full site access on named sites"},
                "careful": {"value": "by_level", "line": "Approve Browse, Edit or Full site access as needed"},
                "locked": {"value": "by_level", "line": "Approve Browse, Edit or Full site access as needed"},
            }),
        ),
    ] {
        let leaf = &schema.normalized()["properties"][group]["properties"][name];
        assert_eq!(leaf["x-ck-bound"], "raise_only", "{group}.{name}");
        assert_eq!(leaf["x-ck-ordering"], order);
        assert_eq!(leaf["x-ck-level"], "simple");
        assert_eq!(leaf["x-ck-apply"], "live");
        assert_eq!(leaf["default"], default);
        assert_eq!(leaf["x-ck-safety"], presets, "{group}.{name}");
        let choices = leaf["oneOf"].as_array().unwrap();
        let values: Vec<_> = choices.iter().map(|choice| &choice["const"]).collect();
        assert_eq!(json!(values), order);
        assert!(leaf.get("enum").is_none());

        for value in order.as_array().unwrap() {
            let text = json!({group: {name: value}}).to_string();
            let reply = review_text(&text, Some(defaults(ConfigStatus::Active)));
            assert!(reply.refusals.is_empty(), "{text}: {:?}", reply.refusals);
            assert_eq!(reply.fields.len(), 1, "{text}");
            assert_eq!(reply.fields[0].path, format!("/{group}/{name}"));
            assert_eq!(reply.fields[0].apply, ApplyKind::Live);
        }
    }

    let layers = [LayerValue::new(
        Layer::User,
        json!({
            "browser": {"website_approval":"all_sites"},
            "user_browser": {"website_approval":"all_sites"},
            "computer_use": {"app_approval":"signed_apps"},
            "approvals": {"device_check":true,"website_access":"full_site"}
        }),
    )];
    let tuple = schema
        .review_tuple(&layers, &ValidationContext::default())
        .unwrap();
    let view = ConfigView::new(
        0,
        tuple.effective,
        tuple.sources,
        vec![],
        ConfigStatus::Active,
    );
    let startup = StartupSettings::from_view(&view).unwrap();
    assert_eq!(startup.browser.choice, BrowserChoice::Disabled);
    assert_eq!(
        startup.live.approvals,
        ApprovalSettings {
            browser_all_sites: true,
            user_browser_all_sites: true,
            signed_apps: true,
            #[cfg(takeover_timed_approval_reviewed)]
            takeover_timed: true,
            device_check: true,
            website_access: WebsiteAccessMode::FullSite,
        }
    );
}

/// The safety level isn't stored anywhere. Where nobody chose one, every setting has
/// its own default, and the apps show that computer as Balanced.
#[test]
fn the_default_of_every_setting_with_safety_levels_is_its_balanced_value() {
    let mut checked = 0;
    let groups = &SCHEMA.1.normalized()["properties"];
    for (group, declared) in groups.as_object().unwrap() {
        for (name, leaf) in declared["properties"].as_object().unwrap() {
            let Some(levels) = leaf.get("x-ck-safety") else {
                continue;
            };
            let path = format!("/{group}/{name}");
            assert_eq!(leaf["default"], levels["balanced"]["value"], "{path}");
            checked += 1;
        }
    }
    assert_eq!(
        checked,
        4 + usize::from(cfg!(takeover_timed_approval_reviewed))
    );
}

/// Without a choice of the person one approval lasts 30 minutes. While the settings
/// can't be read, nobody knows whether they chose to be asked for each action.
#[cfg(takeover_timed_approval_reviewed)]
#[test]
fn the_mouse_asks_for_each_action_only_if_chosen_or_unknown() {
    let mut view = defaults(ConfigStatus::Active);
    assert_eq!(view.sources.get(TAKEOVER_APPROVAL), Some(&Layer::Default));
    assert!(config_apply(&view).unwrap().approvals.takeover_timed);
    view.effective["computer_use"]["takeover_approval"] = json!("each_action");
    assert!(!config_apply(&view).unwrap().approvals.takeover_timed);
    view.effective["computer_use"]["takeover_approval"] = json!("sometimes");
    assert!(config_apply(&view).is_err());
    view.effective["computer_use"]
        .as_object_mut()
        .unwrap()
        .remove("takeover_approval");
    assert!(config_apply(&view).unwrap().approvals.takeover_timed);
    assert!(!LiveSettings::default().approvals.takeover_timed);
}

/// The switch lies with Approvals. Ours is kept, hidden, for files that set it
/// and for an Approvals without that switch, and no safety level writes it.
#[test]
fn the_former_device_check_setting_is_hidden_and_still_read() {
    let declaration = config_declaration(Path::new("/fixtures/cerebellum.jsonc")).unwrap();
    let schema = Schema::new(declaration.schema).unwrap();
    let leaf = &schema.normalized()["properties"]["approvals"]["properties"]["device_check"];
    assert_eq!(leaf["type"], "boolean");
    assert_eq!(leaf["default"], false);
    assert_eq!(leaf["x-ck-hidden"], true);
    assert!(leaf.get("x-ck-safety").is_none());
    assert!(leaf["description"]
        .as_str()
        .unwrap()
        .contains("Approvals decides now"));
    for value in [false, true] {
        let text = json!({"approvals": {"device_check": value}}).to_string();
        let reply = review_text(&text, Some(defaults(ConfigStatus::Active)));
        assert!(reply.refusals.is_empty(), "{text}: {:?}", reply.refusals);
        assert_eq!(reply.fields.len(), 1, "{text}");
        assert_eq!(reply.fields[0].path, DEVICE_CHECK);
        assert_eq!(reply.fields[0].apply, ApplyKind::Live);
    }
}

/// The card for changed settings warns of a change only if the setting says
/// which of its values protects more. The strictest one comes last.
#[test]
fn settings_that_let_a_fonso_do_more_say_which_value_protects() {
    let declaration = config_declaration(Path::new("/fixtures/cerebellum.jsonc")).unwrap();
    let schema = Schema::new(declaration.schema).unwrap();
    for (group, name, order) in [
        ("computer_use", "app_use", ["foreground", "background"]),
        ("browser", "mode", ["automatic", "off"]),
    ] {
        let leaf = &schema.normalized()["properties"][group]["properties"][name];
        assert_eq!(leaf["x-ck-bound"], "raise_only", "{group}.{name}");
        assert_eq!(leaf["x-ck-ordering"], json!(order), "{group}.{name}");
        assert_eq!(leaf["default"], order[1], "{group}.{name}");
    }
}

#[test]
fn settings_review_displays_the_choice_but_only_accepts_the_stored_value() {
    let properties = &SCHEMA.1.normalized()["properties"];
    let websites = [
        ("all_sites", "Offer one approval for all public websites"),
        ("each_site", "Ask for each website"),
    ];
    for (group, name, choices) in [
        ("browser", "website_approval", websites),
        ("user_browser", "website_approval", websites),
        (
            "computer_use",
            "app_approval",
            [
                ("signed_apps", "Let Fonsos use signed apps without asking"),
                ("each_app", "Ask for each app"),
            ],
        ),
        #[cfg(takeover_timed_approval_reviewed)]
        (
            "computer_use",
            "takeover_approval",
            [
                ("timed", "Allow up to 30 minutes in one app"),
                ("each_action", "Ask for each action"),
            ],
        ),
        (
            "computer_use",
            "app_use",
            [
                ("background", "Keep apps in the background"),
                ("foreground", "Let Fonsos bring apps to the front"),
            ],
        ),
    ] {
        let leaf = &properties[group]["properties"][name];
        assert!(leaf.get("enum").is_none(), "{group}.{name}");
        assert_eq!(
            leaf["oneOf"],
            json!(choices.map(|(key, title)| json!({"const": key, "title": title}))),
            "{group}.{name}"
        );
        for (key, title) in choices {
            let review = |value| review_text(&json!({group: {name: value}}).to_string(), None);
            assert!(review(key).refusals.is_empty(), "{key}");
            let rejected = review(title);
            assert_eq!(rejected.refusals.len(), 1, "{title}");
            assert_eq!(rejected.refusals[0].code, "value_invalid", "{title}");
            // app_use goes through the desktop parser before the schema check.
            let reason = if name == "app_use" {
                "not_one_of"
            } else {
                "settings schema refused this field"
            };
            assert_eq!(rejected.refusals[0].reasons, [reason], "{title}");
        }
    }
}

#[test]
fn website_access_picker_explains_both_levels_without_changing_their_order() {
    let declaration = config_declaration(Path::new("/fixtures/cerebellum.jsonc")).unwrap();
    let schema = Schema::new(declaration.schema).unwrap();
    let leaf = &schema.normalized()["properties"]["approvals"]["properties"]["website_access"];
    assert_eq!(leaf["title"], "Website access per approval");
    assert_eq!(leaf["default"], "full_site");
    assert_eq!(leaf["x-ck-ordering"], json!(["full_site", "by_level"]));
    assert_eq!(
        leaf["oneOf"],
        json!([
            {"const":"full_site", "title":"Full site access", "description":"One approval covers lasting changes and submitting forms, including sign-in and payment forms."},
            {"const":"by_level", "title":"Ask by level", "description":"Ask for Browse, Edit or Full site access as needed."}
        ])
    );
}

/// Without a choice of the person one approval offers full access to the site, as at
/// Balanced. While the settings can't be read, nobody knows what they chose.
#[test]
fn a_website_asks_for_each_level_only_if_chosen_or_unknown() {
    let mut view = defaults(ConfigStatus::Active);
    assert_eq!(view.sources.get(WEBSITE_ACCESS), Some(&Layer::Default));
    let mode = |view: &ConfigView| config_apply(view).unwrap().approvals.website_access;
    assert_eq!(mode(&view), WebsiteAccessMode::FullSite);
    let levels = &SCHEMA.1.normalized()["properties"]["approvals"]["properties"]["website_access"]
        ["x-ck-safety"];
    for (level, expected) in [
        ("open", WebsiteAccessMode::FullSite),
        ("balanced", WebsiteAccessMode::FullSite),
        ("careful", WebsiteAccessMode::ByLevel),
        ("locked", WebsiteAccessMode::ByLevel),
    ] {
        view.effective["approvals"]["website_access"] = levels[level]["value"].clone();
        view.sources.insert(WEBSITE_ACCESS.into(), Layer::User);
        assert_eq!(mode(&view), expected, "{level}");
    }
    view.effective["approvals"]
        .as_object_mut()
        .unwrap()
        .remove("website_access");
    view.sources.remove(WEBSITE_ACCESS);
    assert_eq!(mode(&view), WebsiteAccessMode::FullSite);
    assert_eq!(
        LiveSettings::default().approvals.website_access,
        WebsiteAccessMode::ByLevel
    );
}

#[test]
fn unrecognized_website_access_is_refused_at_review_and_at_delivery() {
    for unsupported in [
        json!("all_sites"),
        json!("full-site"),
        json!(true),
        Value::Null,
    ] {
        let mut view = defaults(ConfigStatus::Active);
        view.effective["approvals"]["website_access"] = json!("full_site");
        view.sources.insert(WEBSITE_ACCESS.into(), Layer::User);
        let text = json!({"approvals":{"website_access":unsupported}}).to_string();
        let reply = review_text(&text, Some(view.clone()));
        assert!(reply.fields.is_empty(), "{text}");
        assert_eq!(reply.refusals.len(), 1, "{text}");
        assert_eq!(reply.refusals[0].code, "value_invalid", "{text}");
        assert_eq!(reply.refusals[0].paths, [WEBSITE_ACCESS], "{text}");

        view.effective["approvals"]["website_access"] = unsupported;
        assert_eq!(
            config_apply(&view).unwrap_err(),
            format!("settings delivery has an invalid value for {WEBSITE_ACCESS}")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn live_website_access_rejects_an_unknown_value_without_replacing_live_settings() {
    use std::time::Duration;
    use subc_client_rs::config::ConfigGetReply;
    use subc_protocol::{Frame, FrameType, PROTOCOL_VERSION};
    use tokio::sync::{mpsc, watch};

    let frame = |ty, corr, value: Value| {
        Frame::build_with_version(
            PROTOCOL_VERSION,
            ty,
            crate::control_flags(),
            0,
            0,
            corr,
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap()
    };
    let (writer, mut sent) = mpsc::channel::<Frame>(8);
    let session = Session::new(PROTOCOL_VERSION);
    let (installed, mut updates) = watch::channel(LiveSettings::default());
    let driver = session.live(
        &writer,
        None,
        move |settings| {
            installed.send_replace(settings);
        },
        || panic!("a refused pending view leaves the settings in force"),
    );
    let daemon = async {
        for (generation, value, mode) in [
            (1, "full_site", Some(WebsiteAccessMode::FullSite)),
            (2, "unsupported", None),
            (3, "by_level", Some(WebsiteAccessMode::ByLevel)),
        ] {
            let before = *updates.borrow();
            let changed = json!({
                "op": "config.changed", "generation": generation, "fields": [WEBSITE_ACCESS],
            });
            assert!(session.take(&frame(FrameType::Push, 0, changed)));
            let get = sent.recv().await.unwrap();
            let body: Value = serde_json::from_slice(&get.body).unwrap();
            assert_eq!(body["op"], "config.get");
            let mut view = ConfigView::new(
                generation,
                json!({"approvals":{"website_access":value}}),
                [(WEBSITE_ACCESS.into(), Layer::User)].into(),
                vec![],
                ConfigStatus::Pending,
            );
            view.attempt = Some(generation);
            let reply = serde_json::to_value(ConfigGetReply::new(None, Some(view))).unwrap();
            assert!(session.take(&frame(FrameType::Response, get.header.corr, reply)));

            let report = sent.recv().await.unwrap();
            let body: Value = serde_json::from_slice(&report.body).unwrap();
            assert_eq!(body["op"], "config.applied");
            assert_eq!(body["generation"], generation);
            assert_eq!(body["attempt"], generation);
            if let Some(mode) = mode {
                assert_eq!(body["result"], "ack");
                assert!(updates.has_changed().unwrap());
                assert_eq!(updates.borrow_and_update().approvals.website_access, mode);
            } else {
                assert_eq!(body["result"], "nack");
                assert_eq!(
                    body["reasons"],
                    json!([format!(
                        "settings delivery has an invalid value for {WEBSITE_ACCESS}"
                    )])
                );
                assert_eq!(before.approvals.website_access, WebsiteAccessMode::FullSite);
                assert!(!updates.has_changed().unwrap());
                assert_eq!(*updates.borrow(), before);
            }
            assert!(session.take(&frame(
                FrameType::Response,
                report.header.corr,
                json!({"op":"config.applied"}),
            )));
        }
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! { () = daemon => {}, () = driver => panic!("live settings watcher exited") }
    })
    .await
    .expect("each delivered view must receive an apply report");
}

#[test]
fn takeover_setting_only_offers_timed_in_reviewed_builds() {
    let properties = &SCHEMA.1.normalized()["properties"]["computer_use"]["properties"];
    let mut view = defaults(ConfigStatus::Active);
    view.effective["computer_use"]["takeover_approval"] = json!("timed");
    #[cfg(not(takeover_timed_approval_reviewed))]
    {
        assert!(properties.get("takeover_approval").is_none());
        assert!(config_apply(&view).unwrap_err().contains(TAKEOVER_APPROVAL));
        let reply = review_text(r#"{"computer_use":{"takeover_approval":"timed"}}"#, None);
        assert!(!reply.refusals.is_empty());
    }
    #[cfg(takeover_timed_approval_reviewed)]
    {
        assert_eq!(
            properties["takeover_approval"]["oneOf"],
            json!([
                {"const":"timed", "title":"Allow up to 30 minutes in one app"},
                {"const":"each_action", "title":"Ask for each action"}
            ])
        );
        assert!(config_apply(&view).unwrap().approvals.takeover_timed);
    }
}

#[test]
fn schema_and_defaults_are_accepted() {
    let declaration = config_declaration(Path::new("/fixtures/cerebellum.jsonc")).unwrap();
    Schema::new(declaration.schema).unwrap();
    let startup = StartupSettings::from_view(&defaults(ConfigStatus::Unstamped)).unwrap();
    assert_eq!(startup.health, HealthConfig::DEFAULT);
    assert!(startup.agent_cursor);
    assert_eq!(startup.browser.choice, BrowserChoice::Disabled);
    assert_eq!(
        startup.live,
        LiveSettings {
            approvals: default_approvals(),
            #[cfg(permission_notice_reviewed)]
            permission_notices: true,
            ..Default::default()
        }
    );
}

#[test]
fn permission_notices_are_on_by_default_and_only_in_reviewed_builds() {
    let properties = &SCHEMA.1.normalized()["properties"]["computer_use"]["properties"];
    let off = r#"{"computer_use":{"permission_notices":false}}"#;
    let mut view = defaults(ConfigStatus::Active);
    #[cfg(not(permission_notice_reviewed))]
    {
        assert!(properties.get("permission_notices").is_none());
        assert_eq!(
            review_text(off, None).refusals[0].reasons,
            ["unknown_member"]
        );
        view.effective["computer_use"]["permission_notices"] = json!(false);
        assert!(config_apply(&view).is_err());
    }
    #[cfg(permission_notice_reviewed)]
    {
        assert_eq!(properties["permission_notices"]["default"], true);
        assert_eq!(
            properties["permission_notices"]["x-ck-platforms"],
            json!(["macos"])
        );
        // The pane has a new name since macOS 27. Tests don't run only on a Mac.
        let description = properties["permission_notices"]["description"]
            .as_str()
            .unwrap();
        let pane = crate::computer_capability::settings_pane_name();
        assert!(
            description.ends_with(&format!("Privacy & Security → {pane}.")),
            "{description}"
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            pane,
            "System & App Protection Override (Device Control and Data Access before macOS 27.3, \
             Accessibility before macOS 27)"
        );
        assert!(config_apply(&view).unwrap().permission_notices);
        view.effective["computer_use"]["permission_notices"] = json!(false);
        assert!(!config_apply(&view).unwrap().permission_notices);
        view.effective["computer_use"]["permission_notices"] = json!("no");
        assert!(config_apply(&view)
            .unwrap_err()
            .contains(PERMISSION_NOTICES));
        // A change takes effect without a restart.
        let reply = review_text(off, Some(defaults(ConfigStatus::Active)));
        assert!(reply.refusals.is_empty(), "{:?}", reply.refusals);
        assert_eq!(reply.fields.len(), 1);
        assert_eq!(reply.fields[0].path, PERMISSION_NOTICES);
        assert_eq!(reply.fields[0].apply, ApplyKind::Live);
        let wrong = r#"{"computer_use":{"permission_notices":1}}"#;
        assert_eq!(
            review_text(wrong, None).refusals[0].paths,
            [PERMISSION_NOTICES]
        );
    }
}

#[test]
fn published_subc_settings_vectors_match_schema_and_default_sources() {
    let schema: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/config-settings-v1/schema.reply.json"
    ))
    .unwrap();
    let show: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/config-settings-v1/show-default.reply.json"
    ))
    .unwrap();
    let admitted = Schema::new(schema["schema"].clone()).unwrap();
    assert_eq!(
        serde_json::to_value(admitted.digest().unwrap()).unwrap(),
        schema["schema_digest"]
    );
    // config.show through the default layer is a projection, not a complete
    // delivery tuple: the example's required credential is absent by design.
    assert_eq!(admitted.defaults(), show["effective"]);
    let sources: std::collections::BTreeMap<String, Layer> =
        serde_json::from_value(show["sources"].clone()).unwrap();
    assert_eq!(
        sources,
        [
            ("/group/enabled".into(), Layer::Default),
            ("/limit".into(), Layer::Default)
        ]
        .into()
    );
}

#[cfg(unix)]
#[test]
fn existing_macos_jsonc_reviews_without_conversion() {
    let legacy = include_str!("../../tests/fixtures/legacy-macos-settings.jsonc");
    let reply = review_text(legacy, None);
    assert!(reply.refusals.is_empty(), "{:?}", reply.refusals);
    assert_eq!(
        reply.fields.len(),
        18 + usize::from(cfg!(takeover_timed_approval_reviewed))
            + usize::from(cfg!(permission_notice_reviewed))
    );
    let expected = browser_config::parse_browser_config(legacy)
        .unwrap()
        .unwrap();
    let value = serde_json::from_str(&subc_jsonc::jsonc_to_json(legacy).unwrap()).unwrap();
    let tuple = SCHEMA
        .1
        .review_tuple(
            &[LayerValue::new(Layer::User, value)],
            &ValidationContext::new("cerebellum", None),
        )
        .unwrap();
    let view = ConfigView::new(
        0,
        tuple.effective,
        tuple.sources,
        vec![],
        ConfigStatus::Unstamped,
    );
    let startup = StartupSettings::from_view(&view).unwrap();
    assert_eq!(startup.browser.choice, BrowserChoice::Disabled);
    assert_eq!(
        startup.browser.timing,
        BrowserTiming::from_config(&expected)
    );
    assert_eq!(startup.health, config::parse_config(legacy).unwrap().health);
    // The file names every former time-limit and health setting, some with
    // values other than the fixed ones; they load and are ignored.
    assert_eq!(startup.health, HealthConfig::DEFAULT);
    assert_eq!(startup.browser.timing, BrowserTiming::default());
}

fn absolute_path() -> &'static str {
    if cfg!(windows) {
        r"C:\fixture\browser"
    } else {
        "/fixture/browser"
    }
}

const STARTUP_STATUSES: [ConfigStatus; 3] = [
    ConfigStatus::Unstamped,
    ConfigStatus::Active,
    ConfigStatus::Pending,
];

fn user_browser_view(value: Value, status: ConfigStatus) -> ConfigView {
    let tuple = SCHEMA
        .1
        .review_tuple(
            &[LayerValue::new(Layer::User, value)],
            &ValidationContext::new("cerebellum", None),
        )
        .unwrap();
    ConfigView::new(0, tuple.effective, tuple.sources, vec![], status)
}

#[test]
fn agent_browser_selector_is_visible_and_restart_only() {
    let declaration = config_declaration(Path::new("/fixtures/cerebellum.jsonc")).unwrap();
    let browser = &declaration.schema["properties"]["browser"];
    assert_eq!(browser["x-ck-level"], "simple");
    assert_eq!(
        browser["properties"]["mode"],
        json!({
            "type": "string",
            "title": "Own browser for each Fonso",
            "description": "Lets each Fonso open websites in a browser of its own, the stable version of Google Chrome. With Off, Fonsos have no browser of their own.",
            "default": "off",
            "oneOf": [{"const":"automatic", "title":"Automatic"}, {"const":"off", "title":"Off"}],
            "x-ck-apply": ApplyKind::ModuleRestart,
            "x-ck-layers": ["user"],
            "x-ck-bound": "raise_only",
            "x-ck-ordering": ["automatic", "off"],
        })
    );
}

#[test]
fn browser_mode_alone_decides_startup_choice_for_each_status() {
    let automatic = BrowserChoice::Automatic {
        product: BrowserProduct::ChromeStable,
    };
    let mut legacy = json!({"executable_path":absolute_path(), "expected_identity":if cfg!(all(windows, windows_agent_browser_reviewed)) {
        json!({"windows_publisher":"Google LLC"})
    } else {
        json!("legacy identity")
    }});
    let legacy_omitted = legacy.clone();
    legacy["mode"] = json!("off");
    let legacy_off = legacy.clone();
    legacy["mode"] = json!("automatic");
    let path_only = json!({"executable_path":absolute_path()});
    let mut cases = vec![
        (json!({}), BrowserChoice::Disabled),
        (json!({"browser":{"mode":"off"}}), BrowserChoice::Disabled),
        (
            json!({"browser":{"launch_handshake_deadline_ms":700}}),
            BrowserChoice::Disabled,
        ),
        (json!({"browser":legacy_omitted}), BrowserChoice::Disabled),
        (json!({"browser":legacy_off}), BrowserChoice::Disabled),
        (json!({"browser":{"mode":"automatic"}}), automatic.clone()),
        (json!({"browser":legacy}), automatic.clone()),
    ];
    if cfg!(all(windows, windows_agent_browser_reviewed)) {
        cases.push((
            json!({"browser":path_only.clone()}),
            BrowserChoice::Disabled,
        ));
    }
    for (value, expected) in cases {
        for status in STARTUP_STATUSES {
            let reply = review_text(&value.to_string(), Some(defaults(status.clone())));
            assert!(reply.refusals.is_empty(), "{value}: {:?}", reply.refusals);
            if let Some(mode) = value.pointer(BROWSER_MODE) {
                let change = reply
                    .fields
                    .iter()
                    .find(|field| field.path == BROWSER_MODE)
                    .unwrap();
                assert_eq!(change.apply, ApplyKind::ModuleRestart);
                assert_eq!(change.new_source, Layer::User);
                assert_eq!(change.new, RecordedValue::new(mode.clone()));
            }
            let view = user_browser_view(value.clone(), status.clone());
            assert!(config_apply(&view).is_ok(), "{value} {status:?}");
            let startup = StartupSettings::from_view(&view).unwrap();
            assert_eq!(startup.browser.choice, expected, "{value} {status:?}");
            assert_eq!(
                view.effective.pointer(BROWSER_MODE).unwrap(),
                if expected == automatic {
                    "automatic"
                } else {
                    "off"
                }
            );
            let config = startup.browser.timing.into_pathless_config();
            // A former time-limit setting in the file is ignored.
            assert_eq!(
                config.launch_handshake_deadline_ms,
                browser_config::LAUNCH_HANDSHAKE_DEADLINE_MS
            );
            assert_eq!(config.expected_identity, None);
            assert_eq!(config.executable_path, None);
        }
    }
    if !cfg!(all(windows, windows_agent_browser_reviewed)) {
        for status in STARTUP_STATUSES {
            let value = json!({"browser":path_only});
            assert_eq!(
                review_text(&value.to_string(), None).refusals[0].reasons,
                ["expected_identity_required"]
            );
            let view = user_browser_view(value, status);
            assert!(config_apply(&view).is_err());
            assert!(StartupSettings::from_view(&view).is_err());
        }
    }
}

#[test]
fn invalid_mode_or_legacy_empty_value_is_refused_at_review_apply_and_startup() {
    for (path, key, invalid, reason) in [
        (BROWSER_MODE, "mode", json!("auto"), "not_one_of"),
        (BROWSER_MODE, "mode", json!("Automatic"), "not_one_of"),
        (BROWSER_MODE, "mode", json!(true), "wrong_type"),
        (PATH, "executable_path", json!(""), "path_not_absolute"),
        (IDENTITY, "expected_identity", json!(""), "wrong_type"),
    ] {
        for status in STARTUP_STATUSES {
            let base = user_browser_view(json!({"browser":{"mode":"automatic"}}), status);
            let reply = review_text(
                &json!({"browser":{key:invalid}}).to_string(),
                Some(base.clone()),
            );
            assert!(reply.fields.is_empty());
            assert_eq!(reply.refusals[0].code, "value_invalid");
            assert_eq!(reply.refusals[0].paths, [path]);
            assert_eq!(reply.refusals[0].reasons, [reason]);
            let mut view = base.clone();
            view.effective["browser"][key] = invalid.clone();
            view.sources.insert(path.into(), Layer::User);
            assert!(config_apply(&view).is_err());
            assert!(StartupSettings::from_view(&view).is_err());
            assert_eq!(
                StartupSettings::from_view(&base).unwrap().browser.choice,
                BrowserChoice::Automatic {
                    product: BrowserProduct::ChromeStable
                }
            );
        }
    }
}

#[test]
fn browser_mode_source_is_checked_at_apply_and_startup_even_when_mode_is_omitted() {
    for status in STARTUP_STATUSES {
        for mode in [Some("automatic"), Some("off"), None] {
            for source in [
                None,
                Some(Layer::Default),
                Some(Layer::User),
                Some(Layer::Workspace),
            ] {
                let mut view = defaults(status.clone());
                if let Some(mode) = mode {
                    view.effective["browser"]["mode"] = json!(mode);
                } else {
                    view.effective["browser"]
                        .as_object_mut()
                        .unwrap()
                        .remove("mode");
                }
                view.sources.remove(BROWSER_MODE);
                if let Some(source) = source {
                    view.sources.insert(BROWSER_MODE.into(), source);
                }
                let accepted = if mode == Some("automatic") {
                    source == Some(Layer::User)
                } else {
                    source != Some(Layer::Workspace)
                };
                assert_eq!(
                    config_apply(&view).is_ok(),
                    accepted,
                    "{status:?} {mode:?} {source:?}"
                );
                let startup = StartupSettings::from_view(&view);
                assert_eq!(startup.is_ok(), accepted, "{status:?} {mode:?} {source:?}");
                if let Ok(startup) = startup {
                    let expected = if mode == Some("automatic") {
                        BrowserChoice::Automatic {
                            product: BrowserProduct::ChromeStable,
                        }
                    } else {
                        BrowserChoice::Disabled
                    };
                    assert_eq!(startup.browser.choice, expected);
                }
            }
        }
    }
}

#[test]
fn review_reports_every_changed_field_and_source() {
    let identity = if cfg!(all(windows, windows_agent_browser_reviewed)) {
        json!({"windows_publisher":"Google LLC"})
    } else {
        json!("fixture")
    };
    let value = json!({"health":{"dispatch_heartbeat_stale_ms": 12,"queue_age_stale_ms": 24},
        "computer_use":{"agent_cursor":false,"app_use":"foreground"},
        "browser":{"executable_path": absolute_path(), "expected_identity":identity,
            "launch_handshake_deadline_ms": 1234, "termination_grace_period_ms": 2345,
            "browser_idle_timeout_ms": 3456, "browser_exit_observation_deadline_ms": 4567,
            "navigation_settle_deadline_ms": crate::browser::QUIET_MS + 1}});
    let eligible = review_text(&value.to_string(), Some(defaults(ConfigStatus::Active)));
    assert!(eligible.refusals.is_empty(), "{:?}", eligible.refusals);
    assert_eq!(eligible.fields.len(), 11);
    for field in &eligible.fields {
        assert_eq!(
            field.new,
            RecordedValue::new(value.pointer(&field.path).unwrap().clone())
        );
        assert_eq!(field.old_source, Layer::Default);
        assert_eq!(field.new_source, Layer::User);
        assert_eq!(
            field.apply,
            if field.path == APP_USE {
                ApplyKind::Live
            } else {
                ApplyKind::ModuleRestart
            }
        );
    }
    let unchanged = review_text("{}", Some(defaults(ConfigStatus::Active)));
    assert!(unchanged.fields.is_empty());
    let same_value_new_source = review_text(
        r#"{"computer_use":{"app_use":"background"}}"#,
        Some(defaults(ConfigStatus::Active)),
    );
    assert_eq!(same_value_new_source.fields.len(), 1);
    assert_eq!(same_value_new_source.fields[0].new_source, Layer::User);
    assert_eq!(
        same_value_new_source.fields[0].old,
        same_value_new_source.fields[0].new
    );
    let new_install = review_text("{}", None);
    assert_eq!(
        new_install.fields.len(),
        18 + usize::from(cfg!(takeover_timed_approval_reviewed))
            + usize::from(cfg!(permission_notice_reviewed))
    );
    assert!(new_install
        .fields
        .iter()
        .all(|field| field.old == RecordedValue::new(Value::Null)));
}

#[test]
fn review_refuses_invalid_values_with_legacy_reasons() {
    // Former settings are ignored by the parsers but stay declared with their
    // old bounds, so the settings schema still refuses values out of them.
    let schema_refused = "settings schema refused this field";
    let cases = [
        (
            "health",
            "dispatch_heartbeat_stale_ms",
            json!(0),
            schema_refused,
        ),
        ("health", "queue_age_stale_ms", json!(23.5), schema_refused),
        ("computer_use", "agent_cursor", json!(1), "not_boolean"),
        ("computer_use", "app_use", json!("front"), "not_one_of"),
        (
            "browser",
            "executable_path",
            json!("relative/path"),
            "path_not_absolute",
        ),
        ("browser", "expected_identity", json!(""), "wrong_type"),
        (
            "browser",
            "launch_handshake_deadline_ms",
            json!(MAX_LAUNCH_DEADLINE_MS + 1),
            schema_refused,
        ),
        (
            "browser",
            "termination_grace_period_ms",
            json!(MAX_TERMINATION_DEADLINE_MS + 1),
            schema_refused,
        ),
        (
            "browser",
            "browser_idle_timeout_ms",
            json!(0),
            "not_positive",
        ),
        (
            "browser",
            "browser_exit_observation_deadline_ms",
            json!(MAX_TERMINATION_DEADLINE_MS + 1),
            schema_refused,
        ),
        (
            "browser",
            "navigation_settle_deadline_ms",
            json!(crate::browser::QUIET_MS),
            schema_refused,
        ),
    ];
    for (section, field, value, reason) in cases {
        let reply = review_text(&json!({section:{field:value}}).to_string(), None);
        assert!(reply.fields.is_empty(), "{section}.{field}");
        assert_eq!(reply.refusals[0].paths, [format!("/{section}/{field}")]);
        assert_eq!(reply.refusals[0].reasons, [reason]);
    }
    let reply = review_text(
        &json!({"browser":{"executable_path":absolute_path()}}).to_string(),
        None,
    );
    if cfg!(all(windows, windows_agent_browser_reviewed)) {
        assert!(reply.refusals.is_empty());
    } else {
        assert_eq!(reply.refusals[0].paths, [PATH, IDENTITY]);
        assert_eq!(reply.refusals[0].reasons, ["expected_identity_required"]);
    }
}

#[test]
fn review_rejects_unrecognized_shapes_and_non_user_layers() {
    for (text, reason) in [
        (r#"{"extra": true}"#, "value_invalid"),
        (r#"{"browser":null}"#, "value_invalid"),
        (r#"{"computer_use":{"app_use":null}}"#, "value_invalid"),
        (
            r#"{"health":{"dispatch_heartbeat_stale_ms": {"value": 30}}}"#,
            "value_invalid",
        ),
    ] {
        assert_eq!(review_text(text, None).refusals[0].code, reason, "{text}");
    }
    let reply = config_review(
        "cerebellum",
        ConfigReviewRequest::new(0, vec![snapshot(ConfigLayer::Workspace, "{}")], None),
    );
    assert_eq!(reply.refusals[0].code, "layer_forbidden");
    assert!(review_text(
        "{ /* comment */ \"computer_use\": { \"app_use\": \"foreground\", }, }",
        None
    )
    .refusals
    .is_empty());
}

#[test]
fn effective_app_use_tracks_delivery_status() {
    for status in [
        ConfigStatus::Unstamped,
        ConfigStatus::Active,
        ConfigStatus::Pending,
    ] {
        let mut view = defaults(status.clone());
        view.effective["computer_use"]["app_use"] = json!("foreground");
        assert_eq!(
            config_apply(&view).unwrap(),
            LiveSettings {
                approvals: default_approvals(),
                app_use: AppUse::Foreground,
                approved: status != ConfigStatus::Unstamped,
                #[cfg(permission_notice_reviewed)]
                permission_notices: true,
            }
        );
        view.status = ConfigStatus::Failed;
        assert!(config_apply(&view).is_err());
    }
}

#[cfg(not(all(windows, windows_agent_browser_reviewed)))]
#[test]
fn invalid_browser_pairing_refuses_the_whole_unstamped_view() {
    let mut view = defaults(ConfigStatus::Unstamped);
    view.effective["computer_use"]["app_use"] = json!("foreground");
    view.effective["browser"]["executable_path"] = json!(absolute_path());
    view.sources.insert(PATH.into(), Layer::User);
    assert!(config_apply(&view)
        .unwrap_err()
        .contains("required when browser.executable_path is set"));
}

#[cfg(all(windows, windows_agent_browser_reviewed))]
#[test]
fn windows_bound_legacy_settings_validate_the_publisher_but_do_not_enable_discovery() {
    let review = |browser: Value| review_text(&json!({"browser": browser}).to_string(), None);
    for invalid in [
        json!("Google LLC"),
        json!({}),
        json!({"windows_publisher": "Other"}),
        json!({"windows_publisher": 1}),
        json!({"windows_publisher":"Google LLC", "extra":true}),
    ] {
        let reply = review(json!({"expected_identity": invalid}));
        assert_eq!(reply.refusals[0].code, "value_invalid", "{invalid}");
    }

    let publisher = json!({"expected_identity": {"windows_publisher":"Google LLC"}});
    assert!(review(publisher.clone()).refusals.is_empty());
    let base = defaults(ConfigStatus::Active);
    assert_eq!(
        StartupSettings::from_view(&base).unwrap().browser.choice,
        BrowserChoice::Disabled
    );
    let mut legacy = defaults(ConfigStatus::Active);
    legacy.effective["browser"]["expected_identity"] = json!("Google LLC");
    assert!(StartupSettings::from_view(&legacy).is_err());
    for browser in [publisher, json!({"launch_handshake_deadline_ms": 10_000})] {
        let tuple = SCHEMA
            .1
            .review_tuple(
                &[LayerValue::new(Layer::User, json!({"browser": browser}))],
                &ValidationContext::new("cerebellum", None),
            )
            .unwrap();
        let view = ConfigView::new(
            0,
            tuple.effective,
            tuple.sources,
            vec![],
            ConfigStatus::Active,
        );
        assert_eq!(
            StartupSettings::from_view(&view).unwrap().browser.choice,
            BrowserChoice::Disabled
        );
    }
}

/// The desktop Settings switch (Simple · Advanced · Expert) reads `x-ck-level`:
/// a setting inherits the nearest tagged group above it, and a child may repeat
/// its group's level or declare a more technical one, never a simpler one. A
/// tagged union or array is one setting: it carries the tag, never its branches
/// or items.
#[test]
fn every_leaf_setting_resolves_to_its_intended_level() {
    use std::collections::BTreeMap;

    fn rank(level: &str) -> u8 {
        match level {
            "simple" => 0,
            "advanced" => 1,
            "expert" => 2,
            unknown => panic!("unknown x-ck-level {unknown:?}"),
        }
    }

    fn visit(
        node: &Value,
        path: &str,
        setting: bool,
        inherited: Option<(String, u8)>,
        leaves: &mut BTreeMap<String, String>,
    ) {
        let mut current = inherited;
        if let Some(level) = node.get("x-ck-level").and_then(Value::as_str) {
            let declared = rank(level);
            if let Some((parent, parent_rank)) = &current {
                assert!(
                    !setting || declared >= *parent_rank,
                    "{path} declares x-ck-level {level:?}, simpler than its group {parent:?}"
                );
            }
            current = Some((level.to_owned(), declared));
        }
        let union_or_list = node.get("oneOf").is_some()
            || node.get("anyOf").is_some()
            || node.get("type").and_then(Value::as_str) == Some("array");
        if !union_or_list {
            if let Some(properties) = node.get("properties").and_then(Value::as_object) {
                for (key, child) in properties {
                    visit(
                        child,
                        &format!("{path}/{key}"),
                        true,
                        current.clone(),
                        leaves,
                    );
                }
                return;
            }
        }
        if setting {
            let (level, _) = current.expect("every setting has a tagged group above it");
            leaves.insert(path.to_owned(), level);
        }
    }

    let mut leaves = BTreeMap::new();
    visit(SCHEMA.1.normalized(), "", false, None, &mut leaves);
    let mut expected = BTreeMap::from([
        (
            "/health/dispatch_heartbeat_stale_ms".to_owned(),
            "expert".to_owned(),
        ),
        ("/health/queue_age_stale_ms".to_owned(), "expert".to_owned()),
        ("/computer_use/agent_cursor".to_owned(), "simple".to_owned()),
        ("/computer_use/app_use".to_owned(), "simple".to_owned()),
        ("/computer_use/app_approval".to_owned(), "simple".to_owned()),
        #[cfg(takeover_timed_approval_reviewed)]
        (TAKEOVER_APPROVAL.to_owned(), "simple".to_owned()),
        #[cfg(permission_notice_reviewed)]
        (PERMISSION_NOTICES.to_owned(), "simple".to_owned()),
        ("/browser/website_approval".to_owned(), "simple".to_owned()),
        (BROWSER_MODE.to_owned(), "simple".to_owned()),
        (
            "/user_browser/website_approval".to_owned(),
            "simple".to_owned(),
        ),
        ("/approvals/device_check".to_owned(), "simple".to_owned()),
        ("/approvals/website_access".to_owned(), "simple".to_owned()),
        ("/browser/executable_path".to_owned(), "advanced".to_owned()),
        (
            "/browser/launch_handshake_deadline_ms".to_owned(),
            "expert".to_owned(),
        ),
        (
            "/browser/termination_grace_period_ms".to_owned(),
            "expert".to_owned(),
        ),
        (
            "/browser/browser_idle_timeout_ms".to_owned(),
            "advanced".to_owned(),
        ),
        (IDLE_MINUTES.to_owned(), "advanced".to_owned()),
        (
            "/browser/browser_exit_observation_deadline_ms".to_owned(),
            "expert".to_owned(),
        ),
        (
            "/browser/navigation_settle_deadline_ms".to_owned(),
            "expert".to_owned(),
        ),
    ]);
    #[cfg(not(all(windows, windows_agent_browser_reviewed)))]
    expected.insert(
        "/browser/expected_identity".to_owned(),
        "advanced".to_owned(),
    );
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    expected.insert(
        "/browser/expected_identity/windows_publisher".to_owned(),
        "advanced".to_owned(),
    );
    assert_eq!(leaves, expected);
}

/// The cursor overlay and the permission windows exist only on macOS, so only
/// their settings carry `x-ck-platforms`. Every other setting applies on every
/// system.
#[test]
fn only_the_settings_for_macos_name_a_platform() {
    let declaration = schema_declaration();
    let schema = Schema::new(declaration.clone()).unwrap();
    assert_eq!(
        declaration["properties"]["computer_use"]["properties"]["agent_cursor"]["x-ck-platforms"],
        json!(["macos"])
    );
    assert_eq!(
        schema.normalized()["properties"]["computer_use"]["properties"]["agent_cursor"]
            ["x-ck-platforms"],
        json!(["macos"])
    );
    fn visit(node: &Value, path: &str) {
        if let Some(object) = node.as_object() {
            if matches!(path, "/computer_use/agent_cursor" | PERMISSION_NOTICES) {
                assert_eq!(
                    object.get("x-ck-platforms"),
                    Some(&json!(["macos"])),
                    "{path} must stay macOS-only"
                );
            } else {
                assert!(
                    !object.contains_key("x-ck-platforms"),
                    "{path} must apply on every system"
                );
            }
            for hint in ["x-ck-requires", "x-ck-shown-when"] {
                assert!(!object.contains_key(hint), "{path} carries no {hint}");
            }
            let hidden = matches!(
                path,
                PATH | IDENTITY
                    | "/browser/expected_identity/windows_publisher"
                    | "/health"
                    | "/health/dispatch_heartbeat_stale_ms"
                    | "/health/queue_age_stale_ms"
                    | "/browser/launch_handshake_deadline_ms"
                    | "/browser/termination_grace_period_ms"
                    | "/browser/browser_exit_observation_deadline_ms"
                    | "/browser/navigation_settle_deadline_ms"
                    | IDLE_MS
                    | DEVICE_CHECK
            );
            assert_eq!(
                object.get("x-ck-hidden"),
                hidden.then_some(&Value::Bool(true)),
                "{path}"
            );
            if let Some(properties) = object.get("properties").and_then(Value::as_object) {
                for (key, child) in properties {
                    visit(child, &format!("{path}/{key}"));
                }
            }
            for (key, child) in object {
                if key == "properties" {
                    continue;
                }
                if child.is_object() || child.is_array() {
                    visit(child, path);
                }
            }
        } else if let Some(items) = node.as_array() {
            for child in items {
                visit(child, path);
            }
        }
    }
    visit(&declaration, "");
}

/// The public module page documents every setting under its own heading, so a
/// setting added to the schema can't ship without one. A heading is the key
/// path in a code span, `### `/group/key``, inside the `## Settings` section;
/// array indexes and map keys are left out, so a key under `/a/0/b` is
/// documented as `/a/b`. Containers may have headings but don't need them.
#[test]
fn every_declared_setting_has_a_heading_in_the_module_page() {
    let page = include_str!("../../../../docs/module/cerebellum.md");
    // The page documents every platform. The publisher setting exists only in
    // Windows builds with the agent-browser review key bound, so other builds
    // report its heading as unknown. Filter exactly it, after proving it is
    // still on the page so the filter can't go stale if the page drops it.
    const WINDOWS_ONLY_KEY: &str = "/browser/expected_identity/windows_publisher";
    assert!(
        page.contains(&format!("### `{WINDOWS_ONLY_KEY}`")),
        "docs/module/cerebellum.md lost its Windows-only heading; update the filter"
    );
    let coverage = subc_config::settings_coverage(&schema_declaration(), page)
        .expect("the settings schema root is an object");
    assert!(
        coverage.missing.is_empty(),
        "docs/module/cerebellum.md has no `### `<key>`` heading for {:?}",
        coverage.missing
    );
    let unknown: Vec<String> = coverage
        .unknown
        .into_iter()
        .filter(|heading| {
            // Two settings exist only in builds with their review keys.
            heading != WINDOWS_ONLY_KEY
                && (cfg!(takeover_timed_approval_reviewed) || heading != TAKEOVER_APPROVAL)
                && (cfg!(permission_notice_reviewed) || heading != PERMISSION_NOTICES)
        })
        .collect();
    assert!(
        unknown.is_empty(),
        "docs/module/cerebellum.md has a `### `<key>`` heading for no setting: {unknown:?}"
    );
}

/// "Close an unused browser after (minutes)" is set in minutes. A settings file that
/// sets only the older milliseconds member keeps working, rounded up to whole
/// minutes; when both are set, the minutes win; with neither, it is 10 minutes.
#[test]
fn idle_timeout_is_in_minutes_and_reads_a_legacy_millisecond_value() {
    let leaf = &SCHEMA.1.normalized()["properties"]["browser"]["properties"];
    assert_eq!(leaf["browser_idle_timeout_minutes"]["default"], 10);
    assert_eq!(leaf["browser_idle_timeout_minutes"]["minimum"], 1);
    assert_eq!(leaf["browser_idle_timeout_minutes"]["maximum"], 1_440);
    assert_eq!(leaf["browser_idle_timeout_ms"]["x-ck-hidden"], true);
    for (browser, expected_ms) in [
        (json!({}), 600_000),
        (json!({"browser_idle_timeout_minutes": 3}), 180_000),
        (json!({"browser_idle_timeout_ms": 90_001}), 120_000),
        (json!({"browser_idle_timeout_ms": 600_000}), 600_000),
        (json!({"browser_idle_timeout_ms": 1}), 60_000),
        (
            json!({"browser_idle_timeout_minutes": 3, "browser_idle_timeout_ms": 90_001}),
            180_000,
        ),
    ] {
        let value = json!({ "browser": browser });
        let reply = review_text(&value.to_string(), None);
        assert!(reply.refusals.is_empty(), "{value}: {:?}", reply.refusals);
        for status in STARTUP_STATUSES {
            let view = user_browser_view(value.clone(), status);
            let config = StartupSettings::from_view(&view)
                .unwrap()
                .browser
                .timing
                .into_pathless_config();
            assert_eq!(config.browser_idle_timeout_ms, expected_ms, "{value}");
        }
    }
    for invalid in [json!(0), json!(1_441), json!(1.5)] {
        let value = json!({"browser": {"browser_idle_timeout_minutes": invalid}});
        let reply = review_text(&value.to_string(), None);
        assert_eq!(reply.refusals[0].paths, [IDLE_MINUTES], "{value}");
    }
}
