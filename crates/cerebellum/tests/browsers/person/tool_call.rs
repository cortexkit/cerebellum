use super::{json, mpsc, Fixture, Frame, Ordering, Started, Value};
use crate::BrowserTestPlanes as _;

impl Fixture {
    /// Send one tool call on `channel`, its site cards answered `decision`,
    /// without waiting for its reply.
    pub(crate) fn start(&self, channel: u16, args: Value, decision: &str) -> Started {
        self.start_with_pin(channel, args, decision, None)
    }

    pub(super) fn start_with_pin(
        &self,
        channel: u16,
        args: Value,
        decision: &str,
        pin: Option<&str>,
    ) -> Started {
        *self.site.decision.lock().unwrap() = decision.into();
        let corr = self.corr.fetch_add(1, Ordering::Relaxed);
        let frame = tool_frame_with_pin(channel, corr, args, pin);
        let registration = self
            .planes
            .test_cancellations()
            .register((channel, 1, corr));
        let (writer, replies) = mpsc::channel(16);
        let planes = self.planes.clone();
        let arrival = crate::browser_queue::arrive(&frame, &planes);
        // The consent desk needs an in-flight guard while the tool call waits
        // for an answer, just as it would under the real frame loop.
        let task = tokio::spawn(crate::computer_grants::tests::with_live(async move {
            let _registration = registration;
            crate::browser_queue::scope(
                arrival,
                crate::handle_route_request(frame, &writer, &planes),
            )
            .await
            .unwrap();
        }));
        Started {
            corr,
            replies,
            task,
        }
    }
}

pub(super) fn tool_frame(channel: u16, corr: u64, args: Value) -> Frame {
    tool_frame_with_pin(channel, corr, args, None)
}

fn tool_frame_with_pin(channel: u16, corr: u64, args: Value, pin: Option<&str>) -> Frame {
    let mut request = json!({"name":"browser_use","arguments":args});
    if let Some(pin) = pin {
        request["schema_pin"] = json!(pin);
    }
    Frame::build(
        subc_protocol::FrameType::Request,
        subc_protocol::Flags::new(false, subc_protocol::Priority::Interactive, false),
        channel,
        1,
        corr,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap()
}
