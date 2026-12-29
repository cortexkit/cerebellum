use super::*;
use serde_json::json;

const SUMMARY: &str = "Let Fonsos bring apps to the front and type into them";

#[test]
fn only_a_typed_confirmed_reply_approves_and_every_error_fails_closed() {
    let frame = |kind, body| {
        Frame::build(
            kind,
            control_flags(),
            0,
            0,
            1,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap()
    };
    assert_eq!(
        decode(&frame(
            FrameType::Response,
            json!({"op":"operator.confirm","outcome":"confirmed"})
        )),
        Ok(())
    );
    for body in [
        json!({"outcome":"confirmed"}),
        json!({"op":"operator.confirm","outcome":"ok"}),
        json!(null),
    ] {
        assert_eq!(
            decode(&frame(FrameType::Response, body)),
            Err(Cause::NotConfirmed)
        );
    }
    for (code, detail, expected) in [
        ("operator_declined", json!(null), Cause::Declined),
        (
            "operator_declined",
            json!({"reason":"backoff","retry_after_ms":1234}),
            Cause::Backoff {
                retry_after_ms: 1234,
            },
        ),
        (
            "operator_declined",
            json!({"reason":"caller_cancelled"}),
            Cause::Cancelled,
        ),
        (
            "operator_presence_unavailable",
            json!({"reason":"screen_locked"}),
            Cause::PresenceUnavailable,
        ),
        (
            "operator_summary_invalid",
            json!(null),
            Cause::SummaryInvalid,
        ),
        (
            "operator_request_not_permitted",
            json!(null),
            Cause::NotPermitted,
        ),
        ("not_registered", json!(null), Cause::NotPermitted),
        ("unsupported_control_frame", json!(null), Cause::Unsupported),
        ("future_error", json!(null), Cause::PresenceUnavailable),
    ] {
        assert_eq!(
            decode(&frame(
                FrameType::Error,
                json!({"code":code,"message":"refused","detail":detail})
            )),
            Err(expected)
        );
    }
}

#[tokio::test]
async fn dropping_a_sent_request_withdraws_even_when_the_egress_queue_is_full() {
    let wire = Arc::new(Wire::default());
    let (writer, mut receiver) = mpsc::channel(2);
    let request = {
        let waiting = wire.request(&writer, (7, 9), SUMMARY);
        tokio::pin!(waiting);
        let request = tokio::select! {
            _ = &mut waiting => panic!("request should wait for the daemon"),
            frame = receiver.recv() => frame.unwrap(),
        };
        let body: OperatorConfirmRequest = serde_json::from_slice(&request.body).unwrap();
        assert_eq!((body.route_channel, body.route_epoch), (7, 9));
        assert_eq!(request.header.channel, 0);
        // One reserved slot is held for withdrawal, leaving only one ordinary slot.
        writer.try_send(request.clone()).unwrap();
        request
    };
    assert_eq!(receiver.recv().await.unwrap().header.ty, FrameType::Request);
    let cancel = receiver.recv().await.unwrap();
    assert_eq!(cancel.header.ty, FrameType::Cancel);
    assert_eq!(cancel.header.corr, request.header.corr);
    assert!(wire.pending.lock().unwrap().is_empty());
    let response = Frame::build(
        FrameType::Response,
        control_flags(),
        0,
        0,
        request.header.corr,
        br#"{"op":"operator.confirm","outcome":"confirmed"}"#.to_vec(),
    )
    .unwrap();
    assert!(!wire.deliver(&response), "a late response has no waiter");
}

#[tokio::test(start_paused = true)]
async fn operator_correlation_boundary_refuses_without_sending() {
    let mut wire = Wire::default();
    wire.correlations.seed_last_allocated(u64::MAX - 1);
    let (writer, mut outgoing) = mpsc::channel(4);
    let call = Call {
        wire: Arc::new(wire),
        writer,
        route: (7, 9),
    };
    let waiting = confirm(Some(&call), SUMMARY);
    tokio::pin!(waiting);
    let request = tokio::select! {
        _ = &mut waiting => panic!("the last available correlation should be sent"),
        frame = outgoing.recv() => frame.unwrap(),
    };
    assert_eq!(request.header.ty, FrameType::Request);
    assert_eq!(request.header.corr, u64::MAX);
    for _ in 0..2 {
        assert_eq!(confirm(Some(&call), SUMMARY).await, Err(Cause::RouteClosed));
        assert!(matches!(
            outgoing.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }
    let response = Frame::build(
        FrameType::Response,
        control_flags(),
        0,
        0,
        u64::MAX,
        br#"{"op":"operator.confirm","outcome":"confirmed"}"#.to_vec(),
    )
    .unwrap();
    assert!(call.wire.deliver(&response));
    assert_eq!(waiting.await, Ok(()));
}

#[tokio::test]
async fn invalid_summaries_do_not_send_any_frames() {
    let (writer, mut outgoing) = mpsc::channel(4);
    let call = Call {
        wire: Arc::new(Wire::default()),
        writer,
        route: (7, 9),
    };
    for summary in ["é".repeat(201), "title\u{0085}name".to_owned()] {
        assert_eq!(
            confirm(Some(&call), &summary).await,
            Err(Cause::SummaryInvalid)
        );
    }
    assert!(matches!(
        outgoing.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert!(call.wire.pending.lock().unwrap().is_empty());
}

/// Each shape the daemon's own summary rule refuses is refused here before a
/// frame is sent, with the same `SummaryInvalid` cause. Time is paused, so a
/// summary that slips through fails at once on the confirmation timeout
/// instead of waiting it out.
#[tokio::test(start_paused = true)]
async fn every_summary_the_daemon_refuses_is_refused_before_sending() {
    let (writer, mut outgoing) = mpsc::channel(4);
    let call = Call {
        wire: Arc::new(Wire::default()),
        writer,
        route: (7, 9),
    };
    let refused = [
        ("empty", String::new()),
        ("201 characters", "a".repeat(201)),
        ("201 two-byte characters", "é".repeat(201)),
        ("line feed", "Change Apple Mail\nsending".to_owned()),
        ("carriage return", "Change Apple Mail\rsending".to_owned()),
        (
            "line separator",
            "Change Apple Mail\u{2028}sending".to_owned(),
        ),
        (
            "paragraph separator",
            "Change Apple Mail\u{2029}sending".to_owned(),
        ),
        ("tab", "Change Apple Mail\tsending".to_owned()),
        ("escape", "Change Apple Mail\u{1b}[2J".to_owned()),
        ("zero-width space", "Change Apple\u{200b} Mail".to_owned()),
        (
            "right-to-left override",
            "Change \u{202e}liaM elppA".to_owned(),
        ),
        ("isolate", "Change \u{2066}Apple Mail\u{2069}".to_owned()),
        ("byte order mark", "\u{feff}Change Apple Mail".to_owned()),
        // Refused since subc-protocol 0.40.6's is_display_safe_char.
        ("arabic letter mark", "Change\u{061c} Apple Mail".to_owned()),
        (
            "mongolian vowel separator",
            "Change\u{180e} Apple Mail".to_owned(),
        ),
        (
            "deprecated format mark",
            "Change\u{206a} Apple Mail".to_owned(),
        ),
        (
            "last deprecated format mark",
            "Change\u{206f} Apple Mail".to_owned(),
        ),
        (
            "interlinear annotation anchor",
            "Change\u{fff9} Apple Mail".to_owned(),
        ),
        (
            "interlinear annotation terminator",
            "Change\u{fffb} Apple Mail".to_owned(),
        ),
        ("leading space", " Change Apple Mail".to_owned()),
        ("trailing space", "Change Apple Mail ".to_owned()),
    ];
    for (shape, summary) in refused {
        assert_eq!(
            confirm(Some(&call), &summary).await,
            Err(Cause::SummaryInvalid),
            "{shape}"
        );
    }
    assert!(matches!(
        outgoing.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert!(call.wire.pending.lock().unwrap().is_empty());
}

/// A summary that names the agent by its fleet name, including non-ASCII
/// letters, is one printable line and is sent. So is one of exactly 200
/// two-byte characters: the limit counts characters, not bytes.
#[tokio::test]
async fn a_summary_with_an_embedded_fleet_name_is_sent() {
    for summary in [
        "Change Apple Mail sending permissions for Alfonso Çelik (#2)".to_owned(),
        "é".repeat(200),
    ] {
        let (writer, mut outgoing) = mpsc::channel(4);
        let call = Call {
            wire: Arc::new(Wire::default()),
            writer,
            route: (7, 9),
        };
        let waiting = confirm(Some(&call), &summary);
        tokio::pin!(waiting);
        let request = tokio::select! {
            result = &mut waiting => panic!("{summary}: refused before sending: {result:?}"),
            frame = outgoing.recv() => frame.unwrap(),
        };
        let body: OperatorConfirmRequest = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body.summary, summary);
    }
}

#[tokio::test(start_paused = true)]
async fn unanswered_confirmation_times_out_at_295_seconds_and_withdraws() {
    use tokio::time::Instant;

    let (writer, mut outgoing) = mpsc::channel(4);
    let call = Call {
        wire: Arc::new(Wire::default()),
        writer,
        route: (7, 9),
    };
    let start = Instant::now();
    let summary = "é".repeat(200);
    assert_eq!(confirm(Some(&call), &summary).await, Err(Cause::Timeout));
    assert_eq!(start.elapsed(), Duration::from_secs(295));
    let request = outgoing.try_recv().unwrap();
    let cancel = outgoing.try_recv().unwrap();
    assert_eq!(request.header.ty, FrameType::Request);
    let body: OperatorConfirmRequest = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body.summary, summary);
    assert_eq!(cancel.header.ty, FrameType::Cancel);
    assert_eq!(cancel.header.corr, request.header.corr);
    assert!(call.wire.pending.lock().unwrap().is_empty());
}
