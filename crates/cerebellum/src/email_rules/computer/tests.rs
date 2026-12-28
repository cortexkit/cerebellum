use super::*;
use cerebellum_core::peer_route::{BoxFuture, ReachError, Route};

#[tokio::test(start_paused = true)]
async fn computer_reader_opens_on_read_for_at_most_two_seconds() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    struct Callosum(Arc<AtomicUsize>);
    impl Opener for Callosum {
        fn open(&self) -> BoxFuture<'_, Result<Box<dyn Route>, ReachError>> {
            match self.0.fetch_add(1, Ordering::SeqCst) {
                0 => Box::pin(std::future::pending()),
                1 => Box::pin(async { Err(ReachError::Unreachable) }),
                _ => Box::pin(async { Ok(Box::new(Computer) as Box<dyn Route>) }),
            }
        }
    }

    struct Computer;
    impl Route for Computer {
        fn call<'a>(&'a mut self, request: &'a [u8]) -> BoxFuture<'a, Result<Vec<u8>, ReachError>> {
            assert_eq!(request, REQUEST);
            Box::pin(async {
                Ok(br#"{"self":{"machine_id":"11111111111111111111111111111111"}}"#.to_vec())
            })
        }
    }

    let opened = Arc::new(AtomicUsize::new(0));
    let reader = ComputerReader::new(Box::new(Callosum(Arc::clone(&opened))));
    assert_eq!(opened.load(Ordering::SeqCst), 0);
    let start = tokio::time::Instant::now();
    assert!(reader.read().await.is_err());
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    assert_eq!(start.elapsed(), Duration::from_secs(2));
    let start = tokio::time::Instant::now();
    assert!(reader.read().await.is_err());
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    assert!(start.elapsed().is_zero());
    assert_eq!(
        serde_json::to_value(reader.read().await.unwrap()).unwrap(),
        "11111111111111111111111111111111"
    );
    assert_eq!(opened.load(Ordering::SeqCst), 3);
}

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
#[tokio::test]
async fn attended_computer_reader_returns_its_id_without_an_opener() {
    let id =
        ComputerId::from_connected_devices_self("11111111111111111111111111111111".into()).unwrap();
    let reader = ComputerReader(Reader::Attended(id.clone()));
    assert_eq!(reader.read().await.unwrap(), id);
}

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
