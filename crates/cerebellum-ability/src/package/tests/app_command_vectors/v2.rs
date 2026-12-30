use std::{collections::BTreeSet, fs, path::PathBuf};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{
    check_catalog_example, check_manifest_pair, joins::join_field, manifest_acceptance, read_json,
};
use crate::{
    app_command::{decode, AppCommand, CommandArgs},
    canonical::canonical_json_bytes,
    package::{
        builtin_mail_drafts_manifest, builtin_manifest, load_bytes, load_dir, parse_builtin,
        review_manifest, CheckedCommand, Package, PackageError, PackageReason,
    },
    Token,
};

use super::super::{refused, TestDir, MODULE};

// V2 pinned the Mail commands before the registry added Photoshop.
const V2_COMMANDS: [AppCommand; 2] = [AppCommand::MailCreateDraft, AppCommand::MailSend];

fn corpus() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/app-commands-v2")
}

#[test]
fn registry_and_sha256sums_pin_the_v2_corpus() {
    let path = corpus();
    let sums = fs::read_to_string(path.join("SHA256SUMS")).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(&sums)),
        "59f9ddf4d6a0bed791e1e27753f33bc8ad5f8f87dd666b9088cf8a284d0c685c",
    );
    let mut listed = BTreeSet::new();
    for line in sums.lines() {
        let (expected, file) = line.split_once("  ").unwrap();
        assert!(
            listed.insert(file.to_owned()),
            "duplicate checksum for {file}"
        );
        let raw = fs::read(path.join(file)).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(raw)), expected, "{file}");
    }
    let cases = read_json(&path.join("cases.json"));
    let mut files: BTreeSet<_> = ["README.md", "registry.json", "cases.json"]
        .map(str::to_owned)
        .into();
    let mut case_dirs = BTreeSet::new();
    for entry in fs::read_dir(&path).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            let case = entry.file_name().into_string().unwrap();
            case_dirs.insert(case.clone());
            for file in fs::read_dir(entry.path()).unwrap() {
                let file = file.unwrap();
                assert!(file.file_type().unwrap().is_file());
                files.insert(format!("{case}/{}", file.file_name().to_str().unwrap()));
            }
        }
    }
    assert_eq!(
        case_dirs,
        cases.as_object().unwrap().keys().cloned().collect()
    );
    assert_eq!(listed, files);

    let commands = V2_COMMANDS.map(|command| {
        let spec = command.spec();
        json!({
            "platform": spec.platform, "app": spec.app, "command": spec.command,
            "operation": spec.operation, "outside": spec.outside, "card": spec.card,
            "label": spec.label,
        })
    });
    let registry = json!({"version": 2, "commands": commands, "reserved_names": super::historical_reserved_names()});
    assert_eq!(
        fs::read(path.join("registry.json")).unwrap(),
        canonical_json_bytes(&registry)
    );
}

#[test]
fn v2_manifest_join_and_draft_vectors_replay() {
    let path = corpus();
    let cases = read_json(&path.join("cases.json"));
    for (case, kind) in cases.as_object().unwrap() {
        let dir = path.join(case);
        let raw = fs::read(dir.join("input.json")).unwrap();
        let expected = read_json(&dir.join("expected.json"));
        match kind.as_str().unwrap() {
            "manifest" => {
                let catalog = read_json(&dir.join("ck.json"));
                check_manifest_pair(case, &raw, &catalog);
                check_catalog_example(case, &catalog);
                let actual = match review_manifest(&raw) {
                    Ok(reviewed) => manifest_acceptance(&reviewed),
                    Err(error) => json!({
                        "kind": "manifest", "field": error.field, "reason": error.reason.as_str(),
                    }),
                };
                assert_eq!(actual, expected, "{case}");
                outside_builtin_context_refuses_commands(&raw, catalog["name"].as_str().unwrap());
            }
            "join" => {
                let manifest_case = expected["manifest"].as_str().unwrap();
                let catalog: Value = serde_json::from_slice(&raw).unwrap();
                let manifest_raw = fs::read(path.join(manifest_case).join("input.json")).unwrap();
                let manifest: Value = serde_json::from_slice(&manifest_raw).unwrap();
                let reviewed = review_manifest(&manifest_raw).unwrap();
                check_manifest_pair(case, &manifest_raw, &catalog);
                let operations = manifest["operations"].as_array().unwrap();
                let acts = operations.iter().filter(|op| op["acts"] == true).count();
                assert_eq!(reviewed.commands().len(), acts, "{case}");
                let field = join_field(&catalog, &manifest, acts, operations.len() - acts);
                assert_eq!(
                    json!({"kind": "join", "manifest": manifest_case, "field": field}),
                    expected,
                    "{case}"
                );
            }
            "draft" => {
                for command in V2_COMMANDS {
                    let actual = match (command, decode(command, &raw)) {
                        (AppCommand::MailCreateDraft, Ok(CommandArgs::MailCreateDraft(draft)))
                        | (AppCommand::MailSend, Ok(CommandArgs::MailSend(draft))) => {
                            json!({"kind": "draft", "from": draft.from()})
                        }
                        (_, Err(error)) => json!({
                            "kind": "draft", "field": error.field, "reason": error.reason.as_str(),
                        }),
                        _ => panic!("{case}: selected the wrong command arguments"),
                    };
                    assert_eq!(actual, expected, "{case}: {command:?}");
                }
            }
            "builtin" => check_builtins(&raw, &expected),
            kind => panic!("unrecognized case kind: {kind}"),
        }
    }
}

