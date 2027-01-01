use super::*;
use crate::agent_data::waiting::{decode, Unread, Waiting};

const AGENT: &str = "agent_0000000000000042";
const OTHER: &str = "agent_0000000000000099";

fn pending(agent: &str) -> Value {
    json!({"agent_id":agent,"cut_id":"11223344556677889900aabbccddeeff","since_ms":690,"waiting":true})
}

fn settled(agent: &str) -> Value {
    json!({"agent_id":agent,"waiting":false})
}

#[test]
fn entorhinal_samples_decode_to_their_typed_answers() {
    assert_eq!(
        decode(AGENT, &pending(AGENT)),
        Ok(Waiting::Pending {
            cut_id: "11223344556677889900aabbccddeeff".into(),
            since_ms: Some(690),
        })
    );
    assert_eq!(decode(AGENT, &settled(AGENT)), Ok(Waiting::NotWaiting));
    assert_eq!(decode(OTHER, &settled(OTHER)), Ok(Waiting::NotWaiting));
    assert_eq!(decode(AGENT, &settled(OTHER)), Err(Unread::OtherAgent));
    assert_eq!(
        decode(AGENT, &json!({"agent_id":AGENT,"waiting":true})),
        Err(Unread::Malformed)
    );
    assert_eq!(
        decode(
            AGENT,
            &json!({"agent_id":AGENT,"waiting":true,"cut_id":"11223344556677889900aabbccddeeff"})
        ),
        Ok(Waiting::Pending {
            cut_id: "11223344556677889900aabbccddeeff".into(),
            since_ms: None,
        })
    );
}
