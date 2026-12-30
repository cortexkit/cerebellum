//! Foreground badge transport and arrival for synthetic keystrokes.

use super::super::app_use::LiveAppUse;
use super::support::HANG_GUARD;
use crate as cerebellum;
use cerebellum_core::config::AppUse;
use cerebellum_desktop::for_tests::{app_use::LiveAppUseFixture, root::ComputerPlaneFixture};
use support::computer::granted_management;

include!("../../../tests/it/support/synthetic_fixture.rs");

#[tokio::test]
async fn cursor_successful_type_and_keys_replies_and_posts_are_identical_when_pipe_dies() {
    use cerebellum::computer_capability::cursor::Coordinator;
    for (action, arguments) in [
        ("computer.type", type_request()),
        ("computer.keys", keys_request(&["return"])),
    ] {
        let management = granted_management().await;
        let clock = FakeClock::new();
        let mut replies = Vec::new();
        let mut posts = Vec::new();
        for mode in 0..3 {
            let shared = Shared::handle();
            let desk = focused_text_desk();
            desk.state().cursor_frame = Some([100.0, 60.0, 80.0, 20.0]);
            desk.state().cursor_visible = true;
            // Foreground mode: the on-screen badge is what is checked here.
            let base = plane_with(&shared)
                .with_app_state_source(desk.source())
                .with_app_use(LiveAppUse::approved_for_test(AppUse::Foreground));
            serve(
                &base,
                "computer.read_state",
                json!({"target":TARGET_BUNDLE_ID}),
                &management,
                &clock,
            )
            .await;
            let (cursor, mut receiver) = Coordinator::channel();
            let plane = if mode == 0 {
                base
            } else {
                base.with_cursor(cursor.clone())
            };
            let call = serve(&plane, action, arguments.clone(), &management, &clock);
            let reply = if mode == 2 {
                let (reply, ()) = tokio::join!(call, async {
                    tokio::time::timeout(HANG_GUARD, receiver.recv())
                        .await
                        .unwrap()
                        .unwrap();
                    cursor.shutdown();
                    drop(receiver);
                });
                reply
            } else {
                let reply = call.await;
                if mode == 1 {
                    tokio::time::timeout(HANG_GUARD, receiver.recv())
                        .await
                        .unwrap_or_else(|e| panic!("{action} mode {mode}: {e}; reply={reply}"))
                        .unwrap();
                }
                reply
            };
            assert!(
                !dispatched_calls(&shared).is_empty(),
                "{action} must reach the real serving dispatch entry point"
            );
            posts.push(dispatched_calls(&shared));
            replies.push(serde_json::to_vec(&reply).unwrap());
        }
        assert_eq!(replies[0], replies[1], "{action}");
        assert_eq!(replies[0], replies[2], "{action}");
        assert_eq!(posts[0], posts[1], "{action}");
        assert_eq!(posts[0], posts[2], "{action}");
    }
}

/// A keystroke action that draws its badge on the focused element posts once
/// the badge is there, so the text or keys appear with it rather than ahead
/// of it. Time the post against the glide duration in the picture line.
/// Use running Tokio time: a paused single-thread runtime can advance the
/// clock to the audit timeout while the native journal writer is still working.
async fn posted_when_the_badge_arrives(action: &str, arguments: Value) {
    use cerebellum::computer_capability::cursor::Coordinator;
    let management = granted_management().await;
    let clock = FakeClock::new();
    let shared = Shared::handle();
    let desk = focused_text_desk();
    {
        let mut state = desk.state();
        state.cursor_frame = Some([100.0, 60.0, 80.0, 20.0]);
        state.cursor_visible = true;
        // Keep the window's bounds independent of the field as focus moves.
        // The generic frame fallback would otherwise make the window field-sized.
        state.cursor_frames.insert(1, [0.0, 0.0, 1000.0, 800.0]);
        state.cursor_windows.extend([(1, 1), (2, 1)]);
        state.focused_cursor_window = Some(1);
    }
    let (cursor, mut pictures) = Coordinator::channel();
    // Foreground mode: the on-screen badge is what is checked here.
    let plane = plane_with(&shared)
        .with_app_state_source(desk.source())
        .with_app_use(LiveAppUse::approved_for_test(AppUse::Foreground))
        .with_cursor(cursor);
    serve(
        &plane,
        "computer.read_state",
        json!({"target": TARGET_BUNDLE_ID}),
        &management,
        &clock,
    )
    .await;
    // The read's picture: the badge appears on the focused field.
    pictures.recv().await.expect("the pipe stays open");
    // The field moved since, so the badge has somewhere to go.
    desk.state().cursor_frame = Some([500.0, 400.0, 80.0, 20.0]);
    let start = tokio::time::Instant::now();
    let reply = serve(&plane, action, arguments, &management, &clock).await;
    assert!(!dispatched_calls(&shared).is_empty(), "{action}: {reply}");
    let picture = pictures
        .recv()
        .await
        .expect("the pipe stays open")
        .picture()
        .expect("a picture");
    assert!(
        !picture.resting,
        "{action}: the badge aims at the focused element"
    );
    assert_eq!(
        picture.motion.style,
        cerebellum_computer::cursor::MotionStyle::Glide,
        "{action}"
    );
    assert!(
        picture.motion.duration_ms > 0.0,
        "{action}: the badge moves"
    );
    let arrival = start + std::time::Duration::from_secs_f64(picture.motion.duration_ms / 1000.0);
    let posted = shared.lock().unwrap().posted_at.clone();
    assert_eq!(posted.len(), 1, "{action}");
    assert!(
        posted[0] >= arrival,
        "{action}: posted {:?} after it was asked for, before the badge's {} ms",
        posted[0] - start,
        picture.motion.duration_ms
    );
}

#[tokio::test]
async fn typing_is_posted_when_the_badge_reaches_the_focused_field() {
    posted_when_the_badge_arrives("computer.type", type_request()).await;
}

#[tokio::test]
async fn keys_are_posted_when_the_badge_reaches_the_focused_element() {
    posted_when_the_badge_arrives("computer.keys", keys_request(&["return"])).await;
}
