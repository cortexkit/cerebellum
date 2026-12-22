use super::*;
use cerebellum_core::format_floor::read_floors;

// Set on the blocking writer thread by the snapshot hook, consumed on that
// same thread just before replacement. Never intercept a marker or another store.
type Interrupt = (PathBuf, std::sync::mpsc::Sender<()>);
thread_local! {
    static INTERRUPT: std::cell::Cell<Option<Interrupt>> = const { std::cell::Cell::new(None) };
}

pub(super) fn rename_target<'a>(temporary: &Path, path: &'a Path) -> &'a Path {
    let Some((expected, reached)) = INTERRUPT.take() else {
        return path;
    };
    assert_eq!(path, expected);
    let floor = path.with_file_name("format-floor.json");
    let incoming: Value = serde_json::from_slice(&fs::read(temporary).unwrap()).unwrap();
    assert_eq!(incoming["version"], 4);
    assert_eq!(incoming["sessions"][0]["ref"], "new-head");
    assert_eq!(read_floors(&floor).unwrap()[PRIVATE_CONTENT_FORMAT.name], 4);
    reached.send(()).unwrap();
    // Renaming a file onto its directory fails on all three platforms. Leave
    // the temp file for write_atomically's normal error cleanup.
    path.parent().unwrap()
}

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
async fn imports_alone_keep_empty_and_v2_stores_at_v3_until_an_exact_write() {
    let v2 = r#"{"version":2,"heads":{"legacy":{"desktop_app":5}},"runs":{}}"#;
    for seed in [None, Some(v2)] {
        let scratch = Scratch::new();
        if let Some(raw) = seed {
            fs::write(scratch.marks(), raw).unwrap();
        }
        let store = scratch.open();
        assert!(
            store
                .import_agent("a", &[Source::SignedInSite].into())
                .await
        );
        let mut expected = json!({
            "version":3,"heads":{},"runs":{},"agents":{"a":["signed_in_site"]}
        });
        if seed.is_some() {
            expected["heads"] = json!({"legacy":{"desktop_app":5}});
        }
        let saved =
            || serde_json::from_slice::<Value>(&fs::read(scratch.marks()).unwrap()).unwrap();
        let floor = || read_floors(&scratch.floor()).unwrap()[PRIVATE_CONTENT_FORMAT.name];
        assert_eq!(saved(), expected);
        assert_eq!(floor(), 3);

        let mut stamp = crate::private_content_marks_tests::head_stamp("first-exact", "a");
        stamp.scope_epoch = 0;
        store
            .mark_exact_at(&stamp, Retention::Head, Source::DesktopApp, NOW)
            .await;
        expected["version"] = json!(4);
        expected["sessions"] = json!([{
            "owner":"prefrontal","ref":"first-exact","scope_epoch":0,"retention":"head",
            "marks":{"desktop_app":{"at_ms":NOW,"agent_id":"a"}},"vetoes":[]
        }]);
        assert_eq!(saved(), expected);
        assert_eq!(floor(), 4);
    }
}

#[test]
fn lower_version_serializer_projects_typed_marks_without_inventing_categories() {
    use super::format::SessionMarks;

    let key = |scope_ref: &str, scope_epoch| SessionKey {
        owner: "prefrontal".into(),
        scope_ref: scope_ref.into(),
        scope_epoch,
    };
    let mut document = Document::empty();
    document.sessions.runs.insert(
        key("opaque:/✦", 0),
        SessionMarks {
            marks: [(Source::DesktopApp, Mark::Legacy(NOW))].into(),
            ..SessionMarks::default()
        },
    );
    let mut expected = json!({
        "version":2,"heads":{},"runs":{"opaque:/✦":{"desktop_app":NOW}}
    });
    let bytes = format::write_document(&document).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);

    // The test chooses the legacy version directly. Production selection
    // promotes any snapshot containing these exact rows before serializing it.
    document.version = 3;
    document.sessions.heads.insert(
        key("parent", 7),
        SessionMarks {
            vetoes: [(Some("a".into()), Mark::new(NOW, Some("a")))].into(),
            ..SessionMarks::default()
        },
    );
    document.sessions.heads.insert(
        key("known", 1),
        SessionMarks {
            marks: [(Source::PersonBrowser, Mark::new(NOW, Some("a")))].into(),
            ..SessionMarks::default()
        },
    );
    expected["version"] = json!(3);
    expected["heads"] = json!({
        "known":{"person_browser":{"at_ms":NOW,"agent_id":"a"}},
        "parent":{"unattributed":{"at_ms":NOW,"agent_id":"a"}}
    });
    let bytes = format::write_document(&document).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);

    document
        .sessions
        .heads
        .get_mut(&key("parent", 7))
        .unwrap()
        .vetoes
        .insert(Some("b".into()), Mark::new(NOW + 1, Some("b")));
    expected["heads"]["parent"]["unattributed"] = json!(NOW + 1);
    let bytes = format::write_document(&document).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);

    let scratch = Scratch::new();
    fs::write(scratch.marks(), bytes).unwrap();
    let reopened = scratch.open();
    assert_eq!(reopened.health(), "loaded");
    assert_eq!(
        reopened.export_agent_at("c", NOW + RETENTION_MS),
        [Source::Unattributed].into()
    );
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

