//! Notes changes its selection while the reader examines the shown field.

use tokio::sync::{Mutex, MutexGuard};

static NOTES: Mutex<()> = Mutex::const_new(());

async fn notes_field_turn() -> MutexGuard<'static, ()> {
    NOTES.lock().await
}

pub async fn try_notes_field_turn(end: tokio::time::Instant) -> Option<MutexGuard<'static, ()>> {
    tokio::time::timeout_at(end, notes_field_turn()).await.ok()
}

pub(super) async fn turn_for_action(
    capability: super::Servable,
    resolved_app: &str,
) -> Option<MutexGuard<'static, ()>> {
    if resolved_app.eq_ignore_ascii_case("com.apple.Notes")
        && !matches!(
            capability.served(),
            super::Served::ReadState | super::Served::ListApps | super::Served::Wait
        )
    {
        Some(notes_field_turn().await)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn notes_field_and_desktop_typing_share_the_notes_turn() {
        let typing = crate::runtime::servable::servable("computer.type").unwrap();
        let read = notes_field_turn().await;
        assert!(turn_for_action(typing, "com.apple.calculator")
            .await
            .is_none());
        let typing_turn = turn_for_action(typing, "com.apple.notes");
        tokio::pin!(typing_turn);
        assert!(
            std::future::poll_fn(|cx| {
                use std::{future::Future, task::Poll};
                Poll::Ready(typing_turn.as_mut().poll(cx).is_pending())
            })
            .await
        );
        drop(read);
        let typing_turn = typing_turn.await.unwrap();
        assert!(try_notes_field_turn(tokio::time::Instant::now())
            .await
            .is_none());
        drop(typing_turn);
        assert!(try_notes_field_turn(tokio::time::Instant::now())
            .await
            .is_some());
    }
}
