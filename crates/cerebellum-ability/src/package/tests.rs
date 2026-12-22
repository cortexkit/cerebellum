use std::{
    env, fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use serde_json::{json, Value};

use super::{
    load_bytes, load_dir, parse_builtin, Package, PackageError, PackageReason::*,
    MAX_MANIFEST_BYTES,
};

mod app_command_vectors;
mod review;
mod schema;

const MODULE: &[u8] = b"\x00opaque\xff";
const MANIFEST: &str = r#"{
    "title":"Sample",
    "name":"@acme/ability-sample",
    "format":"ck-ability/1",
    "version":"1.0.0",
    "operations":[{"name":"sample.read","title":"Read","summary":"Reads the sample.","acts":false,
        "input":{"type":"object","properties":{},"required":[],"additionalProperties":false},
        "output":{"type":"object","properties":{},"required":[],"additionalProperties":false}}],
    "reach":{
        "apps":[{"title":"Z","linux":{"desktop_id":"z.desktop"}},{"title":"A","windows":{"publisher":"Acme","exe":"a.exe"}}],
        "sites":["https://localhost","https://example.com:8443"],
        "stores":["cap/mail.read@1","cap/calendar.read@1"]
    },
    "platforms":["linux","windows"]
}"#;

fn manifest() -> Value {
    serde_json::from_str(MANIFEST).unwrap()
}

fn parse(value: &Value) -> Result<Package, PackageError> {
    parse_builtin(&serde_json::to_vec(value).unwrap())
}

fn refused(result: Result<Package, PackageError>, field: &str, reason: super::PackageReason) {
    let error = result.unwrap_err();
    assert_eq!(error.code(), "package_invalid");
    assert_eq!((error.field.as_str(), error.reason), (field, reason));
}

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = env::temp_dir().join(format!("ck-package-{}-{id}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create test directory: {error}"),
            }
        }
    }

    fn package(&self, name: &str, manifest: &[u8], module: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("ability.json"), manifest).unwrap();
        fs::write(path.join("module.wasm"), module).unwrap();
        path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn canonical_digests_pin_manifest_reach_and_opaque_module_bytes() {
    let temp = TestDir::new();
    let dir = temp.package("@acme/ability-sample", MANIFEST.as_bytes(), MODULE);
    let dir_package = load_dir(&dir).unwrap();
    let builtin = parse_builtin(MANIFEST.as_bytes()).unwrap();
    fs::write(dir.join("module.wasm"), b"replacement").unwrap();
    assert_eq!(dir_package.module_bytes(), Some(MODULE));
    assert_eq!(builtin.module_bytes(), None);
    assert_eq!(builtin.manifest(), dir_package.manifest());
    assert_eq!(
        dir_package.package_digest(),
        "sha256:eb00bc4a300fa957fbdcdb172b51c3116f57d5bd1227956f918959a1dad96cdc"
    );
    assert_eq!(
        builtin.package_digest(),
        "sha256:4703f160198de39fcd33ebc8c0ed5108a54f04d247ecccd23e13a2f22687c4f9"
    );
    assert_eq!(
        builtin.reach_digest(),
        "sha256:b00b1605453242475e0fc755b5d8a24fcfb7955253e82f7c6a3ac1018c76d76b"
    );
    assert_eq!(builtin.reach_digest(), dir_package.reach_digest());

    let swapped = MANIFEST.replace(
        "\"title\":\"Sample\",\n    \"name\":\"@acme/ability-sample\",",
        "\"name\":\"@acme/ability-sample\",\n    \"title\":\"Sample\",",
    );
    assert_ne!(swapped, MANIFEST);
    let keys_reordered = parse_builtin(swapped.as_bytes()).unwrap();
    assert_eq!(keys_reordered.package_digest(), builtin.package_digest());
    assert_eq!(keys_reordered.reach_digest(), builtin.reach_digest());
    let mut reordered = manifest();
    for key in ["apps", "sites", "stores"] {
        reordered["reach"][key].as_array_mut().unwrap().reverse();
    }
    let lists_reordered = parse(&reordered).unwrap();
    assert_ne!(lists_reordered.package_digest(), builtin.package_digest());
    assert_eq!(lists_reordered.reach_digest(), builtin.reach_digest());
}

