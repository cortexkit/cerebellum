#[test]
fn bus_names_used_by_cerebellum_are_pinned() {
    use cortexkit_bus_naming::{AccountNames, EVENT_CONSUMERS, MODULE_BUCKETS};

    let names = AccountNames::derive("test").unwrap();
    assert_eq!(names.streams().event, "CK_TEST_EVENT");
    assert_eq!(
        names
            .live_subject("thalamus-harness", "turn_started", 1)
            .unwrap(),
        "ck.test.live.thalamus-harness.turn_started.v1"
    );
    assert_eq!(
        names
            .live_subject("thalamus-harness", "turn_ended", 1)
            .unwrap(),
        "ck.test.live.thalamus-harness.turn_ended.v1"
    );
    // Two durable readers: the cursor badge's turn events and the grant-revoke
    // reader (`grant_revokes::transport`). Pin both exactly, so a renamed
    // durable or a widened filter is caught here.
    let consumers: Vec<_> = EVENT_CONSUMERS
        .iter()
        .filter(|entry| entry.module_id == "cerebellum")
        .map(|entry| {
            (
                entry.durable_name().unwrap().to_string(),
                entry.filter_subjects.to_vec(),
            )
        })
        .collect();
    assert_eq!(
        consumers,
        [
            (
                "m_cerebellum".to_string(),
                vec![
                    "event.thalamus-harness.turn_started.v1",
                    "event.thalamus-harness.turn_ended.v1",
                ],
            ),
            (
                "m_cerebellum_revokes".to_string(),
                vec!["event.cingulate.grant_revoke.v1.cerebellum"],
            ),
        ]
    );
    for (reader, subject) in [
        (
            "broca",
            "ck.test.event.cerebellum.late_result_ready.v1.broca",
        ),
        ("aft", "ck.test.event.cerebellum.late_result_ready.v1.aft"),
        (
            "prefrontal",
            "ck.test.event.cerebellum.late_result_ready.v1.prefrontal",
        ),
        (
            "thalamus-harness",
            "ck.test.event.cerebellum.late_result_ready.v1.thalamus-harness",
        ),
    ] {
        let kind = super::Kind::LateResultReady {
            custodian_module: Some(reader.to_owned()),
        };
        assert_eq!(kind.subject("test").unwrap(), subject);
        assert_eq!(kind.publish_parts(), ("late_result_ready", 1, Some(reader)));
    }
    assert_eq!(
        super::Kind::DisplayRecordReady.subject("test").unwrap(),
        "ck.test.event.cerebellum.display_record_ready.v1"
    );
    assert_eq!(
        super::Kind::DisplayRecordReady.publish_parts(),
        ("display_record_ready", 1, None)
    );
    let buckets: Vec<_> = MODULE_BUCKETS
        .iter()
        .filter(|bucket| bucket.owner == "cerebellum" && bucket.name == "views")
        .collect();
    assert_eq!(buckets.len(), 1);
    assert_eq!(
        names
            .module_bucket_name(buckets[0].owner, buckets[0].name)
            .unwrap(),
        "CK_TEST_CEREBELLUM_VIEWS"
    );
}
