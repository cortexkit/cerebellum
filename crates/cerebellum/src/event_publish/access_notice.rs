use async_nats::{header::NATS_MESSAGE_ID, HeaderMap};
use cortexkit_bus_trait::ContentDigest;

use super::{Failure, Kind};

impl Kind {
    pub(super) fn access_notice_headers(
        &self,
        message_id: &str,
        body: &[u8],
    ) -> Result<Option<HeaderMap>, Failure> {
        let Self::AbilityAccessChanged { agent_id, ability } = self else {
            return Ok(None);
        };
        if body.len() > 4096
            || agent_id.chars().any(char::is_control)
            || ability.chars().any(char::is_control)
        {
            return Err(Failure::Unavailable);
        }

        let mut headers = HeaderMap::new();
        headers.insert(NATS_MESSAGE_ID, message_id);
        headers.insert(
            "Ck-Content-Digest",
            ContentDigest::of_bytes(body).to_string(),
        );
        headers.insert("agent", agent_id.as_str());
        headers.insert("ability", ability.as_str());
        Ok(Some(headers))
    }
}
