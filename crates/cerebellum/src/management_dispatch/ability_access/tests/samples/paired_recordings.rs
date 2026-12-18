//! Replay Connected Devices' bind with our published ability settings requests.
//! The paired identity must come from the sender, not our idea of its encoding.

use super::*;

fn recorded_bind(name: &str) -> Value {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/provider-route-binds-v1");
    let sums = fs::read_to_string(dir.join("SHA256SUMS")).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(sums.as_bytes())),
        "05745d40a54ecf762cb38767f5ba174971d6efb80d74bdb2b80de8ea1cbd7f20"
    );
    let bytes = fs::read(dir.join("cases.json")).unwrap();
    let checksum = format!("{:x}  cases.json", Sha256::digest(&bytes));
    assert!(sums.lines().any(|line| line == checksum));
    let recording: Value = serde_json::from_slice(&bytes).unwrap();
    let mut cases = recording["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["case"] == name);
    let binds = cases.next().expect("missing recorded case")["binds"]
        .as_array()
        .unwrap();
    assert!(cases.next().is_none());
    assert_eq!(binds.len(), 1);
    let mut bind = binds[0].clone();
    // The sample provider declares scope-federated/v1 and serves a tool. Our
    // settings route omits that opt-in and receives a management request.
    assert_eq!(bind["scope"]["kind"], "federated");
    bind.as_object_mut().unwrap().remove("scope");
    bind["target"] = json!(target());
    bind["route_channel"] = json!(CHANNEL);
    bind["epoch"] = json!(EPOCH);
    bind
}

async fn connect(f: &Fixture, name: &str) -> (FrameType, Value) {
    // A failed bind must not leave the fixture's local Desktop route available.
    f.planes.routes.remove(CHANNEL, EPOCH).unwrap();
    let bytes = serde_json::to_vec(&recorded_bind(name)).unwrap();
    let frame = Frame::build(FrameType::Request, crate::control_flags(), 0, 0, 3, bytes).unwrap();
    exchange(&f.planes, frame).await
}

#[tokio::test]
async fn phone_and_paired_desktop_match_the_ability_settings_samples() {
    for name in ["phone_production", "app"] {
        let f = Fixture::new();
        let (ty, reply) = connect(&f, name).await;
        assert_eq!(ty, FrameType::Response, "{name}: {reply}");
        sample(&f, "list", "list.none").await;
        sample(&f, "choices", "choices.ungranted").await;
        let (writer, mut outgoing) = mpsc::channel(8);
        start(&f, &writer, "grant").await;
        let corr = grant::confirmation(&mut outgoing, SUMMARY).await;
        grant::assert_no_effect(&f, ABILITY);
        grant::allow(&f, corr);
        expect_reply(&mut outgoing, "grant", FrameType::Response).await;
        sample(&f, "list", "list.granted").await;
        assert_listed_picks(sample(&f, "choices", "choices.granted").await);
        sample(&f, "revoke", "revoke").await;
        sample(&f, "list", "list.none").await;
        assert_eq!(
            f.planes.calls.events.drain_queued_access_changes(),
            [
                json!({"agent_id":AGENT,"ability":ABILITY,"state":"granted"}),
                json!({"agent_id":AGENT,"ability":ABILITY,"state":"none"}),
            ],
            "{name}"
        );
    }
}

#[tokio::test]
async fn an_unproven_phone_can_only_list_and_a_computer_is_not_a_paired_app() {
    let f = Fixture::new();
    let (ty, reply) = connect(&f, "phone_no_proof").await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    sample(&f, "list", "list.none").await;
    for verb in ["choices", "grant", "revoke"] {
        sample(&f, verb, "operator_authority_required").await;
    }
    grant::assert_no_effect(&f, ABILITY);

    let f = Fixture::new();
    let (ty, reply) = connect(&f, "computer").await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "principal_denied");
    assert!(f.planes.routes.get(CHANNEL, EPOCH).is_none());
    grant::assert_no_effect(&f, ABILITY);
}
