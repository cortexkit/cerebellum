use super::*;
use crate::scope_watch::ControlAnswer;
use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
use tokio::sync::{mpsc, Notify};

const BYTES: &[u8] = &[0, 1, 2, 3];

struct Capture {
    stamp: ScopeStamp,
    handle: String,
}

impl Capture {
    fn new(planes: &Planes, agent: Option<&str>) -> Self {
        let stamp = ScopeStamp::new(
            Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            agent.unwrap_or("local"),
            1,
            ScopeKind::Head,
        )
        .with_owner_authorized(true)
        .with_attributes(ScopeAttributes::new().with_agent_id(agent.map(str::to_owned)));
        let facts = facts("prefrontal").with_scope(Some(stamp.clone()));
        let mut reply = json!({"image":{"mime":"image/png","data_b64":"AAECAw=="}});
        planes
            .scopes
            .note_bind(&stamp, Some(&facts.identity.conversation_key));
        crate::image_handles::mint_reply(planes, &facts, ReplyPlane::OwnBrowser, &mut reply);
        Self {
            stamp,
            handle: reply["image_handle"].as_str().unwrap().to_owned(),
        }
    }

    fn request(&self, planes: &Planes, handle: &str) -> Frame {
        let broker = AcceptedBindFacts::from_bind(
            &subc_protocol::BindIdentity::new("test", "image-broker"),
            Some(Principal::Reserved {
                module_id: "broca".into(),
            }),
            None,
            None,
            &RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
        );
        planes.routes.insert(2, 1, broker);
        Frame::build(
            FrameType::Request,
            crate::control_flags(),
            2,
            1,
            1,
            serde_json::to_vec(&json!({"method":"image.resolve","params":{
                "scope":{"owner":self.stamp.owner,"ref":self.stamp.scope_ref,"scope_epoch":1},
                "handle":handle,
            }}))
            .unwrap(),
        )
        .unwrap()
    }

    async fn describe(&self, planes: &Planes, requests: &mut mpsc::Receiver<Frame>) {
        let request = receive(requests).await;
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["op"], "scope.describe");
        assert!(planes.scopes.control.deliver(
            request.header.corr,
            ControlAnswer::Response(json!({
                "op":"scope.describe", "status":"live", "scope_epoch":1,
                "daemon_incarnation":"test", "owner_synced":true, "owner_configured":true,
                "scope":self.stamp,
            })),
        ));
    }

    async fn resolve(&self, planes: &Planes, requests: &mut mpsc::Receiver<Frame>) -> Frame {
        let (writer, mut replies) = mpsc::channel(1);
        let request = self.request(planes, &self.handle);
        let (result, ()) = tokio::join!(
            crate::handle_route_request(request, &writer, planes),
            self.describe(planes, requests),
        );
        result.unwrap();
        receive(&mut replies).await
    }

    async fn unknown_handle(&self, planes: &Planes) -> Frame {
        let (writer, mut replies) = mpsc::channel(1);
        let request = self.request(planes, "unknown");
        crate::handle_route_request(request, &writer, planes)
            .await
            .unwrap();
        receive(&mut replies).await
    }
}

async fn receive(frames: &mut mpsc::Receiver<Frame>) -> Frame {
    tokio::time::timeout(Duration::from_secs(5), frames.recv())
        .await
        .expect("expected a frame, but the queue stayed empty")
        .unwrap()
}

async fn publish_cut(door: &Arc<FakeDoor>) {
    let source = planes(door);
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
        .await;
    let prepared = call(&source, "agent_data.prepare", params()).await;
    assert_eq!(prepared["items"].as_array().unwrap().len(), 1);
    call(&source, "agent_data.export", params()).await;
    seal(door, CUT, &prepared);
}

fn assert_image(reply: Frame) {
    assert_eq!(reply.header.ty, FrameType::Response);
    assert!(reply.header.flags.is_binary(), "{:?}", reply.body);
    let head_len = u32::from_be_bytes(reply.body[..4].try_into().unwrap()) as usize;
    assert_eq!(&reply.body[4 + head_len..], BYTES);
}

