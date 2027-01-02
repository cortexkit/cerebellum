use super::{
    CachedReply, CallRecords, Inner, Key, KeyParts, RetainedReply, CACHE_MAX_BYTES,
    CACHE_MAX_REPLIES,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use flate2::{read::DeflateDecoder, write::DeflateEncoder, Compression};
use std::borrow::Cow;
use std::io::{Read as _, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

const PACK_ABOVE: usize = 4 * 1024;
const WAITING_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub(super) enum Packing {
    #[default]
    Raw,
    Waiting(Option<Arc<AtomicBool>>),
    Picture,
    Deflated,
    DeflatedPicture,
}

impl Packing {
    pub(super) fn unpack<'a>(&self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
        match self {
            Self::Raw | Self::Waiting(_) => Cow::Borrowed(bytes),
            Self::Picture => Cow::Owned(restore_pictures(bytes)),
            Self::Deflated | Self::DeflatedPicture => {
                let mut inflated = Vec::new();
                DeflateDecoder::new(bytes)
                    .read_to_end(&mut inflated)
                    .expect("a privately packed reply must inflate");
                if matches!(self, Self::DeflatedPicture) {
                    Cow::Owned(restore_pictures(&inflated))
                } else {
                    Cow::Owned(inflated)
                }
            }
        }
    }

    fn ready(&self) -> bool {
        matches!(self, Self::Waiting(gate) if gate.as_ref().is_none_or(|gate| gate.load(Ordering::Acquire)))
    }

    pub(super) fn pending(wire_len: usize, body: &serde_json::Value) -> Self {
        if wire_len > PACK_ABOVE
            || body["image"]["data_b64"].is_string()
            || body["structuredContent"]["image"]["data_b64"].is_string()
            || body["content"].as_array().is_some_and(|parts| {
                parts
                    .iter()
                    .any(|part| part["type"] == "image" && part["data"].is_string())
            })
        {
            Self::Waiting(None)
        } else {
            Self::Raw
        }
    }

    pub(super) fn delay_until(&mut self, ready: Option<Arc<AtomicBool>>) {
        if let Self::Waiting(gate) = self {
            *gate = ready;
        }
    }

    pub(super) fn gate(&self) -> Option<Arc<AtomicBool>> {
        if let Self::Waiting(gate) = self {
            gate.clone()
        } else {
            None
        }
    }
}

/// A pending body's gate is opened when its delivery path leaves the writer.
/// Dropping that path without a send also opens it: nothing can be delayed then.
pub(crate) struct PackAfterHandoff {
    pub(super) ready: Arc<AtomicBool>,
    records: Arc<CallRecords>,
}

impl PackAfterHandoff {
    pub(crate) fn new(records: &Arc<CallRecords>) -> Self {
        Self {
            ready: Arc::default(),
            records: Arc::clone(records),
        }
    }
}

impl Drop for PackAfterHandoff {
    fn drop(&mut self) {
        self.ready.store(true, Ordering::Release);
        self.records.pack_wake.notify_one();
    }
}

fn pack(bytes: &[u8]) -> (Packing, Option<Vec<u8>>) {
    let pictures = strip_pictures(bytes);
    let content = pictures.as_deref().unwrap_or(bytes);
    if bytes.len() > PACK_ABOVE {
        let mut compressor = DeflateEncoder::new(Vec::new(), Compression::fast());
        if let Ok(mut deflated) = compressor
            .write_all(content)
            .and_then(|()| compressor.finish())
        {
            if deflated.len() < content.len() {
                deflated.shrink_to_fit();
                let packing = if pictures.is_some() {
                    Packing::DeflatedPicture
                } else {
                    Packing::Deflated
                };
                return (packing, Some(deflated));
            }
        }
    }
    match pictures {
        Some(mut binary) => {
            binary.shrink_to_fit();
            (Packing::Picture, Some(binary))
        }
        None => (Packing::Raw, None),
    }
}

// Store literal wire bytes around each picture, not a parsed and reserialized
// object. In a content envelope both the image part and `data_b64` may occur.
// Only canonical unescaped strings can be replaced without changing wire bytes.
fn strip_pictures(body: &[u8]) -> Option<Vec<u8>> {
    let mut packed = Vec::new();
    let mut offset = 0;
    let mut cursor = 0;
    let mut picture_value = false;
    while let Some(quote) = body.get(cursor..)?.iter().position(|&b| b == b'"') {
        let start = cursor + quote + 1;
        let mut end = start;
        while let Some(&byte) = body.get(end) {
            match byte {
                b'"' => break,
                b'\\' => end += 2,
                _ => end += 1,
            }
        }
        if end >= body.len() {
            break;
        }
        let string = &body[start..end];
        if picture_value && quote == 0 {
            if let Ok(binary) = STANDARD.decode(string) {
                if !binary.is_empty() && STANDARD.encode(&binary).as_bytes() == string {
                    append_segment(&mut packed, &body[offset..start]);
                    append_segment(&mut packed, &binary);
                    offset = end;
                }
            }
        }
        cursor = end + 1;
        picture_value = false;
        if matches!(string, b"data_b64" | b"data") {
            while body.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                cursor += 1;
            }
            if body.get(cursor) == Some(&b':') {
                cursor += 1;
                while body.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                    cursor += 1;
                }
                picture_value = true;
            }
        }
    }
    if offset == 0 {
        return None;
    }
    append_segment(&mut packed, &body[offset..]);
    Some(packed)
}