#[tokio::test]
async fn a_failed_floor_raise_blocks_the_first_v4_replacement_of_a_legacy_file() {
    let scratch = Scratch::new();
    let floor = br#"{"version":1,"floors":{"private-content-marks":3}}"#;
    fs::write(scratch.marks(), V3).unwrap();
    fs::write(scratch.floor(), floor).unwrap();
    let store = scratch.open();
    assert_eq!(store.health(), "loaded");
    assert!(
        store
            .import_agent("b", &[Source::SignedInSite].into())
            .await
    );
    let before = fs::read(scratch.marks()).unwrap();
    // The writer has already checked floor 3. Only a raise needs the lock.
    let lock = scratch.0.join(".format-floor.json.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    let stamp = crate::private_content_marks_tests::head_stamp("first-exact", "a");
    store
        .mark_exact_at(&stamp, Retention::Head, Source::DesktopApp, NOW)
        .await;
    assert_eq!(store.health(), "unreadable");
    assert_eq!(store.answer(&["unrelated"], NOW)["sources"], json!(SOURCES));
    assert_eq!(fs::read(scratch.floor()).unwrap(), floor);
    assert_eq!(fs::read(scratch.marks()).unwrap(), before);
    let state = store.state.lock().unwrap();
    assert_eq!(state.document.version, 3);
    assert_eq!(state.persisted.version, 3);
}

/// Return the real files as they stood at shutdown, before exercising repair.
async fn first_exact_save(legacy: bool, interrupt: bool) -> Value {
    let scratch = Scratch::new();
    if legacy {
        fs::write(scratch.marks(), V3).unwrap();
        fs::write(
            scratch.floor(),
            br#"{"version":1,"floors":{"private-content-marks":3}}"#,
        )
        .unwrap();
    }
    let store = scratch.open();
    let (reached, observed) = std::sync::mpsc::channel();
    if interrupt {
        let target = scratch.marks();
        *store.after_write_snapshot.lock().unwrap() = Some(Arc::new(move || {
            INTERRUPT.set(Some((target.clone(), reached.clone())));
        }));
    }
    let stamp = crate::private_content_marks_tests::head_stamp("new-head", "b");
    store
        .mark_exact_at(&stamp, Retention::Head, Source::DesktopApp, NOW)
        .await;
    let marker = scratch.0.join(MARKER_NAME);
    if interrupt {
        observed
            .try_recv()
            .expect("attempted replacement after raising the floor");
        assert_eq!(store.health(), "unreadable");
        assert_eq!(store.answer(&["unrelated"], NOW)["sources"], json!(SOURCES));
        if legacy {
            assert_eq!(fs::read(scratch.marks()).unwrap(), V3.as_bytes());
        } else {
            assert!(!scratch.marks().try_exists().unwrap());
        }
    } else {
        assert_eq!(store.health(), "loaded");
        let saved: Value = serde_json::from_slice(&fs::read(scratch.marks()).unwrap()).unwrap();
        assert_eq!(saved["version"], 4);
        assert_eq!(saved["sessions"][0]["ref"], "new-head");
        assert_eq!(
            saved["sessions"][0]["marks"]["desktop_app"]["agent_id"],
            "b"
        );
    }
    store.shut_down_cleanly_at(NOW);
    drop(store);
    assert_eq!(marker.try_exists().unwrap(), interrupt);
    assert_eq!(
        read_floors(&scratch.floor()).unwrap()[PRIVATE_CONTENT_FORMAT.name],
        4
    );
    for entry in fs::read_dir(&scratch.0).unwrap() {
        assert_ne!(
            entry.unwrap().path().extension(),
            Some(std::ffi::OsStr::new("tmp"))
        );
    }
    let saved_floor = fs::read(scratch.floor()).unwrap();
    let snapshot = json!({
        "marks": scratch.marks().try_exists().unwrap().then(|| fs::read(scratch.marks()).unwrap()),
        "floor": saved_floor,
        "marker": interrupt.then(|| fs::read(marker).unwrap()),
    });
    if interrupt {
        let restarted = scratch.open();
        assert_eq!(
            restarted.state.lock().unwrap().inherited_until_ms,
            NOW + RETENTION_MS
        );
        assert_eq!(
            restarted.answer(&["unrelated"], NOW)["sources"],
            json!(SOURCES)
        );
        assert!(
            restarted
                .import_agent("c", &[Source::PersonBrowser].into())
                .await
        );
        let repaired: Value = serde_json::from_slice(&fs::read(scratch.marks()).unwrap()).unwrap();
        assert_eq!(repaired["version"], 4);
        assert_eq!(repaired["sessions"], json!([]));
        assert_eq!(repaired["agents"]["c"], json!(["person_browser"]));
        let expected = if legacy {
            serde_json::from_str::<Value>(V3).unwrap()["heads"].clone()
        } else {
            json!({})
        };
        assert_eq!(repaired["heads"], expected);
        assert_eq!(fs::read(scratch.floor()).unwrap(), saved_floor);
        assert_eq!(
            restarted.answer(&["unrelated"], NOW + RETENTION_MS - 1)["sources"],
            json!(SOURCES)
        );
        assert_eq!(
            restarted.answer(&["unrelated"], NOW + RETENTION_MS)["sources"],
            json!([])
        );
    }
    snapshot
}

#[tokio::test]
async fn failed_first_exact_rename_keeps_the_raised_floor_and_recovers_on_import() {
    for legacy in [true, false] {
        first_exact_save(legacy, true).await;
    }
}

#[tokio::test]
#[ignore = "export synthetic first-save bytes for both earlier readers"]
async fn export_first_save_handoff() {
    let cases = json!({
        "committed": first_exact_save(false, false).await,
        "upgraded": first_exact_save(true, false).await,
        "interrupted": first_exact_save(true, true).await,
        "missing": first_exact_save(false, true).await,
    });
    let path = std::env::var_os("CK_MARKS_WRITER_OUTPUT").expect("set a new output file path");
    let out = fs::File::create_new(path).unwrap();
    serde_json::to_writer(out, &cases).unwrap();
}