fn outside_builtin_context_refuses_commands(raw: &[u8], name: &str) {
    let temp = TestDir::new();
    let dir = temp.package(name, raw, MODULE);
    for package in [
        load_bytes(raw, MODULE.into()),
        load_dir(dir),
        parse_builtin(raw),
    ] {
        refused(package, "/reach/app_commands", PackageReason::MemberUnknown);
    }
}

fn bindings(commands: &[CheckedCommand]) -> Vec<Value> {
    commands
        .iter()
        .map(|binding| {
            json!({
                "command": binding.command().spec().command, "operation": binding.operation(),
            })
        })
        .collect()
}

fn pair(error: PackageError) -> Value {
    json!({"field": error.field, "reason": error.reason.as_str()})
}

fn check_builtins(raw: &[u8], expected: &Value) {
    assert_eq!(raw, builtin_mail_drafts_manifest());
    let drafts = parse_builtin(raw).unwrap();
    let manifest = drafts.manifest();
    let operations = manifest["operations"].as_array().unwrap();
    let acts = operations
        .iter()
        .filter(|operation| operation["acts"] == true)
        .count();
    assert_eq!(
        drafts
            .commands()
            .iter()
            .map(CheckedCommand::command)
            .collect::<Vec<_>>(),
        V2_COMMANDS
    );
    assert_eq!(
        json!({
            "namespace": drafts.namespace(), "reach_digest": drafts.reach_digest(),
            "commands": bindings(drafts.commands()),
            "join": {"acts": acts, "reads": operations.len() - acts, "platforms": manifest["platforms"]},
        }),
        expected["mail_drafts"]
    );

    let reader = parse_builtin(builtin_manifest(Token::Mail)).unwrap();
    assert_eq!(
        json!({
            "namespace": reader.namespace(), "reach_digest": reader.reach_digest(),
            "package_digest": reader.package_digest(), "commands": bindings(reader.commands()),
        }),
        expected["reader"]
    );

    let temp = TestDir::new();
    let dir = temp.package("@cortexkit/ability-mail-drafts", raw, MODULE);
    assert_eq!(pair(review_manifest(raw).unwrap_err()), expected["review"]);
    let bytes_refusal = pair(load_bytes(raw, MODULE.into()).unwrap_err());
    assert_eq!(bytes_refusal, expected["load_bytes"]);
    assert_eq!(pair(load_dir(dir).unwrap_err()), expected["load_dir"]);
    // The archive loader delegates to load_bytes and keeps its nonempty pointer.
    assert_eq!(bytes_refusal, expected["archive"]);

    let mut changed = manifest.clone();
    for name in ["@cortexkit/ability-mail", "@cortexkit/ability-mail-drafts"] {
        changed["name"] = json!(name);
        changed["title"] = json!("A non-compiled manifest");
        let parsed: Result<Package, PackageError> =
            parse_builtin(&serde_json::to_vec(&changed).unwrap());
        refused(parsed, "/reach/app_commands", PackageReason::MemberUnknown);
    }
}