fn append_segment(output: &mut Vec<u8>, bytes: &[u8]) {
    output.extend_from_slice(
        &u32::try_from(bytes.len())
            .expect("bounded reply")
            .to_le_bytes(),
    );
    output.extend_from_slice(bytes);
}

fn restore_pictures(mut body: &[u8]) -> Vec<u8> {
    let mut plaintext = Vec::new();
    let mut picture = false;
    while !body.is_empty() {
        let len = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
        let (part, remaining) = body[4..].split_at(len);
        if picture {
            plaintext.extend_from_slice(STANDARD.encode(part).as_bytes());
        } else {
            plaintext.extend_from_slice(part);
        }
        picture = !picture;
        body = remaining;
    }
    plaintext
}

#[derive(Debug, Default)]
pub(super) struct CacheBytes {
    packed: usize,
    waiting: usize,
    pub(super) wake: Arc<tokio::sync::Notify>,
}

impl CacheBytes {
    fn account(&mut self, reply: &CachedReply, add: bool) {
        let total = if reply.waiting() {
            &mut self.waiting
        } else {
            &mut self.packed
        };
        if add {
            *total += reply.0.frame.body.len();
        } else {
            *total -= reply.0.frame.body.len();
        }
    }
}

impl CachedReply {
    fn waiting(&self) -> bool {
        matches!(self.0.packing, Packing::Waiting(_))
    }

    fn packed(&self) -> Self {
        let (packing, bytes) = pack(&self.0.frame.body);
        Self(Arc::new(RetainedReply {
            frame: subc_protocol::Frame {
                header: self.0.frame.header,
                body: bytes.unwrap_or_else(|| self.0.frame.body.clone()),
            },
            packing,
            action: self.0.action.clone(),
            release: self.0.release.clone(),
            outcome: self.0.outcome.clone(),
            input_posted: self.0.input_posted,
            #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
            picture_text_original_len: self.0.picture_text_original_len,
        }))
    }
}

