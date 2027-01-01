use cerebellum_ability::{helper_server as server, Token};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::ability_helper::{
    self as host, ErrorCode, PermissionStatus, Reply, Request, TokenStatus,
};

#[tokio::test(start_paused = true)]
async fn helper_frames_use_big_endian_lengths_and_enforce_both_byte_caps() {
    use super::{read_frame, write_frame, REPLY_MAX, REQUEST_MAX};
    use std::time::Duration;
    let (mut writer, mut reader) = tokio::io::duplex(32);
    write_frame(&mut writer, &json!({"x":1}), REQUEST_MAX)
        .await
        .unwrap();
    let mut bytes = [0; 11];
    reader.read_exact(&mut bytes).await.unwrap();
    assert_eq!(&bytes, b"\0\0\0\x07{\"x\":1}");
    assert!(
        write_frame(&mut writer, &"x".repeat(REQUEST_MAX), REQUEST_MAX)
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(1), reader.read_u8())
            .await
            .is_err(),
        "oversized request sent bytes"
    );
    let (mut writer, mut reader) = tokio::io::duplex(REQUEST_MAX.max(REPLY_MAX) + 4);
    let maximum = "x".repeat(REQUEST_MAX - 2);
    write_frame(&mut writer, &maximum, REQUEST_MAX)
        .await
        .unwrap();
    assert_eq!(
        read_frame::<String>(&mut reader, REQUEST_MAX)
            .await
            .unwrap(),
        maximum
    );
    let maximum = "x".repeat(REPLY_MAX - 2);
    write_frame(&mut writer, &maximum, REPLY_MAX).await.unwrap();
    assert_eq!(
        read_frame::<String>(&mut reader, REPLY_MAX).await.unwrap(),
        maximum
    );
    writer.write_u32((REPLY_MAX + 1) as u32).await.unwrap();
    assert!(
        read_frame::<Value>(&mut reader, REPLY_MAX).await.is_err(),
        "reject header before reading or allocating its body"
    );
}

async fn host_frame(value: &impl Serialize, max: usize) -> Vec<u8> {
    let (mut writer, mut reader) = tokio::io::duplex(1024);
    host::write_frame(&mut writer, value, max).await.unwrap();
    drop(writer);
    let mut frame = Vec::new();
    reader.read_to_end(&mut frame).await.unwrap();
    frame
}

async fn cross_wire<Host, Server>(frame: &[u8], max: usize)
where
    Host: DeserializeOwned + Serialize,
    Server: DeserializeOwned + Serialize,
{
    let (header, body) = frame.split_at(4);
    assert_eq!(
        u32::from_be_bytes(header.try_into().unwrap()) as usize,
        body.len()
    );

    let server_value: Server = serde_json::from_slice(body).unwrap();
    let server_body = serde_json::to_vec(&server_value).unwrap();
    assert_eq!(server_body, body);

    let (mut writer, mut reader) = tokio::io::duplex(1024);
    writer
        .write_u32(server_body.len().try_into().unwrap())
        .await
        .unwrap();
    writer.write_all(&server_body).await.unwrap();
    let host_value: Host = host::read_frame(&mut reader, max).await.unwrap();
    assert_eq!(host_frame(&host_value, max).await, frame);
}

#[tokio::test]
async fn pre_move_helper_frames_round_trip_byte_identically() {
    // Captured from the host, including the length headers.
    const CHOICES: &[u8] = b"\0\0\0\x5b{\"method\":\"choices\",\"token\":\"cap/contacts.read@1\",\"key\":\"group\",\"limit\":null,\"cursor\":null}";
    const STATUS: &[u8] = b"\0\0\0\x57{\"type\":\"status\",\"tokens\":[{\"token\":\"cap/mail.read@1\",\"status\":\"format_unrecognized\"}]}";
    const ERROR: &[u8] = b"\0\0\0\x2f{\"type\":\"error\",\"code\":\"ability_source_failed\"}";

    cross_wire::<Request, server::Request>(CHOICES, host::REQUEST_MAX).await;
    cross_wire::<Reply, server::Reply>(STATUS, host::REPLY_MAX).await;
    cross_wire::<Reply, server::Reply>(ERROR, host::REPLY_MAX).await;
}

#[tokio::test]
async fn five_hundred_maximum_size_escaped_picks_fit_the_helper_request() {
    use cerebellum_ability::{ids::MAX_ID_BYTES, validate_scope};

    let ids: Vec<_> = (0..500)
        .map(|i| format!("{i:04}{}", "\0".repeat(MAX_ID_BYTES - 4)))
        .collect();
    let scope = validate_scope(Token::Mail, &json!({"mailbox":ids})).unwrap();
    let request = Request::Call {
        token: Token::Mail,
        op: "mailboxes.list".into(),
        args: json!({}),
        scope: scope.as_json(),
    };
    let (mut writer, mut reader) = tokio::io::duplex(host::REQUEST_MAX + 4);
    host::write_frame(&mut writer, &request, host::REQUEST_MAX)
        .await
        .unwrap();
    drop(writer);
    let mut frame = Vec::new();
    reader.read_to_end(&mut frame).await.unwrap();
    assert!(frame.len() > 6_000_000);
    let server::Request::Call { scope, .. } = serde_json::from_slice(&frame[4..]).unwrap() else {
        panic!("expected a call frame");
    };
    assert_eq!(scope["mailbox"].as_array().unwrap().len(), 500);
    assert!(scope["mailbox"]
        .as_array()
        .unwrap()
        .iter()
        .all(|id| id.as_str().unwrap().len() == MAX_ID_BYTES));
}