fn assert_refusal(reply: Frame, unknown: &Frame) {
    assert_eq!(reply.header.ty, FrameType::Response);
    assert!(
        !reply.header.flags.is_binary(),
        "image.resolve returned screenshot bytes instead of image_unavailable"
    );
    assert_eq!(reply.header.encode(), unknown.header.encode());
    assert_eq!(reply.body, unknown.body);
}

fn scope_control(planes: &Planes) -> (mpsc::Sender<Frame>, mpsc::Receiver<Frame>) {
    let (writer, requests) = mpsc::channel(1);
    assert!(planes.scopes.control.connect(&writer));
    (writer, requests)
}

#[tokio::test]
async fn staged_import_refuses_only_its_own_images_until_activation_or_abort() {
    let door = Arc::new(FakeDoor::default());
    publish_cut(&door).await;
    for finish in ["agent_data.activate", "agent_data.abort"] {
        let scratch = Scratch::new();
        let receiver = durable_planes(&scratch, &door);
        let (_control, mut requests) = scope_control(&receiver);
        let capture = Capture::new(&receiver, Some(AGENT));
        let other = Capture::new(&receiver, Some("other-agent"));
        let unknown = capture.unknown_handle(&receiver).await;
        assert_image(capture.resolve(&receiver, &mut requests).await);

        call(&receiver, "agent_data.import", params()).await;
        assert_refusal(capture.resolve(&receiver, &mut requests).await, &unknown);
        assert_image(other.resolve(&receiver, &mut requests).await);

        call(&receiver, finish, params()).await;
        assert_image(capture.resolve(&receiver, &mut requests).await);
    }
}

#[tokio::test]
async fn unreadable_move_checkpoint_refuses_only_agent_owned_images() {
    let scratch = Scratch::new();
    let receiver = durable_planes(&scratch, &Arc::new(FakeDoor::default()));
    let (_control, mut requests) = scope_control(&receiver);
    let capture = Capture::new(&receiver, Some(AGENT));
    let local = Capture::new(&receiver, None);
    let unknown = capture.unknown_handle(&receiver).await;
    assert_image(capture.resolve(&receiver, &mut requests).await);

    std::fs::write(
        receiver
            .agent_data
            .checkpoint_path_for_test()
            .as_ref()
            .unwrap(),
        b"not JSON",
    )
    .unwrap();
    assert_eq!(
        op_refusal(&receiver, Op::Status).await.code,
        RefusalCode::Unavailable
    );
    assert_refusal(capture.resolve(&receiver, &mut requests).await, &unknown);
    assert_image(local.resolve(&receiver, &mut requests).await);
}

#[tokio::test]
async fn an_import_staged_while_an_image_waits_for_egress_refuses_its_bytes() {
    let door = Arc::new(FakeDoor::default());
    publish_cut(&door).await;
    let receiver = planes(&door);
    let (writer, mut replies) = mpsc::channel(1);
    let (_control, mut requests) = scope_control(&receiver);
    let capture = Capture::new(&receiver, Some(AGENT));
    let unknown = capture.unknown_handle(&receiver).await;
    // Occupy the outbound slot so the reply has to wait after scope verification.
    writer
        .try_send(Frame::build(FrameType::Ping, crate::control_flags(), 0, 0, 0, vec![]).unwrap())
        .unwrap();

    let arrived = Arc::new(Notify::new());
    *receiver
        .egress_deadlines
        .stored_test_barrier
        .lock()
        .unwrap() = Some(Arc::new({
        let arrived = Arc::clone(&arrived);
        move |rebuilding| {
            assert!(!rebuilding);
            arrived.notify_one();
            Box::pin(async {})
        }
    }));
    let request = capture.request(&receiver, &capture.handle);
    crate::handle_frame_for_test(request, &writer, &receiver)
        .await
        .unwrap();
    capture.describe(&receiver, &mut requests).await;
    tokio::time::timeout(Duration::from_secs(5), arrived.notified())
        .await
        .unwrap();

    call(&receiver, "agent_data.import", params()).await;
    assert_eq!(receive(&mut replies).await.header.ty, FrameType::Ping);
    assert_refusal(receive(&mut replies).await, &unknown);
}
