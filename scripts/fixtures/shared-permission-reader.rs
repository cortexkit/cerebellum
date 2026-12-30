//! Compiled into a temporary copy of each version's permission tests by
//! test-shared-permission-undo.py. Only the test supervisor supplies paths.
use super::*;

async fn both(desk: &Desk) -> (bool, usize) {
    (desk.allows(SITE, COMPOSE), emails(desk).await)
}

fn stop(scratch: &std::path::Path) -> ! {
    std::fs::write(scratch.join("at-barrier"), b"waiting").unwrap();
    std::thread::sleep(Duration::from_secs(30));
    panic!("expected a stop");
}

#[tokio::test(start_paused = true)]
async fn check_mark() {
    let phase = std::env::var("PHASE").unwrap();
    let phase = phase.as_str();
    let root = PathBuf::from(std::env::var_os("REPLAY_ROOT").unwrap());
    assert!(root.is_absolute() && root.join("this-is-a-test").is_file());
    let mut desk = Desk::new();
    desk.module = root.join("cerebellum");
    let enabled = (true, 1);
    let paused = (false, 0);
    if phase == "seed" {
        assert!(!desk.module.exists());
        cerebellum_core::private_fs::create_dir_all(&desk.module.join("journal")).unwrap();
    } else {
        assert!(desk.file().is_file());
    }
    if phase == "kill-read" {
        desk.reopen(|_| stop(&root));
        unreachable!();
    }
    if matches!(phase, "kill-saved" | "no-mark") {
        desk.time_machine
            .proven_at_start
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
    desk.restart();
    assert!(desk.devices.calls.lock().unwrap().is_empty());
    let before = both(&desk).await;
    if phase == "kill-saved" {
        assert_eq!(before, paused);
        assert!(!desk.mark().exists());
        stop(&root);
    }
    desk.devices.say(|book| {
        book["membership"] = json!("membership-one");
        if matches!(phase, "held" | "held-again" | "no-mark") {
            book["hold"] = json!("pending-recovery");
            book["membership"] = json!("membership-two");
        }
    });
    if phase == "seed" {
        desk.caught_up().await;
        desk.deliver(&website(1)).await.unwrap();
        desk.deliver(&email(2)).await.unwrap();
        std::fs::write(
            root.join("old-question"),
            desk.devices.last_question().unwrap(),
        )
        .unwrap();
    }
    desk.hear().await;
    let first = both(&desk).await;
    desk.outbox(true).await;
    let ask = desk.devices.calls_of(carrier::RESYNC);
    let ack = ask.iter().any(|q| q["hold"] == "pending-recovery");
    let after = both(&desk).await;
    println!(
        "observed {} {phase} before={before:?} first={first:?} outbox={after:?} requests={} ack={ack}",
        env!("CARGO_PKG_VERSION"),
        ask.len()
    );
    match phase {
        "seed" => assert_eq!((before, first, after), (paused, enabled, enabled)),
        "legacy" => assert_eq!((before, first, after), (enabled, enabled, enabled)),
        "warm" => {
            assert_eq!((before, first, after), (paused, enabled, enabled));
            assert!(ask.is_empty());
        }
        "no-mark" => {
            assert_eq!([before, first, after], [paused; 3]);
            assert!(!ack && !desk.mark().exists());
        }
        "change" | "held" | "held-again" | "ordinary-undo" => {
            assert_eq!([before, first, after], [paused; 3]);
            assert_eq!(ask.len(), 1);
            assert!(!ack);
            let stale = std::fs::read_to_string(root.join("old-question")).unwrap();
            assert_ne!(ask[0]["request"], stale);
            desk.grants
                .shared_caught_up(1, Some(FLEET), Some(&stale))
                .await
                .unwrap();
            assert_eq!(both(&desk).await, paused);
            if matches!(phase, "change" | "ordinary-undo") {
                desk.answered(FLEET).await;
                assert_eq!(both(&desk).await, enabled);
            }
            if phase == "change" {
                assert!(std::fs::read_to_string(desk.mark())
                    .unwrap()
                    .contains(" v2:"));
            }
        }
        _ => panic!("unknown phase"),
    }
}