#[tokio::test]
async fn every_helper_request_round_trips_in_both_directions() {
    for (request, expected) in [
        (
            Request::Status {
                tokens: vec![Token::Calendar, Token::Contacts],
            },
            json!({"method":"status","tokens":["cap/calendar.read@1","cap/contacts.read@1"]}),
        ),
        (
            Request::Setup { token: Token::Mail },
            json!({"method":"setup","token":"cap/mail.read@1"}),
        ),
        (
            Request::Choices {
                token: Token::Contacts,
                key: "group".into(),
                limit: None,
                cursor: None,
                saved: Vec::new(),
            },
            json!({"method":"choices","token":"cap/contacts.read@1","key":"group","limit":null,"cursor":null}),
        ),
        (
            Request::Choices {
                token: Token::Contacts,
                key: "group".into(),
                limit: Some(5),
                cursor: Some("fixture-page".into()),
                saved: Vec::new(),
            },
            json!({"method":"choices","token":"cap/contacts.read@1","key":"group","limit":5,"cursor":"fixture-page"}),
        ),
        (
            Request::Choices {
                token: Token::Messages,
                key: "conversation".into(),
                limit: Some(200),
                cursor: None,
                saved: vec!["h:ada@example.com".into()],
            },
            json!({"method":"choices","token":"cap/messages.read@1","key":"conversation","limit":200,"cursor":null,"saved":["h:ada@example.com"]}),
        ),
        (
            Request::Call {
                token: Token::Contacts,
                op: "contacts.get".into(),
                args: json!({"id":"entry"}),
                scope: json!({"group":["bound"]}),
            },
            json!({"method":"call","token":"cap/contacts.read@1","op":"contacts.get","args":{"id":"entry"},"scope":{"group":["bound"]}}),
        ),
        (Request::Proceed, json!({"method":"proceed"})),
    ] {
        let frame = host_frame(&request, host::REQUEST_MAX).await;
        assert_eq!(
            serde_json::from_slice::<Value>(&frame[4..]).unwrap(),
            expected
        );
        cross_wire::<Request, server::Request>(&frame, host::REQUEST_MAX).await;
    }
}

const PERMISSION_CASES: [(PermissionStatus, &str, Option<&str>); 8] = [
    (PermissionStatus::Granted, "granted", None),
    (
        PermissionStatus::Undecided,
        "undecided",
        Some("permission_missing"),
    ),
    (
        PermissionStatus::Denied,
        "denied",
        Some("permission_missing"),
    ),
    (
        PermissionStatus::Restricted,
        "restricted",
        Some("permission_missing"),
    ),
    (
        PermissionStatus::WriteOnly,
        "write_only",
        Some("permission_missing"),
    ),
    (
        PermissionStatus::PermissionMissing,
        "permission_missing",
        Some("permission_missing"),
    ),
    (
        PermissionStatus::SourceMissing,
        "source_missing",
        Some("source_missing"),
    ),
    (
        PermissionStatus::FormatUnrecognized,
        "format_unrecognized",
        Some("format_unrecognized"),
    ),
];

#[test]
fn helper_permission_unavailable_reasons_are_unchanged() {
    for (status, _, reason) in PERMISSION_CASES {
        assert_eq!(status.unavailable_reason(), reason, "{status:?}");
    }
}

#[tokio::test]
async fn every_helper_reply_round_trips_in_both_directions() {
    async fn check(reply: Reply, expected: Value) {
        let frame = host_frame(&reply, host::REPLY_MAX).await;
        assert_eq!(
            serde_json::from_slice::<Value>(&frame[4..]).unwrap(),
            expected
        );
        cross_wire::<Reply, server::Reply>(&frame, host::REPLY_MAX).await;
    }

    check(
        Reply::Hello {
            build_commit: "fixture-revision".into(),
        },
        json!({"type":"hello","build_commit":"fixture-revision"}),
    )
    .await;
    check(Reply::Prompting, json!({"type":"prompting"})).await;
    check(
        Reply::Result {
            value: json!({"items":[]}),
        },
        json!({"type":"result","value":{"items":[]}}),
    )
    .await;

    for (status, name, _) in PERMISSION_CASES {
        check(
            Reply::Setup { status },
            json!({"type":"setup","status":name}),
        )
        .await;
        check(
            Reply::Status {
                tokens: vec![TokenStatus {
                    token: Token::Mail,
                    status,
                }],
            },
            json!({"type":"status","tokens":[{"token":"cap/mail.read@1","status":name}]}),
        )
        .await;
    }

    for (code, name) in [
        (ErrorCode::AbilityScopeStale, "ability_scope_stale"),
        (ErrorCode::AbilityItemNotFound, "ability_item_not_found"),
        (ErrorCode::AbilitySourceTimeout, "ability_source_timeout"),
        (ErrorCode::AbilitySourceFailed, "ability_source_failed"),
        (ErrorCode::HelperUnverified, "helper_unverified"),
    ] {
        check(Reply::Error { code }, json!({"type":"error","code":name})).await;
    }
}
