use cortexkit_test_support::ScratchDir;
use subc_protocol::claim::{Claim, ClaimPresentReply, ClaimPresentRequest};
use subc_protocol::{BindIdentity, RouteTarget};
use subc_transport::{authenticate_server, ConnectionInfo, Endpoint};
use tokio::net::TcpListener;

use super::*;
use crate::module_runtime::ability_catalog_route::supervised_open_body;

const MODULE: &str = "cerebellum";
const STAMP: &str = "reserved:cerebellum";
const CAPABILITY: &str = "mail-source/v1";
const BEARER: &str = "synthetic-self-claim";

const METHODS: [(&str, &[u8]); 3] = [
    (RESTRICTIONS, br#"{"result":{"restrictions":[],"sync_state":"current","log_position":"0"}}"#),
    (ACCESS, br#"{"result":{"broad_access_restricted":false,"restriction_revision":"0","residence":"here","residence_revision":"0","assignments":[],"sync_state":"current","log_position":"0"}}"#),
    (ACK, br#"{"result":{"acked":true,"restriction_revision":"1"}}"#),
];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Incarnation {
    id: u64,
    spawn: u64,
}

const LIVE: Incarnation = Incarnation { id: 8, spawn: 12 };

#[derive(Clone, Copy)]
struct Discovery {
    module: &'static str,
    capabilities: &'static [&'static str],
    supervisor: Option<Incarnation>,
}

const DECLARED: Discovery = Discovery {
    module: MODULE,
    capabilities: &[CAPABILITY],
    supervisor: Some(LIVE),
};

struct Stamp {
    principal: &'static str,
    incarnation: Incarnation,
}

impl Discovery {
    fn admit(self, stamp: &Stamp, method: &str) -> Result<(), &'static str> {
        if stamp.principal.strip_prefix("reserved:") != Some(self.module)
            || !self.capabilities.contains(&CAPABILITY)
        {
            return Err("caller_forbidden");
        }
        if method == ACK
            && self
                .supervisor
                .is_some_and(|live| live != stamp.incarnation)
        {
            return Err("stale_caller");
        }
        Ok(())
    }
}

#[tokio::test]
async fn mail_route_requires_discovered_capability_and_current_ack_stamp() {
    let undeclared = Discovery {
        capabilities: &[],
        ..DECLARED
    };
    for (method, success) in METHODS {
        let expected = serde_json::from_slice::<Value>(success).unwrap()["result"].clone();
        assert_eq!(round_trip(method, DECLARED, success).await, Ok(expected));
        assert_eq!(
            round_trip(method, undeclared, success).await,
            Err(CallError::Refused("caller_forbidden".into(), None))
        );
    }
    for stale in [
        Incarnation { id: 7, ..LIVE },
        Incarnation { spawn: 11, ..LIVE },
    ] {
        let discovery = Discovery {
            supervisor: Some(stale),
            ..DECLARED
        };
        assert_eq!(
            round_trip(ACK, discovery, METHODS[2].1).await,
            Err(CallError::Refused("stale_caller".into(), None))
        );
    }
}

async fn round_trip(
    method: &'static str,
    discovery: Discovery,
    body: &[u8],
) -> Result<Value, CallError> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let home = ScratchDir::new("cerebellum-mail-route");
    let info = ConnectionInfo {
        schema: connection_file::SCHEMA_VERSION,
        wire_version: None,
        endpoints: vec![Endpoint {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
        }],
        daemon_id: connection_file::generate_daemon_id().unwrap(),
        key: connection_file::generate_key().unwrap(),
        pid: std::process::id(),
        daemon_ver: "test".into(),
    };
    let catalog = crate::module_runtime::ability_catalog_route::for_connection_file(
        home.join("connection.json"),
        MODULE.into(),
    );
    connection_file::write_atomic(&catalog.connection_file, &info).unwrap();
    let params = match method {
        RESTRICTIONS => json!({}),
        ACCESS => json!({"agent_id":"synthetic-a","fresh":true}),
        ACK => json!({"agent_id":"agent_0123456789abcdef","restriction_revision":"1"}),
        _ => unreachable!(),
    };
    let client = async {
        let mut stream = catalog.authenticate().await.unwrap();
        // The isolated daemon supplies this bearer instead of starting a
        // supervised module just to mint one. The route and calls below use
        // the production framing, with no hook in the production binder.
        let present = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            0,
            0,
            1,
            serde_json::to_vec(&ClaimPresentRequest::new(Claim::new(BEARER))).unwrap(),
        )
        .unwrap();
        write_frame(&mut stream, &present).await.unwrap();
        let reply = receive(&mut stream, 0, 0, 1).await.unwrap();
        assert_eq!(reply.header.ty, FrameType::Response);
        serde_json::from_slice::<ClaimPresentReply>(&reply.body).unwrap();
        let mut route = DaemonRoute::open(stream, supervised_open_body())
            .await
            .unwrap();
        if method == ACK {
            let mut prepared = route
                .prepare_ack(
                    params["agent_id"].as_str().unwrap(),
                    NonZeroU64::MIN,
                    Instant::now() + crate::test_support::HANG_GUARD,
                )
                .unwrap();
            assert!(prepared.handoff().send());
            prepared.reply().await
        } else {
            route.call(method, params.clone()).await
        }
    };
    let peer = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        authenticate_server(
            &mut stream,
            &info.key,
            &info.daemon_id,
            &info.daemon_ver,
            AUTH_DEADLINE,
        )
        .await
        .unwrap();
        let present = read_frame(&mut stream).await.unwrap().unwrap();
        let claim: ClaimPresentRequest = serde_json::from_slice(&present.body).unwrap();
        assert!(claim.claim == Claim::new(BEARER));
        let stamp = Stamp {
            principal: STAMP,
            incarnation: LIVE,
        };
        send(
            &mut stream,
            &present,
            FrameType::Response,
            serde_json::to_vec(&ClaimPresentReply::new()).unwrap(),
        )
        .await;

        let request = read_frame(&mut stream).await.unwrap().unwrap();
        let open = serde_json::from_slice::<Value>(&request.body).unwrap();
        assert_eq!(
            open,
            json!({
                "op":"route.open",
                "target": RouteTarget::ManagementSurface { module_id: "entorhinal".into() },
                "identity": BindIdentity::new(MODULE, crate::ability_catalog::SERVICE),
            })
        );
        send(
            &mut stream,
            &request,
            FrameType::Response,
            br#"{"route_channel":2,"route_epoch":1}"#.to_vec(),
        )
        .await;

        let call = read_frame(&mut stream).await.unwrap().unwrap();
        assert_eq!((call.header.channel, call.header.epoch), (2, 1));
        assert_eq!(
            serde_json::from_slice::<Value>(&call.body).unwrap(),
            json!({"method":method,"params":params})
        );
        match discovery.admit(&stamp, method) {
            Ok(()) => send(&mut stream, &call, FrameType::Response, body.to_vec()).await,
            Err(code) => {
                send(
                    &mut stream,
                    &call,
                    FrameType::Error,
                    serde_json::to_vec(&ErrorBody::new(code, "synthetic refusal")).unwrap(),
                )
                .await
            }
        }
    };
    let (result, ()) = tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        tokio::join!(client, peer)
    })
    .await
    .unwrap();
    result
}

