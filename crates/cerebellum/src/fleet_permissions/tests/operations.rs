//! What the signed records must never show.

use super::*;

pub(crate) fn permission(number: u64) -> Vec<u8> {
    Permission::new(number, vec![site(CEDAR, EXAMPLE, "browse")]).sign()
}

/// Nothing that this program says about a problem names a site, a Fonso or a
/// part of a record.
#[tokio::test]
async fn no_debug_output_shows_a_record() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let shown = format!("{:?}", desk.grants);
    for secret in [CEDAR, "example.com", &id(1), HERE] {
        assert!(!shown.contains(secret), "{shown}");
    }
}
