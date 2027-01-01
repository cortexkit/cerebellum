use super::*;
use subc_protocol::claim::{Claim, ClaimPresentReply, ClaimPresentRequest};

pub(crate) const AUTHENTICATE_CUTOFF: Duration = AUTH_DEADLINE;

pub(crate) async fn request(
    catalog: &DaemonCatalog,
    open_body: Vec<u8>,
    bearer: &str,
    method: &'static str,
    params: &Value,
) -> Result<Value, CallError> {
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
        serde_json::to_vec(&ClaimPresentRequest::new(Claim::new(bearer))).unwrap(),
    )
    .unwrap();
    write_frame(&mut stream, &present).await.unwrap();
    let reply = receive(&mut stream, 0, 0, 1).await.unwrap();
    assert_eq!(reply.header.ty, FrameType::Response);
    serde_json::from_slice::<ClaimPresentReply>(&reply.body).unwrap();
    let mut route = DaemonRoute::open(stream, open_body).await.unwrap();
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
}