#[tokio::test]
async fn r1_attested_handoff_receives_the_recorded_cerebellum_ack() {
    let recording: Value = serde_json::from_slice(include_bytes!(
        "reader/fixtures/restriction-ack-cerebellum.json"
    ))
    .unwrap();
    assert_eq!(recording["caller"], STAMP);
    let reply = serde_json::to_vec(&recording["reply"]).unwrap();
    assert_eq!(
        round_trip(ACK, DECLARED, &reply).await,
        Ok(recording["reply"]["result"].clone())
    );
}

#[tokio::test]
async fn k3_a_silent_tcp_peer_sees_eof_after_the_ack_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (client, peer) = tokio::join!(
        TcpStream::connect(listener.local_addr().unwrap()),
        listener.accept(),
    );
    let route = DaemonRoute {
        stream: client.unwrap(),
        channel: 2,
        epoch: 1,
        next_correlation: 1,
    };
    let (mut peer, _) = peer.unwrap();
    let budget = Duration::from_secs(2);
    let mut prepared = route
        .prepare_ack("synthetic-a", NonZeroU64::MIN, Instant::now() + budget)
        .unwrap();
    assert!(prepared.handoff().send());
    let serve = async {
        let frame = read_frame(&mut peer).await.unwrap().expect("the ack frame");
        let request: Value = serde_json::from_slice(&frame.body).unwrap();
        assert_eq!(request["method"], ACK);
        assert!(read_frame(&mut peer).await.unwrap().is_none());
    };
    let (result, ()) = tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        tokio::join!(prepared.reply(), serve)
    })
    .await
    .unwrap();
    assert_eq!(result, Err(CallError::Transport));
}

async fn send(stream: &mut TcpStream, request: &Frame, kind: FrameType, body: Vec<u8>) {
    let header = &request.header;
    let frame = Frame::build(
        kind,
        crate::control_flags(),
        header.channel,
        header.epoch,
        header.corr,
        body,
    )
    .unwrap();
    write_frame(stream, &frame).await.unwrap();
}

#[tokio::test]
async fn u6_mail_route_rejects_ambiguous_raw_responses_for_all_methods() {
    for (method, success) in METHODS {
        let result = serde_json::from_slice::<Value>(success).unwrap()["result"].clone();
        for ambiguous in [
            format!(r#"{{"result":null,"result":{result}}}"#),
            format!(r#"{{"error":{{"code":"caller_forbidden"}},"result":{result}}}"#),
            format!(r#"{{"result":{result},"error":null}}"#),
            format!(r#"[{result}]"#),
            r#"{"result":{"rows":[{"agent_id":"first","agent_id":"second"}]}}"#.into(),
            r#"{"metadata":1,"metadata":2,"result":{}}"#.into(),
            r#"{"error":{"code":"caller_forbidden"}}"#.into(),
        ] {
            assert_eq!(
                round_trip(method, DECLARED, ambiguous.as_bytes()).await,
                Err(CallError::Transport),
                "{method}: {ambiguous}"
            );
        }
    }
}
