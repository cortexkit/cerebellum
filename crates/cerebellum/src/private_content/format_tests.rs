use super::*;
use cerebellum_core::format_floor::read_floors;

const NOW: u64 = 20;
const V3: &str = r#"{"version":3,"heads":{"legacy":{"desktop_app":{"at_ms":5,"agent_id":"a"}}},"runs":{},"agents":{"a":["signed_in_site"]}}"#;
pub(super) const EMPTY_V4: &str = r#"{"version":4,"heads":{},"runs":{},"sessions":[]}"#;
const HEAD: &str = r#"{"owner":"prefrontal","ref":"exact","scope_epoch":0,"retention":"head","marks":{"person_browser":{"at_ms":5,"agent_id":"a"}},"vetoes":[]}"#;

pub(super) struct Scratch(PathBuf);

impl Scratch {
    pub(super) fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../target/scratch/private-content-format-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        cerebellum_core::private_fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(super) fn marks(&self) -> PathBuf {
        self.0.join(FILE_NAME)
    }

    fn floor(&self) -> PathBuf {
        self.0
            .join(cerebellum_core::format_floor::FORMAT_FLOOR_FILE)
    }

    fn open(&self) -> Arc<PrivateContent> {
        let store = Arc::new(PrivateContent::open_at(self.marks(), NOW));
        store.set_write_deadline(crate::test_support::HANG_GUARD);
        store
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn legacy_controls_load_unchanged_and_duplicates_keep_the_last_value() {
    let controls = [
        (
            r#"{"version":1,"scopes":{"legacy":{"desktop_app":5}}}"#,
            2,
            5,
            None,
        ),
        (
            r#"{"version":2,"heads":{"legacy":{"desktop_app":6}},"runs":{"run":{"person_browser":1}}}"#,
            2,
            6,
            None,
        ),
        (V3, 3, 5, Some("a")),
        (
            r#"{"version":3,"heads":{"legacy":{"desktop_app":5,"desktop\u005fapp":{"at_ms":7,"agent_id":"b"}}},"runs":{}}"#,
            3,
            7,
            Some("b"),
        ),
        (
            r#"{"version":1,"ver\u0073ion":3,"heads":{"legacy":{"desktop_app":{"at_ms":8,"agent_id":"c"}}},"runs":{}}"#,
            3,
            8,
            Some("c"),
        ),
    ];
    for (raw, version, time, agent) in controls {
        let scratch = Scratch::new();
        fs::write(scratch.marks(), raw).unwrap();
        let store = scratch.open();
        assert_eq!(store.health(), "loaded", "{raw}");
        let state = store.state.lock().unwrap();
        assert_eq!(state.document.version, version);
        let mark = &state.document.heads["legacy"][&Source::DesktopApp];
        assert_eq!(mark.time(), time);
        assert_eq!(mark.agent(), agent);
        if time == 6 {
            assert_eq!(state.document.runs["run"][&Source::PersonBrowser].time(), 1);
        }
        if raw == V3 {
            assert_eq!(
                state.document.agents["a"],
                BTreeSet::from([Source::SignedInSite])
            );
        }
        assert_eq!(fs::read_to_string(scratch.marks()).unwrap(), raw);
        assert!(!scratch.floor().exists());
    }
    let scratch = Scratch::new();
    assert_eq!(scratch.open().health(), "loaded");
    assert!(!scratch.marks().exists());
    assert!(!scratch.floor().exists());
}

#[tokio::test]
async fn v4_retains_both_retentions_and_escaped_refs_across_canonical_writes() {
    let scratch = Scratch::new();
    // Both refs contain punctuation, Unicode, a quote and a literal backslash.
    let raw = r#"{"ver\u0073ion":4,"heads":{"legacy:\u00e9\"\\":{"desktop_app":1}},"runs":{},"sessio\u006es":[{"owner":"prefrontal","ref":"tag:\u00e9\"\\","scope_epoch":0,"retention":"run","marks":{"signed_in_site":2},"vetoes":[{"at_ms":4,"agent_id":"b"},3,{"at_ms":5,"agent_id":"a"}]},{"owner":"prefrontal-core","ref":"A","scope_epoch":1,"retention":"head","marks":{"desktop_app":1},"vetoes":[]},{"owner":"prefrontal","r\u0065f":"tag:\u00e9\"\\","scope_epoch":0,"retention":"head","marks":{"person\u005fbrowser":{"at_m\u0073":5,"agent_id":"a"}},"vetoes":[]}]}"#;
    fs::write(scratch.marks(), raw).unwrap();
    let store = scratch.open();
    assert_eq!(store.health(), "loaded");
    assert_eq!(fs::read_to_string(scratch.marks()).unwrap(), raw);
    assert!(!scratch.floor().exists());
    store
        .mark_at("unrelated", Retention::Head, Source::SignedInSite, NOW)
        .await;
    let canonical = fs::read(scratch.marks()).unwrap();
    let doc: Value = serde_json::from_slice(&canonical).unwrap();
    assert_eq!(doc["version"], 4);
    assert_eq!(doc["heads"]["unrelated"]["signed_in_site"], NOW);
    assert!(doc.get("agents").is_none());
    assert_eq!(doc["heads"]["legacy:é\"\\"]["desktop_app"], 1);
    let sessions = doc["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 3);
    assert_eq!(
        sessions[0],
        json!({
            "owner": "prefrontal", "ref": "tag:é\"\\", "scope_epoch": 0, "retention": "head",
            "marks": {"person_browser": {"at_ms": 5, "agent_id": "a"}}, "vetoes": []
        })
    );
    assert_eq!(sessions[1]["owner"], "prefrontal-core");
    assert_eq!(
        sessions[2],
        json!({
            "owner": "prefrontal", "ref": "tag:é\"\\", "scope_epoch": 0, "retention": "run",
            "marks": {"signed_in_site": 2}, "vetoes": [3, {"at_ms": 5, "agent_id": "a"}, {"at_ms": 4, "agent_id": "b"}]
        })
    );
    assert_eq!(
        read_floors(&scratch.floor()).unwrap()["private-content-marks"],
        4
    );

    store.shut_down_cleanly_at(NOW);
    let reopened = scratch.open();
    assert_eq!(reopened.health(), "loaded");
    reopened.persist(0, NOW).unwrap();
    assert_eq!(fs::read(scratch.marks()).unwrap(), canonical);
}

fn with_sessions(rows: &str) -> String {
    EMPTY_V4.replace("[]", &format!("[{rows}]"))
}

#[tokio::test]
async fn malformed_v4_is_unreadable_and_never_overwritten() {
    let document_cases = [
        (
            "4 then 3 without sessions",
            r#"{"version":4,"version":3,"heads":{},"runs":{}}"#,
        ),
        (
            "3 then 4 without sessions",
            r#"{"version":3,"version":4,"heads":{},"runs":{}}"#,
        ),
        (
            "nonlegacy then 3",
            r#"{"version":"3","version":3,"heads":{},"runs":{}}"#,
        ),
        (
            "escaped 4 then 3",
            r#"{"ver\u0073ion":4,"version":3,"heads":{},"runs":{}}"#,
        ),
        (
            "duplicate version 4",
            r#"{"version":4,"version":4,"heads":{},"runs":{},"sessions":[]}"#,
        ),
        (
            "duplicate top-level member",
            r#"{"version":4,"heads":{},"h\u0065ads":{},"runs":{},"sessions":[]}"#,
        ),
        (
            "unknown top-level member",
            r#"{"version":4,"heads":{},"runs":{},"sessions":[],"later":true}"#,
        ),
        ("missing sessions", r#"{"version":4,"heads":{},"runs":{}}"#),
        ("missing runs", r#"{"version":4,"heads":{},"sessions":[]}"#),
        ("missing heads", r#"{"version":4,"runs":{},"sessions":[]}"#),
        ("missing version", r#"{"heads":{},"runs":{},"sessions":[]}"#),
        (
            "malformed version",
            r#"{"version":4.0,"heads":{},"runs":{},"sessions":[]}"#,
        ),
        (
            "newer version",
            r#"{"version":5,"heads":{},"runs":{},"sessions":[]}"#,
        ),
        (
            "sessions in v1",
            r#"{"version":1,"scopes":{},"sessions":[]}"#,
        ),
        (
            "sessions in v2",
            r#"{"version":2,"heads":{},"runs":{},"sessions":[]}"#,
        ),
        (
            "escaped sessions in v3",
            r#"{"version":3,"heads":{},"runs":{},"sessio\u006es":[]}"#,
        ),
        ("positional document", r#"[4,{},{},[]]"#),
        (
            "sessions object",
            r#"{"version":4,"heads":{},"runs":{},"sessions":{}}"#,
        ),
        (
            "escaped duplicate head ref",
            r#"{"version":4,"heads":{"r":{"desktop_app":1},"\u0072":{"desktop_app":2}},"runs":{},"sessions":[]}"#,
        ),
        (
            "duplicate run ref",
            r#"{"version":4,"heads":{},"runs":{"r":{"desktop_app":1},"r":{"desktop_app":2}},"sessions":[]}"#,
        ),
        (
            "escaped duplicate legacy source",
            r#"{"version":4,"heads":{},"runs":{"r":{"desktop_app":1,"desktop\u005fapp":2}},"sessions":[]}"#,
        ),
        (
            "escaped duplicate mark field",
            r#"{"version":4,"heads":{"r":{"desktop_app":{"at_ms":1,"at_m\u0073":2,"agent_id":"a"}}},"runs":{},"sessions":[]}"#,
        ),
        (
            "empty legacy ref",
            r#"{"version":4,"heads":{"":{"desktop_app":1}},"runs":{},"sessions":[]}"#,
        ),
        (
            "escaped duplicate imported source",
            r#"{"version":4,"heads":{},"runs":{},"sessions":[],"agents":{"a":["desktop_app","desktop\u005fapp"]}}"#,
        ),
        (
            "escaped duplicate importing agent",
            r#"{"version":4,"heads":{},"runs":{},"sessions":[],"agents":{"a":[],"\u0061":[]}}"#,
        ),
        (
            "unknown imported source",
            r#"{"version":4,"heads":{},"runs":{},"sessions":[],"agents":{"a":["later"]}}"#,
        ),
        (
            "empty importing agent",
            r#"{"version":4,"heads":{},"runs":{},"sessions":[],"agents":{"":[]}}"#,
        ),
    ];
    let record_cases = [
        (
            "duplicate exact tuple",
            with_sessions(&format!("{HEAD},{HEAD}")),
        ),
        (
            "positional exact row",
            with_sessions(r#"["prefrontal","exact",0,"head",{},[1]]"#),
        ),
        (
            "empty exact scope ref",
            with_sessions(&HEAD.replace(r#""exact""#, r#""""#)),
        ),
        (
            "empty exact owner",
            with_sessions(&HEAD.replace(r#""prefrontal""#, r#""""#)),
        ),
        ("negative epoch", with_sessions(&HEAD.replace(":0", ":-1"))),
        (
            "overflowed epoch",
            with_sessions(&HEAD.replace(":0", ":18446744073709551616")),
        ),
        (
            "wrong retention",
            with_sessions(&HEAD.replace(r#""head""#, r#""worker""#)),
        ),
        (
            "missing vetoes",
            with_sessions(&HEAD.replace(r#","vetoes":[]"#, "")),
        ),
        (
            "missing marks",
            with_sessions(
                r#"{"owner":"p","ref":"r","scope_epoch":1,"retention":"head","vetoes":[1]}"#,
            ),
        ),
        (
            "unknown record member",
            with_sessions(&HEAD.replace(r#""vetoes":[]"#, r#""vetoes":[],"later":true"#)),
        ),
        (
            "escaped duplicate record field",
            with_sessions(&HEAD.replace(r#""ref":"exact""#, r#""ref":"exact","r\u0065f":"exact""#)),
        ),
        (
            "unknown source",
            with_sessions(&HEAD.replace("person_browser", "later")),
        ),
        (
            "veto source inside marks",
            with_sessions(&HEAD.replace("person_browser", "unattributed")),
        ),
        (
            "escaped duplicate exact source",
            with_sessions(&HEAD.replace(
                r#""person_browser":{"at_ms":5,"agent_id":"a"}"#,
                r#""person_browser":1,"person\u005fbrowser":2"#,
            )),
        ),
        (
            "empty marks and vetoes",
            with_sessions(
                r#"{"owner":"p","ref":"r","scope_epoch":1,"retention":"head","marks":{},"vetoes":[]}"#,
            ),
        ),
        (
            "unknown mark field",
            with_sessions(&HEAD.replace(r#""at_ms":5"#, r#""at_ms":5,"later":5"#)),
        ),
        (
            "missing mark field",
            with_sessions(&HEAD.replace(r#","agent_id":"a""#, "")),
        ),
        (
            "empty attributed agent",
            with_sessions(&HEAD.replace(r#""a""#, r#""""#)),
        ),
        (
            "positional mark",
            with_sessions(&HEAD.replace(r#"{"at_ms":5,"agent_id":"a"}"#, r#"[5,"a"]"#)),
        ),
        (
            "duplicate legacy veto",
            with_sessions(&HEAD.replace("[]", "[1,2]")),
        ),
        (
            "escaped duplicate known veto",
            with_sessions(&HEAD.replace(
                "[]",
                r#"[{"at_ms":1,"agent_id":"a"},{"at_ms":2,"agent_id":"\u0061"}]"#,
            )),
        ),
    ];
    for (case, raw) in document_cases
        .into_iter()
        .chain(record_cases.iter().map(|(case, raw)| (*case, raw.as_str())))
    {
        let scratch = Scratch::new();
        fs::write(scratch.marks(), raw).unwrap();
        let store = scratch.open();
        assert_eq!(store.health(), "unreadable", "{case}: {raw}");
        assert!(
            !store
                .import_agent("unrelated", &BTreeSet::from([Source::DesktopApp]))
                .await,
            "{case}"
        );
        assert_eq!(
            store.answer(&["unrelated"], NOW)["sources"],
            json!(SOURCES),
            "{case}"
        );
        assert_eq!(fs::read_to_string(scratch.marks()).unwrap(), raw, "{case}");
        assert!(!scratch.floor().exists(), "{case}");
    }
}

#[tokio::test]
async fn floor_above_ceiling_refuses_a_write_to_missing_and_legacy_marks() {
    let floor = br#"{"version":1,"floors":{"private-content-marks":5}}"#;
    for seed in [None, Some(V3)] {
        let scratch = Scratch::new();
        fs::write(scratch.floor(), floor).unwrap();
        if let Some(raw) = seed {
            fs::write(scratch.marks(), raw).unwrap();
        }
        let store = scratch.open();
        assert_eq!(store.health(), "loaded");
        assert_eq!(fs::read(scratch.floor()).unwrap(), floor);
        assert!(
            !store
                .import_agent("a", &BTreeSet::from([Source::DesktopApp]))
                .await
        );
        assert_eq!(store.health(), "unreadable");
        assert_eq!(store.answer(&["unrelated"], NOW)["sources"], json!(SOURCES));
        assert_eq!(fs::read(scratch.floor()).unwrap(), floor);
        if let Some(raw) = seed {
            assert_eq!(fs::read_to_string(scratch.marks()).unwrap(), raw);
        } else {
            assert!(!scratch.marks().exists());
        }
    }
}

#[tokio::test]
async fn unsupported_floor_file_version_is_a_separate_write_refusal() {
    let scratch = Scratch::new();
    let floor = br#"{"version":2,"floors":{"private-content-marks":3}}"#;
    fs::write(scratch.marks(), V3).unwrap();
    fs::write(scratch.floor(), floor).unwrap();
    let store = scratch.open();
    assert_eq!(store.health(), "loaded");
    assert!(
        !store
            .import_agent("a", &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    assert_eq!(store.health(), "unreadable");
    assert_eq!(fs::read(scratch.floor()).unwrap(), floor);
    assert_eq!(fs::read_to_string(scratch.marks()).unwrap(), V3);
}

#[tokio::test]
async fn a_v4_document_or_physical_floor_keeps_imports_at_v4() {
    let floor = br#"{"version":1,"floors":{"private-content-marks":4}}"#;
    for (seed, physical_floor) in [(None, true), (Some(V3), true), (Some(EMPTY_V4), false)] {
        let scratch = Scratch::new();
        if physical_floor {
            fs::write(scratch.floor(), floor).unwrap();
        }
        if let Some(raw) = seed {
            fs::write(scratch.marks(), raw).unwrap();
        }
        let store = scratch.open();
        assert_eq!(store.health(), "loaded");
        assert!(
            store
                .import_agent("b", &BTreeSet::from([Source::DesktopApp]))
                .await
        );
        let doc: Value = serde_json::from_slice(&fs::read(scratch.marks()).unwrap()).unwrap();
        assert_eq!(doc["version"], 4);
        assert_eq!(doc["sessions"], json!([]));
        assert_eq!(doc["agents"]["b"], json!(["desktop_app"]));
        if seed == Some(V3) {
            assert_eq!(
                doc["heads"]["legacy"]["desktop_app"],
                json!({"at_ms":5,"agent_id":"a"})
            );
        }
        if physical_floor {
            assert_eq!(fs::read(scratch.floor()).unwrap(), floor);
        } else {
            assert_eq!(
                read_floors(&scratch.floor()).unwrap()["private-content-marks"],
                4
            );
        }
    }
}

#[tokio::test]
async fn a_failed_floor_raise_leaves_the_existing_v4_marks_untouched() {
    let scratch = Scratch::new();
    let raw = with_sessions(HEAD);
    fs::write(scratch.marks(), &raw).unwrap();
    // Let the floor read find no prior floor, then block the raise itself.
    fs::create_dir(scratch.0.join(".format-floor.json.lock")).unwrap();
    let store = scratch.open();
    assert_eq!(store.health(), "loaded");
    assert!(
        !store
            .import_agent("a", &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    assert_eq!(store.health(), "unreadable");
    assert!(!scratch.floor().exists());
    assert_eq!(fs::read_to_string(scratch.marks()).unwrap(), raw);
}
