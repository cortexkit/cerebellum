use cerebellum::manifest::custody::{
    canonical_json_bytes, sha256_hex, CustodyArtifact, RegistrationError, RegistrationObservation,
};
use serde_json::json;

fn artifact() -> CustodyArtifact {
    CustodyArtifact {
        schema: "ck-browser-custody/v1".into(),
        chromium_sha256: "b".repeat(64),
        chromium_version: "127.0.1".into(),
        platform: "macos".into(),
        ordered_args: vec![
            "--user-data-dir=/private/profile".into(),
            "--proxy-server=connector".into(),
        ],
        connector_endpoint_mode: "enforcing_connector_only".into(),
        resolver_mode: "connector_owned".into(),
    }
}

#[test]
fn checked_in_custody_fixture_is_canonical_and_closed() {
    let bytes = include_bytes!("../../resources/b1_s2_browser-custody.json");
    let artifact = CustodyArtifact::parse(bytes).unwrap();
    assert_eq!(artifact.schema, "ck-browser-custody/v1");
    assert_eq!(artifact.ordered_args.len(), 2);
}

#[test]
fn custody_artifact_is_closed_canonical_and_digest_pinned() {
    let artifact = artifact();
    let bytes = artifact.canonical_bytes();
    assert_eq!(CustodyArtifact::parse(&bytes).unwrap(), artifact);
    assert_eq!(
        CustodyArtifact::parse_pinned(&bytes, &sha256_hex(&bytes)).unwrap(),
        artifact
    );

    let mut unknown = serde_json::to_value(&artifact).unwrap();
    unknown["unexpected"] = json!(true);
    let unknown_bytes = canonical_json_bytes(&unknown);
    assert!(matches!(
        CustodyArtifact::parse(&unknown_bytes),
        Err(cerebellum::manifest::custody::CustodyArtifactError::UnknownOrMissingField)
    ));

    let mut noncanonical = bytes.clone();
    noncanonical.insert(1, b' ');
    assert!(matches!(
        CustodyArtifact::parse(&noncanonical),
        Err(cerebellum::manifest::custody::CustodyArtifactError::NonCanonical)
    ));
}

#[test]
fn executable_and_ordered_arguments_are_verified_absolutely() {
    let artifact = artifact();
    let valid = RegistrationObservation {
        executable_sha256: "b".repeat(64),
        ordered_args: artifact.ordered_args.clone(),
        connector_endpoint_mode: "enforcing_connector_only".into(),
        resolver_mode: "connector_owned".into(),
    };
    assert_eq!(
        cerebellum::manifest::custody::verify_registration(&artifact, &valid),
        Ok(())
    );

    let mut wrong_args = valid.clone();
    wrong_args.ordered_args.reverse();
    assert_eq!(
        cerebellum::manifest::custody::verify_registration(&artifact, &wrong_args),
        Err(RegistrationError::ArgumentsMismatch)
    );
    let mut wrong_binary = valid;
    wrong_binary.executable_sha256 = "c".repeat(64);
    assert_eq!(
        cerebellum::manifest::custody::verify_registration(&artifact, &wrong_binary),
        Err(RegistrationError::ExecutableMismatch)
    );

    let pipe_args = [
        #[cfg(windows)]
        "--remote-debugging-io-pipes=40,44",
        "--remote-debugging-pipe",
    ];
    let args = |flag| {
        pipe_args
            .into_iter()
            .chain([flag])
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let safe = args("--proxy-server=connector");
    let unsafe_args = args("--proxy-bypass-list=*");
    assert!(cerebellum::manifest::custody::arguments_are_quarantinable(
        &safe
    ));
    assert!(!cerebellum::manifest::custody::arguments_are_quarantinable(
        &unsafe_args
    ));

    let mut forbidden = artifact.clone();
    forbidden.ordered_args = unsafe_args;
    assert_eq!(
        forbidden.validate(),
        Err(cerebellum::manifest::custody::CustodyArtifactError::InvalidField("ordered_args"))
    );
}
