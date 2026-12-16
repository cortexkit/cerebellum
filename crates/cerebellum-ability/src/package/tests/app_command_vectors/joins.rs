use std::fs;

use serde_json::{json, Value};

use super::{check_manifest_pair, corpus, inventory, manifest_acceptance, read_json};
use crate::{app_command::AppCommand, package::review_manifest};

const PLATFORM_FIELD: &str = "/platforms";
const ACTS_FIELD: &str = "/body/ability/actions/acts";
const READS_FIELD: &str = "/body/ability/actions/reads";

fn join_field(
    catalog: &Value,
    platforms: &Value,
    acts: usize,
    reads: usize,
) -> Option<&'static str> {
    // The sample comparison follows the archive reader's refusal order. The
    // platform pointer refers to ability.json, not the catalog value it compares.
    let ability = &catalog["body"]["ability"];
    if &ability["platforms"] != platforms {
        Some(PLATFORM_FIELD)
    } else if ability["actions"]["acts"] != json!(acts) {
        Some(ACTS_FIELD)
    } else if ability["actions"]["reads"] != json!(reads) {
        Some(READS_FIELD)
    } else {
        None
    }
}

#[test]
fn join_vectors_match_manifest_platforms_and_action_counts() {
    let cases = inventory::cases("join");
    let samples = [
        ("valid-join", None),
        ("invalid-join-acts", Some(ACTS_FIELD)),
        ("invalid-join-platform", Some(PLATFORM_FIELD)),
        ("invalid-join-reads", Some(READS_FIELD)),
    ];
    assert_eq!(cases.len(), samples.len());
    let mut accepted = Vec::new();
    for (case, field) in samples {
        assert!(cases.contains_key(case), "{case}: not in inventory");
        let path = corpus().join(case);
        let mut catalog = read_json(&path.join("input.json"));
        let expected = read_json(&path.join("expected.json"));
        let manifest_case = expected["manifest"].as_str().unwrap();
        assert_eq!(manifest_case, "valid-manifest-create", "{case}");
        let manifest_path = corpus().join(manifest_case);
        let raw = fs::read(manifest_path.join("input.json")).unwrap();
        let manifest: Value = serde_json::from_slice(&raw).unwrap();
        check_manifest_pair(case, &raw, &catalog);

        let operations = manifest["operations"].as_array().unwrap();
        let acts = operations.iter().filter(|op| op["acts"] == true).count();
        let reads = operations.len() - acts;
        let platforms = &manifest["platforms"];
        assert_eq!((reads, acts), (0, 1), "{case}");
        assert_eq!(platforms, &json!(["macos"]), "{case}");

        let reviewed = review_manifest(&raw).unwrap();
        assert_eq!(
            manifest_acceptance(&reviewed),
            read_json(&manifest_path.join("expected.json")),
            "{case}: manifest expectation"
        );
        let [binding] = reviewed.commands() else {
            panic!("{case}: expected one checked command");
        };
        assert_eq!(binding.command(), AppCommand::MailCreateDraft, "{case}");
        assert_eq!(operations[0]["name"], binding.operation(), "{case}");
        assert_eq!(
            platforms,
            &json!([binding.command().spec().platform]),
            "{case}"
        );

        let actual_field = join_field(&catalog, platforms, acts, reads);
        if actual_field.is_none() {
            accepted.push(case);
        }
        assert_eq!(actual_field, field, "{case}");
        assert_eq!(
            json!({"kind": "join", "manifest": manifest_case, "field": actual_field}),
            expected,
            "{case}"
        );

        let baseline = read_json(&manifest_path.join("ck.json"));
        if let Some(field) = field {
            let pointer = if field == PLATFORM_FIELD {
                "/body/ability/platforms"
            } else {
                field
            };
            let original = baseline.pointer(pointer).unwrap();
            let changed = catalog.pointer_mut(pointer).unwrap();
            assert_ne!(&*changed, original, "{case}: {pointer} must differ");
            *changed = original.clone();
        }
        assert_eq!(catalog, baseline, "{case}: unexpected catalog differences");
    }
    inventory::check_controls(&cases, &accepted);
}
