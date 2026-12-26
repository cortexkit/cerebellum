//! The supervisor runs this test in its own process because the SDK takes the inherited pipe only once per process.

#[path = "../../../../../../cerebellum-windows/tests/support/daemon_policy_wire.rs"]
mod wire;

use super::{bind, Fresh};
use crate::app_state::source::{OpenAppError, WindowsLaunchGate, WindowsResumeFailure};
use crate::platform::windows::launch::reap::{pending_reap_count, ReapQueue};
use cerebellum_windows::{LaunchSupport, RegistrationHandoff};
use std::cell::Cell;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use subc_protocol::manifest::ModuleManifest;
use subc_protocol::{FrameType, ModuleHelloBody, PROTOCOL_VERSION};
use tokio::sync::mpsc;
use wire::{
    envelope, frame, launch_request, marker, send, CHECKED, FINISH, HELLO_CORR, LIMIT, MODULE_ID,
    PAIR_READY,
};

#[derive(Default)]
struct Gate {
    image_refusals: Cell<u32>,
    resumes: Cell<u32>,
}

impl WindowsLaunchGate for Gate {
    fn refuse_image(&self) {
        self.image_refusals.set(self.image_refusals.get() + 1);
    }

    fn resume(
        &self,
        native: &mut dyn FnMut() -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        self.resumes.set(self.resumes.get() + 1);
        Some(native())
    }
}

#[test]
#[ignore = "ci: needs the separate daemon-policy fixture supervisor and inherited SDK pipe"]
fn windows_daemon_policy_refuses_mapped_image_before_resume() {
    let path =
        PathBuf::from(std::env::var_os(wire::CONNECTION_ENV).expect("isolated connection file"));
    let fixture =
        PathBuf::from(std::env::var_os(wire::FIXTURE_ENV).expect("isolated fixture directory"));
    let info = subc_transport::connection_file::read(path).expect("read isolated connection file");
    assert!(subc_os::supervised());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(LIMIT, async {
                let handoff = RegistrationHandoff::take_before_any_spawn()
                    .unwrap()
                    .expect("adopt the inherited fixture pipe");
                let (reader, mut writer) = handoff
                    .authenticate(&info, LIMIT, HELLO_CORR)
                    .await
                    .unwrap_or_else(|_| panic!("authenticate the isolated fixture pipe"));
                let hello = ModuleHelloBody {
                    manifest: ModuleManifest::builder(MODULE_ID, "0.0.0").build(),
                    protocol_ver: PROTOCOL_VERSION,
                    control_ops: None,
                    launch_nonce: None,
                    module_capabilities: None,
                    resume_token: None,
                };
                send(
                    &mut writer,
                    frame(
                        FrameType::Hello,
                        HELLO_CORR,
                        serde_json::to_vec(&hello).unwrap(),
                    ),
                )
                .await;
                let replies = reader.launch_replies();
                let (ack, reader) = reader.read_one().await;
                assert_eq!(
                    envelope(&ack.unwrap().unwrap()),
                    (FrameType::HelloAck, 0, 0, HELLO_CORR)
                );
                assert_eq!(replies.support(), LaunchSupport::Ready);

                let fresh = Fresh::mapping_fixture(fixture.join(wire::EXPECTED_IMAGE));
                let (frames, mut outgoing) = mpsc::channel(64);
                let sent = replies
                    .reserve_create(&frames, launch_request(&fixture))
                    .unwrap()
                    .handoff(|| Ok::<_, ()>(()))
                    .unwrap()
                    .unwrap();
                send(&mut writer, outgoing.try_recv().unwrap()).await;
                let (ready, reader) = reader.read_one().await;
                assert_eq!(
                    envelope(&ready.unwrap().unwrap()),
                    (FrameType::Request, 0, 0, PAIR_READY)
                );
                let app = sent
                    .receive(Duration::ZERO)
                    .unwrap()
                    .expect("take the SDK-owned pair");
                assert_eq!(app.launch_id(), wire::LAUNCH_ID);

                let gate = Gate::default();
                let cleanup = Cell::new(None);
                let queue = ReapQueue::default();
                let bound = bind(app, sent, queue.reserve().unwrap(), |exit| {
                    assert_eq!(cleanup.replace(Some(exit)), None, "one cleanup result");
                })
                .expect("bind the native process and initial thread");
                let result = bound.check_policy_and_resume(&fresh, Instant::now() + LIMIT, &gate);
                assert!(
                    matches!(result, Err(OpenAppError::IdentityMismatch)),
                    "refuse the mapped image, not another launch policy"
                );
                assert_eq!(gate.image_refusals.get(), 1);
                assert_eq!(gate.resumes.get(), 0);
                assert_eq!(cleanup.get(), Some(true), "the guard confirmed exit");
                assert_eq!(
                    pending_reap_count(),
                    0,
                    "confirmed cleanup did not enter the reap queue"
                );

                let settled = outgoing
                    .try_recv()
                    .expect("guard queued terminated settlement");
                assert!(
                    outgoing.is_empty(),
                    "the guard queued exactly one settlement"
                );
                send(&mut writer, settled).await;
                send(&mut writer, marker(CHECKED)).await;
                let (finish, _reader) = reader.read_one().await;
                assert_eq!(
                    envelope(&finish.unwrap().unwrap()),
                    (FrameType::Request, 0, 0, FINISH)
                );
            })
            .await
            .expect("finish the isolated native policy test");
        });
}