#[test]
fn directory_checks_run_before_manifest_scan_and_members() {
    let temp = TestDir::new();
    let dir = temp.package("@acme/ability-sample", br#"{"x":1,"x":2}"#, MODULE);
    fs::remove_file(dir.join("module.wasm")).unwrap();
    refused(load_dir(&dir), "", EntryMissing);
    fs::create_dir(dir.join("module.wasm")).unwrap();
    refused(load_dir(&dir), "", EntryLink);
    fs::remove_dir(dir.join("module.wasm")).unwrap();
    fs::write(dir.join("module.wasm"), MODULE).unwrap();
    fs::write(dir.join("extra"), []).unwrap();
    refused(load_dir(&dir), "", EntryExtra);
    fs::remove_file(dir.join("extra")).unwrap();
    refused(load_dir(&dir), "/x", DuplicateMember);
    fs::write(dir.join("ability.json"), b"not JSON").unwrap();
    refused(load_dir(&dir), "", ManifestNotJson);
}

#[cfg(unix)]
#[test]
fn both_entries_reject_symlinks_to_regular_files() {
    let temp = TestDir::new();
    let dir = temp.package("@acme/ability-sample", MANIFEST.as_bytes(), MODULE);
    for file in ["module.wasm", "ability.json"] {
        let entry = dir.join(file);
        let target = temp.0.join(file);
        fs::rename(&entry, &target).unwrap();
        std::os::unix::fs::symlink(&target, &entry).unwrap();
        refused(load_dir(&dir), "", EntryLink);
        fs::remove_file(&entry).unwrap();
        fs::rename(&target, &entry).unwrap();
    }
}

#[test]
fn directory_and_manifest_size_limits_are_inclusive() {
    let temp = TestDir::new();
    let mut manifest = MANIFEST.as_bytes().to_vec();
    manifest.resize(MAX_MANIFEST_BYTES as usize, b' ');
    let dir = temp.package("@acme/ability-sample", &manifest, &[]);
    let module = fs::OpenOptions::new()
        .write(true)
        .open(dir.join("module.wasm"))
        .unwrap();
    let max_module = 10 * 1024 * 1024 - manifest.len() as u64;
    module.set_len(max_module).unwrap();
    assert_eq!(
        load_dir(&dir).unwrap().module_bytes().unwrap().len() as u64,
        max_module
    );
    module.set_len(max_module + 1).unwrap();
    refused(load_dir(&dir), "", TooLarge);
    module.set_len(0).unwrap();
    manifest.push(b' ');
    fs::write(dir.join("ability.json"), manifest).unwrap();
    refused(load_dir(&dir), "", TooLarge);
}

#[test]
fn directory_matches_both_name_components_and_refuses_every_reserved_name() {
    let temp = TestDir::new();
    for path in ["@other/ability-sample", "@acme/ability-other"] {
        let dir = temp.package(path, MANIFEST.as_bytes(), MODULE);
        refused(load_dir(&dir), "/name", NameMismatch);
    }
    for leaf in ["calendar", "reminders", "contacts", "messages", "mail"] {
        let name = format!("@cortexkit/ability-{leaf}");
        let manifest = MANIFEST.replace("@acme/ability-sample", &name);
        let dir = temp.package(&name, manifest.as_bytes(), MODULE);
        assert!(parse_builtin(manifest.as_bytes()).is_ok());
        refused(load_dir(&dir), "/name", BuiltinName);
    }
}

#[test]
fn byte_scan_decodes_duplicate_keys_and_preserves_number_spelling() {
    let duplicate = br#"{"unknown":[{"a~/":0,"\u0061\u007e\/":1}]}"#;
    for package in [
        parse_builtin(duplicate),
        load_bytes(duplicate, MODULE.into()),
    ] {
        refused(package, "/unknown/0/a~0~1", DuplicateMember);
    }
    for token in ["1.0", "1e0", "1E+0", "-0"] {
        let bytes = format!(r#"{{"unknown":[{token}]}}"#);
        refused(
            parse_builtin(bytes.as_bytes()),
            "/unknown/0",
            NumberNotInteger,
        );
    }
    for token in [
        "9007199254740992",
        "-9007199254740992",
        "999999999999999999999999999999999",
    ] {
        let bytes = format!(r#"{{"unknown":[{token}]}}"#);
        refused(
            parse_builtin(bytes.as_bytes()),
            "/unknown/0",
            NumberOutOfRange,
        );
    }
    let allowed = MANIFEST.replace(
        r#""input":{"type":"object","properties":{}"#,
        r#""input":{"type":"object","properties":{"n":{"type":"integer","minimum":-9007199254740991,"maximum":9007199254740991,"title":"\"1.0\""}}"#,
    );
    assert_ne!(allowed, MANIFEST);
    assert!(parse_builtin(allowed.as_bytes()).is_ok());
}

#[test]
fn malformed_json_is_a_root_refusal() {
    for malformed in [
        &b""[..],
        br#"{"x": [1,]}"#,
        br#"{"x": {"y":null,}}"#,
        br#"{"x":1} []"#,
        br#"[01]"#,
        br#"[1.]"#,
        br#"[1e+]"#,
        br#"["\ud800"]"#,
        b"[\"\xff\"]",
    ] {
        refused(parse_builtin(malformed), "", ManifestNotJson);
    }
}

#[test]
fn manifest_names_and_versions_have_distinct_grammars() {
    let mut value = manifest();
    for name in [
        "@acme/ability-",
        "@acme/sample",
        "@Acme/ability-sample",
        "@acme/ability--sample",
        "@acme/ability-sample/extra",
    ] {
        value["name"] = json!(name);
        refused(parse(&value), "/name", PatternMismatch);
    }
    value["name"] = json!(format!("@{}/ability-{}", "a".repeat(64), "b".repeat(56)));
    parse(&value).unwrap();
    for version in [
        "1.0.0-rc.1",
        "12.0.12-0.a-1",
        "1.0.0-01x",
        "18446744073709551616.0.0",
    ] {
        value["version"] = json!(version);
        parse(&value).unwrap();
    }
    for version in [
        "1.0.0+1",
        "1.0.0-alpha+1",
        "01.0.0",
        "1.0.0-01",
        "1.0.0-",
        "1.0.0-alpha..1",
        "1.0",
        "1.0.0-α",
    ] {
        value["version"] = json!(version);
        refused(parse(&value), "/version", VersionInvalid);
    }
}

#[test]
fn members_and_operation_shape_report_exact_pointers() {
    let mut value = manifest();
    value["operations"][0]["extra~/name"] = json!(1);
    refused(parse(&value), "/operations/0/extra~0~1name", MemberUnknown);
    let mut value = manifest();
    value["reach"].as_object_mut().unwrap().remove("sites");
    refused(parse(&value), "/reach", MemberMissing);
    let mut value = manifest();
    value["format"] = json!("ck-ability/2");
    refused(parse(&value), "/format", ValueUnknown);
    value["format"] = json!("ck-ability/1");
    value["operations"][0]["acts"] = json!("false");
    refused(parse(&value), "/operations/0/acts", WrongType);
    value["operations"][0]["acts"] = json!(false);
    for schema in [
        json!({"type":"array"}),
        json!({"anyOf":[]}),
        json!({"type":"object","anyOf":[]}),
        json!(false),
    ] {
        value["operations"][0]["output"] = schema;
        refused(parse(&value), "/operations/0/output", SchemaType);
    }
    let mut value = manifest();
    let operations = value["operations"].as_array_mut().unwrap();
    operations.push(operations[0].clone());
    refused(parse(&value), "/operations/1/name", NotUnique);
    for name in [
        "",
        "sample.bad.tail",
        "sample.1read",
        "Sample.read",
        "sample.foo-bar",
    ] {
        value["operations"][0]["name"] = json!(name);
        refused(parse(&value), "/operations/0/name", PatternMismatch);
    }
    value["operations"][0]["name"] = json!("a".repeat(49));
    refused(parse(&value), "/operations/0/name", LengthOutOfRange);
    value["operations"][0]["name"] = json!("a".repeat(48));
    parse(&value).unwrap();
    let template = value["operations"][0].clone();
    for count in [0, 64, 65] {
        value["operations"] = Value::Array(
            (0..count)
                .map(|i| {
                    let mut item = template.clone();
                    item["name"] = json!(format!("sample_{i}"));
                    item
                })
                .collect(),
        );
        if count == 64 {
            parse(&value).unwrap();
        } else {
            refused(parse(&value), "/operations", CountOutOfRange);
        }
    }
}

#[test]
fn a_title_that_looks_empty_or_padded_is_refused() {
    for (pointer, title) in ["/title", "/operations/0/title", "/reach/apps/0/title"]
        .into_iter()
        .flat_map(|pointer| {
            [
                " ",
                "\u{a0}",
                "\u{3164}",
                "\u{2800} \u{fe0f}",
                " Sample",
                "Sample\u{3000}",
            ]
            .map(|title| (pointer, title))
        })
    {
        let mut value = manifest();
        *value.pointer_mut(pointer).unwrap() = json!(title);
        refused(parse(&value), pointer, TextControl);
    }
    let mut value = manifest();
    value["title"] = json!("");
    refused(parse(&value), "/title", LengthOutOfRange);
    // Invisible characters inside a visible title stay allowed.
    for title in ["\u{26a0}\u{fe0f} Alerts", "Two\u{a0}words", "\u{fe0f}A"] {
        value["title"] = json!(title);
        parse(&value).unwrap();
    }
}

#[test]
fn text_rejects_cc_and_cf_and_counts_the_right_units() {
    let mut value = manifest();
    for c in [
        '\u{001f}',
        '\u{0085}',
        '\u{202e}',
        '\u{0891}',
        '\u{1343f}',
        '\u{e007f}',
    ] {
        value["title"] = json!(format!("Sample{c}"));
        refused(parse(&value), "/title", TextControl);
    }
    value["title"] = json!("🪁".repeat(80));
    value["operations"][0]["summary"] = json!("🪁".repeat(400));
    parse(&value).unwrap();
    value["title"] = json!("🪁".repeat(81));
    refused(parse(&value), "/title", LengthOutOfRange);
    value["title"] = json!("Sample");
    value["operations"][0]["summary"] = json!("🪁".repeat(401));
    refused(parse(&value), "/operations/0/summary", LengthOutOfRange);
    value["operations"][0]["summary"] = json!("Reads the sample.");
    value["reach"]["apps"][0]["linux"]["desktop_id"] = json!(format!("{}abc", "🪁".repeat(63)));
    parse(&value).unwrap();
    value["reach"]["apps"][0]["linux"]["desktop_id"] = json!("🪁".repeat(64));
    refused(
        parse(&value),
        "/reach/apps/0/linux/desktop_id",
        LengthOutOfRange,
    );
}

#[test]
fn reach_requires_a_system_identity_and_unique_entries() {
    let mut value = manifest();
    value["reach"] = json!({"apps":[],"sites":[],"stores":[]});
    refused(parse(&value), "/reach", ReachEmpty);
    value["reach"]["apps"] = json!([{"title":"A"}]);
    refused(parse(&value), "/reach/apps/0", MemberMissing);
    value["reach"]["apps"][0]["macos"] = json!({"bundle_id":"com.acme.app"});
    parse(&value).unwrap();
    value["reach"]["apps"][0]["windows"] = json!({"publisher":"Acme"});
    refused(parse(&value), "/reach/apps/0/windows", MemberMissing);
    value["reach"]["apps"][0]["windows"]["exe"] = json!("acme.exe");
    value["reach"]["apps"][0]["linux"] = json!({"desktop_id":"acme.desktop"});
    parse(&value).unwrap();
    value["reach"]["apps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"title":"A","linux":{"desktop_id":"other.desktop"}}));
    refused(parse(&value), "/reach/apps/1/title", NotUnique);
    value["reach"]["apps"] = json!([]);
    value["reach"]["sites"] = json!(["https://localhost", "https://localhost"]);
    refused(parse(&value), "/reach/sites/1", NotUnique);
    value["reach"]["sites"] = json!([]);
    value["reach"]["stores"] = json!(["cap/mail.read@1", "cap/mail.read@1"]);
    refused(parse(&value), "/reach/stores/1", NotUnique);
    value["reach"]["stores"][1] = json!("cap/mail.write@1");
    refused(parse(&value), "/reach/stores/1", ValueUnknown);
    value["reach"]["stores"] = json!([
        "cap/calendar.read@1",
        "cap/reminders.read@1",
        "cap/contacts.read@1",
        "cap/messages.read@1",
        "cap/mail.read@1"
    ]);
    parse(&value).unwrap();
}

#[test]
fn platforms_are_a_nonempty_unique_subset() {
    let mut value = manifest();
    value["platforms"] = json!(["macos", "windows", "linux"]);
    parse(&value).unwrap();
    value["platforms"] = json!(["linux", "linux"]);
    refused(parse(&value), "/platforms/1", NotUnique);
    value["platforms"][1] = json!("solaris");
    refused(parse(&value), "/platforms/1", ValueUnknown);
    value["platforms"] = json!([]);
    refused(parse(&value), "/platforms", CountOutOfRange);
}

#[test]
fn sites_require_canonical_https_origins_with_valid_hosts() {
    let mut value = manifest();
    for site in [
        "https://example.com:8443",
        "https://localhost",
        "https://192.0.2.1",
        "https://0.0.0.0:65535",
    ] {
        value["reach"]["sites"] = json!([site]);
        parse(&value).unwrap();
    }
    for site in [
        "https://example.com:443",
        "https://EXAMPLE.com",
        "HTTPS://example.com",
        "https://example.com:08443",
    ] {
        value["reach"]["sites"] = json!([site]);
        refused(parse(&value), "/reach/sites/0", OriginNotCanonical);
    }
    for site in [
        "https://bad host",
        "https://[::1]",
        "https://192.0.2.256",
        "https://127.1",
        "https://192.0.2.01",
        "https://0x7f000001",
        "https://foo.0xff",
        "https://foo.",
        "https://-foo",
        "https://foo-",
        "https://foo..example",
        "https://foo:0",
        "https://foo:65536",
        "http://example.com",
        "https://user@example.com",
        "https://example.com/",
        "https://example.com?q",
        "https://example.com#fragment",
        "null",
    ] {
        value["reach"]["sites"] = json!([site]);
        refused(parse(&value), "/reach/sites/0", OriginInvalid);
    }
    let label = "a".repeat(63);
    let host = format!("{label}.{label}.{label}.{}", "b".repeat(61));
    value["reach"]["sites"] = json!([format!("https://{host}")]);
    parse(&value).unwrap();
    value["reach"]["sites"] = json!([format!("https://{host}b")]);
    refused(parse(&value), "/reach/sites/0", OriginInvalid);
    value["reach"]["sites"] = json!([format!("https://{label}a")]);
    refused(parse(&value), "/reach/sites/0", OriginInvalid);
}