impl Inner {
    // Both byte budgets share the same age/count order. Replacing a body in
    // place (packing or changing a withheld reply) must not refresh its age.
    pub(super) fn set_cached(
        &mut self,
        key: &dyn KeyParts,
        reply: Option<CachedReply>,
        fresh: bool,
    ) {
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        let was_cached = entry.reply.is_some();
        if !was_cached && reply.is_none() {
            return;
        }
        if let Some(old) = &entry.reply {
            self.cached_bytes.account(old, false);
        }
        if let Some(new) = &reply {
            self.cached_bytes.account(new, true);
        }
        if reply.as_ref().is_some_and(|reply| reply.0.packing.ready())
            || (entry.reply.as_ref().is_some_and(CachedReply::waiting)
                && !reply.as_ref().is_some_and(CachedReply::waiting))
        {
            self.cached_bytes.wake.notify_one();
        }
        entry.reply = reply;
        if entry.reply.is_none() || fresh {
            if was_cached {
                let same = |cached: &Key| cached.parts() == key.parts();
                if self.cached.front().is_some_and(same) {
                    self.cached.pop_front();
                } else if let Some(position) = self.cached.iter().position(same) {
                    self.cached.remove(position);
                }
            }
            entry.cached_at = entry.reply.as_ref().map(|_| Instant::now());
            if entry.reply.is_some() {
                let (key, _) = self.entries.get_key_value(key).expect("the entry is there");
                self.cached.push_back(key.clone());
            }
        }
    }

    pub(super) fn rebuild_cache_bytes(&mut self) {
        self.cached_bytes.waiting = 0;
        self.cached_bytes.packed = 0;
        self.cached_bytes.wake.notify_one();
        for key in &self.cached {
            if let Some(reply) = self.entries.get(key).and_then(|entry| entry.reply.as_ref()) {
                self.cached_bytes.account(reply, true);
            }
        }
    }

    pub(super) fn trim_cached(&mut self) {
        while self.cached.len() > CACHE_MAX_REPLIES {
            if let Some(key) = self.cached.front().cloned() {
                self.set_cached(&key, None, false);
            }
        }
        for waiting in [true, false] {
            let over = |bytes: &CacheBytes| {
                if waiting {
                    bytes.waiting > WAITING_BYTES
                } else {
                    bytes.packed > CACHE_MAX_BYTES
                }
            };
            while over(&self.cached_bytes) {
                let key = self
                    .cached
                    .iter()
                    .find(|key| {
                        self.entries[*key]
                            .reply
                            .as_ref()
                            .is_some_and(|reply| reply.waiting() == waiting)
                    })
                    .cloned()
                    .expect("over-budget cache is nonempty");
                self.set_cached(&key, None, false);
            }
        }
    }
}

pub(crate) struct Packer(tokio::task::JoinHandle<()>);

