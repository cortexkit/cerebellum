use cerebellum_chrome::for_tests::admission_socket::{
    bind_with_test_verifier, connect, PrivateDirectory, ReleaseOnDrop,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HANG_GUARD: Duration = Duration::from_secs(3);

#[test]
fn subc_eof_finishes_teardown_and_runtime_drop_with_a_stalled_verifier() {
    use crate::{
        serve_until_disconnect, Flags, FrameType, HealthConfig, HealthState, JournalPersistence,
        ModuleConfig, Planes, Priority, DEFAULT_MODULE_ID,
    };
    use std::sync::mpsc::TryRecvError;
    use tokio::sync::oneshot;

    let release = ReleaseOnDrop::default();
    let pause = release.0.clone();
    let (entered_tx, entered_rx) = oneshot::channel();
    let entered_tx = Mutex::new(Some(entered_tx));
    let (verified_tx, verified_rx) = std::sync::mpsc::channel();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (eof_tx, eof_rx) = oneshot::channel();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let module = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let config = ModuleConfig {
                connection_file_path: PathBuf::new(),
                module_id: DEFAULT_MODULE_ID.into(),
                health: HealthConfig::default(),
                agent_cursor: false,
                browser: crate::browser_choice::BrowserSettings::default(),
            };
            let planes = Planes::with_browser_config_journaling(
                Arc::new(HealthState::with_config(config.health)),
                None,
                JournalPersistence::Isolated,
            );
            let directory = PrivateDirectory::create();
            let path = directory.socket_path();
            let listener =
                bind_with_test_verifier(planes.user_browser.clone(), path.clone(), move || {
                    entered_tx.lock().unwrap().take().unwrap().send(()).unwrap();
                    pause.wait();
                    let _ = verified_tx.send(());
                })
                .unwrap();
            let _client = connect(&path).await;

            let (mut daemon, module) = tokio::io::duplex(64 * 1024);
            let (mut read, write) = tokio::io::split(module);
            let peer = async move {
                let hello = subc_transport::read_frame(&mut daemon)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(hello.header.ty, FrameType::Hello);
                let ack = crate::Frame::build_with_version(
                    crate::PROTOCOL_VERSION,
                    FrameType::HelloAck,
                    Flags::new(false, Priority::Passive, false),
                    0,
                    0,
                    hello.header.corr,
                    serde_json::to_vec(&serde_json::json!({
                        "negotiated_ver": crate::PROTOCOL_VERSION,
                        "subc_ops": [],
                        "subc_capabilities": [],
                    }))
                    .unwrap(),
                )
                .unwrap();
                subc_transport::write_frame(&mut daemon, &ack)
                    .await
                    .unwrap();
                entered_rx.await.unwrap();
                ready_tx.send(()).unwrap();
                eof_rx.await.unwrap();
                drop(daemon);
            };
            // Drive the same framed EOF and shutdown teardown as the module,
            // then drop the listener before dropping the runtime as main does.
            let (result, ()) = tokio::join!(
                serve_until_disconnect(&mut read, write, &config, planes, None, None),
                peer,
            );
            result.unwrap();
            drop(listener);
            assert!(!path.exists(), "shutdown left the listener path behind");
        });
        drop(runtime);
        let _ = finished_tx.send(());
    });

    ready_rx
        .recv_timeout(HANG_GUARD)
        .expect("the verifier did not start");
    eof_tx.send(()).unwrap();
    finished_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("SUBC EOF and runtime drop must not wait for the stalled verifier");
    assert_eq!(
        verified_rx.try_recv(),
        Err(TryRecvError::Empty),
        "the verifier must still be stalled after runtime drop"
    );
    release.0.release();
    verified_rx.recv_timeout(HANG_GUARD).unwrap();
    module.join().unwrap();
}
