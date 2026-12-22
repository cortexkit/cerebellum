use super::*;

#[test]
fn computers_read_binds_only_the_local_machine_id() {
    // Connected Devices computers-read-v1 vectors: all, empty_filter, refused.
    let all = br#"{
      "computers":[
        {"fingerprint":"75877bb41d393b5fb8455ce60ecd8dda","machine_id":"22222222222222222222222222222222","name":"Work Desk"},
        {"fingerprint":"648aa5c579fb30f38af744d97d6ec840","machine_id":"33333333333333333333333333333333"}
      ],
      "self":{"fingerprint":"8faeadd8c23bc1ef227b41daafb525ba","machine_id":"11111111111111111111111111111111","name":"Home Desk"}
    }"#;
    let empty_filter = br#"{
      "computers":[],
      "self":{"fingerprint":"8faeadd8c23bc1ef227b41daafb525ba","machine_id":"11111111111111111111111111111111","name":"Home Desk"}
    }"#;
    for reply in [all.as_slice(), empty_filter.as_slice()] {
        assert_eq!(
            serde_json::to_value(decode(reply).unwrap()).unwrap(),
            "11111111111111111111111111111111"
        );
    }
    for reply in [
        br#"{"code":"fed_not_authorized","message":"callosum.computers_read requires reserved:cingulate or a direct caller"}"#.as_slice(),
        br#"{"code":"fed_not_ready"}"#,
        br#"{"computers":[{"machine_id":"22222222222222222222222222222222"}]}"#,
        br#"{"self":{"fingerprint":"11111111111111111111111111111111"}}"#,
        br#"{"self":{"machine_id":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}}"#,
        br#"{"self":{"machine_id":"111"}}"#,
    ] {
        assert!(decode(reply).is_err());
    }
    assert_eq!(
        REQUEST,
        br#"{"method":"callosum.computers_read","params":{}}"#
    );
}