impl Drop for Packer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl CallRecords {
    pub(crate) fn start_reply_packer(self: &Arc<Self>) -> Packer {
        let records = Arc::clone(self);
        Packer(tokio::spawn(async move {
            loop {
                records.pack_wake.notified().await;
                let records = Arc::clone(&records);
                if tokio::task::spawn_blocking(move || records.pack_ready_replies())
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }))
    }

    fn pack_ready_replies(&self) {
        loop {
            let next = {
                let inner = self.lock();
                inner.cached.iter().find_map(|key| {
                    let reply = inner.entries.get(key)?.reply.as_ref()?;
                    reply.waiting().then(|| (key.clone(), reply.clone()))
                })
            };
            let Some((key, original)) = next else {
                return;
            };
            if !original.0.packing.ready() {
                return;
            }
            let packed = original.packed();
            let mut inner = self.lock();
            if inner
                .entries
                .get(&key)
                .and_then(|entry| entry.reply.as_ref())
                .is_some_and(|reply| Arc::ptr_eq(&reply.0, &original.0))
            {
                CallRecords::expire_reply(&mut inner, &key);
                if inner.entries[&key].reply.is_some() {
                    inner.set_cached(&key, Some(packed), false);
                    inner.trim_cached();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::call_records::{Begin, DispatchEvidence, Settlement};
    use subc_protocol::{Flags, Frame, FrameType, Priority, PROTOCOL_VERSION};

    fn bytes(size: usize) -> Vec<u8> {
        let mut state = 0x9fe0_ba23_u32;
        (0..size)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect()
    }

    fn retain(
        records: &Arc<CallRecords>,
        key: &str,
        body: Vec<u8>,
    ) -> (Frame, Option<PackAfterHandoff>) {
        let frame = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Response,
            Flags::new(false, Priority::Interactive, false),
            1,
            1,
            7,
            body,
        )
        .unwrap();
        let Begin::Execute(ticket) = records.begin("principal", key, "conversation", 1) else {
            panic!("a new call should execute");
        };
        let mut settlement = Settlement::from_reply(
            &frame,
            DispatchEvidence {
                committed: true,
                ..Default::default()
            },
        );
        let gate = settlement.pack_after_handoff(records);
        records.settle(ticket, settlement, 2);
        (frame, gate)
    }

    fn replay(records: &CallRecords, key: &str) -> CachedReply {
        let Begin::Replay(reply) = records.begin("principal", key, "conversation", 3) else {
            panic!("the call's body should still be held");
        };
        reply
    }

    #[test]
    fn kept_replies_replay_exact_wire_bytes_before_and_after_packing() {
        let records = Arc::new(CallRecords::in_memory());
        let picture = STANDARD.encode(bytes(24 * 1024));
        let text = format!(
            "{{ \"text\" : \"{}\", \"outcome\":\"ok\" }}\n",
            "page text ".repeat(8192)
        );
        let image =
            format!("{{ \"image\": {{ \"data_b64\" : \"{picture}\" }}, \"outcome\":\"ok\" }}");
        let tiny_image = br#"{"image":{"data_b64":"Zm9v"},"outcome":"ok"}"#.to_vec();
        let small = br#"{ "outcome" : "ok" }"#.to_vec();
        for (key, body, waits) in [
            ("text", text.into_bytes(), true),
            ("picture", image.into_bytes(), true),
            ("tiny-picture", tiny_image, true),
            ("small", small, false),
            ("incompressible", bytes(8192), true),
        ] {
            let (frame, gate) = retain(&records, key, body);
            assert_eq!(gate.is_some(), waits);
            // The packer must not modify the body while the writer still owns
            // the handoff, even though a resend can already read it.
            records.pack_ready_replies();
            let before = replay(&records, key);
            assert_eq!(before.waiting(), waits);
            assert_eq!(before.readdressed(PROTOCOL_VERSION, 1, 1, 7), frame);
            drop(gate);
            records.pack_ready_replies();
            let after = replay(&records, key);
            assert_eq!(after.readdressed(PROTOCOL_VERSION, 1, 1, 7), frame);
            let kept = after.0.frame.body.len();
            eprintln!("{key}: {} -> {kept} body bytes", frame.body.len());
            match key {
                "text" => {
                    assert!(matches!(after.0.packing, Packing::Deflated) && kept < frame.body.len())
                }
                "picture" | "tiny-picture" => {
                    assert!(matches!(
                        after.0.packing,
                        Packing::Picture | Packing::DeflatedPicture
                    ));
                    if key == "picture" {
                        assert!(kept < frame.body.len());
                    }
                }
                _ => assert!(matches!(after.0.packing, Packing::Raw) && kept == frame.body.len()),
            }
        }
    }

    #[test]
    fn waiting_bodies_have_their_own_budget_and_pack_in_order() {
        let records = Arc::new(CallRecords::in_memory());
        let (small, _) = retain(&records, "small", br#"{"outcome":"ok"}"#.to_vec());
        let mut body = small.body;
        body.resize(super::super::CACHE_MAX_REPLY_BYTES, b' ');
        let mut gates = Vec::new();
        for number in 0..5 {
            let (_, gate) = retain(&records, &number.to_string(), body.clone());
            gates.push(gate.unwrap());
        }
        assert!(matches!(
            records.begin("principal", "0", "conversation", 3),
            Begin::NotRetained { .. }
        ));
        assert!(!replay(&records, "small").waiting());
        drop(gates.pop());
        records.pack_ready_replies();
        assert!(replay(&records, "4").waiting());
        drop(gates);
        records.pack_ready_replies();
        let inner = records.lock();
        assert_eq!(inner.cached_bytes.waiting, 0);
        assert!(inner.cached_bytes.packed < CACHE_MAX_BYTES);
    }
}
