use super::*;
use std::collections::VecDeque;

const CHUNK_LEN: usize = 1_048_576;
const MEMBER_PATH: &str = "module.wasm";
const ARCHIVE_HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

struct Step {
    method: &'static str,
    params: Value,
    reply: Result<Value, CallError>,
    delay: Duration,
}

impl Step {
    fn after(mut self, secs: u64) -> Self {
        self.delay = Duration::from_secs(secs);
        self
    }
}

struct Script(VecDeque<Step>);

impl CatalogReadRoute for Script {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        let next = self
            .0
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected call to {method}: {params}"));
        assert_eq!(method, next.method);
        assert_eq!(params, next.params);
        Box::pin(async move {
            if !next.delay.is_zero() {
                tokio::time::sleep(next.delay).await;
            }
            next.reply
        })
    }
}

impl Script {
    fn new<const N: usize>(steps: [Step; N]) -> Self {
        Self(steps.into())
    }

    fn reader(&mut self) -> CatalogReader<'_> {
        CatalogReader::new(self, Instant::now() + CHECK_READ_BUDGET)
    }

    fn assert_done(&self) {
        assert!(self.0.is_empty(), "{} calls not made", self.0.len());
    }
}

fn blob(sha256: &str, offset: usize, reply: Result<Value, CallError>) -> Step {
    Step {
        method: "catalog.read_blob",
        params: json!({"sha256": sha256, "offset": offset, "length": CHUNK_LEN}),
        reply,
        delay: Duration::ZERO,
    }
}

fn member(archive_sha256: &str, offset: usize, reply: Result<Value, CallError>) -> Step {
    Step {
        method: "catalog.read_member",
        params: json!({"archive_sha256": archive_sha256, "path": MEMBER_PATH,
            "offset": offset, "length": CHUNK_LEN}),
        reply,
        delay: Duration::ZERO,
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn reply(offset: usize, total: usize, bytes: &[u8]) -> Result<Value, CallError> {
    Ok(json!({"offset": offset, "total": total, "bytes": STANDARD.encode(bytes)}))
}

#[tokio::test]
async fn verifies_multichunk_archive_with_full_and_padded_chunks() {
    let mut archive = vec![0x31; CHUNK_LEN];
    archive.extend(b"ab");
    let archive_hash = digest(&archive);
    let mut script = Script::new([
        blob(
            &archive_hash,
            0,
            reply(0, archive.len(), &archive[..CHUNK_LEN]),
        ),
        blob(
            &archive_hash,
            CHUNK_LEN,
            Ok(json!({
                "offset": CHUNK_LEN, "total": archive.len(), "bytes": "YWI="
            })),
        ),
    ]);

    let read = script.reader().read_blob(&archive_hash).await.unwrap();
    assert_eq!(read.len(), archive.len());
    assert_eq!(read, archive);
    script.assert_done();
}

#[tokio::test]
async fn verifies_multichunk_member_with_full_and_padded_chunks() {
    let mut module = vec![0x42; CHUNK_LEN];
    module.push(0x43);
    let module_hash = digest(&module);
    let mut script = Script::new([
        member(
            ARCHIVE_HASH,
            0,
            reply(0, module.len(), &module[..CHUNK_LEN]),
        ),
        member(
            ARCHIVE_HASH,
            CHUNK_LEN,
            Ok(json!({
                "offset": CHUNK_LEN, "total": module.len(), "bytes": "Qw=="
            })),
        ),
    ]);

    let read = script
        .reader()
        .read_member(ARCHIVE_HASH, MEMBER_PATH, module.len() as u64, &module_hash)
        .await
        .unwrap();
    assert_eq!(read.len(), module.len());
    assert_eq!(read, module);
    script.assert_done();
}

#[tokio::test]
async fn refuses_changed_total() {
    let hash = digest(b"ab");
    let mut script = Script::new([
        blob(&hash, 0, reply(0, 3, b"a")),
        blob(&hash, 1, reply(1, 2, b"b")),
    ]);
    assert_eq!(
        script.reader().read_blob(&hash).await,
        Err(ReadError::Mismatch)
    );
    script.assert_done();
}

#[tokio::test]
async fn refuses_empty_chunk_before_eof() {
    let hash = digest(b"ab");
    let mut script = Script::new([
        blob(&hash, 0, reply(0, 2, b"a")),
        blob(&hash, 1, reply(1, 2, b"")),
    ]);
    assert_eq!(
        script.reader().read_blob(&hash).await,
        Err(ReadError::Mismatch)
    );
    script.assert_done();
}

#[tokio::test]
async fn accepts_empty_chunk_at_eof() {
    let hash = digest(b"");
    let mut script = Script::new([blob(&hash, 0, reply(0, 0, b""))]);
    assert!(script.reader().read_blob(&hash).await.unwrap().is_empty());
    script.assert_done();
}

#[tokio::test]
async fn refuses_total_above_catalog_bound() {
    let hash = digest(b"a");
    let mut script = Script::new([blob(&hash, 0, reply(0, 10_485_761, b"a"))]);
    assert_eq!(
        script.reader().read_blob(&hash).await,
        Err(ReadError::TooLarge)
    );
    script.assert_done();
}

#[tokio::test]
async fn refuses_total_above_member_inventory_bound_without_a_second_read() {
    let mut script = Script::new([member(ARCHIVE_HASH, 0, reply(0, 2, b"a"))]);
    assert_eq!(
        script
            .reader()
            .read_member(ARCHIVE_HASH, MEMBER_PATH, 1, &digest(b"a"))
            .await,
        Err(ReadError::Mismatch)
    );
    script.assert_done();
}

#[tokio::test]
async fn refuses_inventory_above_catalog_bound_without_reading() {
    let mut script = Script::new([]);
    assert_eq!(
        script
            .reader()
            .read_member(ARCHIVE_HASH, MEMBER_PATH, 10_485_761, &digest(b"a"))
            .await,
        Err(ReadError::TooLarge)
    );
}

#[tokio::test]
async fn refuses_encoded_overrun_before_decoding() {
    // The oversized input is also invalid base64. The length check must win.
    let encoded = "!!!!!!!!";
    assert_eq!(decode_chunk(encoded, 1), Err(ChunkError::EncodedOverrun));
    let hash = digest(b"a");
    let mut script = Script::new([blob(
        &hash,
        0,
        Ok(json!({
            "offset": 0, "total": 1, "bytes": encoded
        })),
    )]);
    assert_eq!(
        script.reader().read_blob(&hash).await,
        Err(ReadError::Mismatch)
    );
    script.assert_done();
}

#[tokio::test]
async fn refuses_decoded_overrun_even_when_the_encoded_chunk_fits() {
    // One byte remaining permits four encoded characters, which can hide two bytes.
    assert_eq!(decode_chunk("YmM=", 1), Err(ChunkError::DecodedOverrun));
    let hash = digest(b"abc");
    let mut script = Script::new([
        blob(&hash, 0, reply(0, 2, b"a")),
        blob(&hash, 1, reply(1, 2, b"bc")),
    ]);
    assert_eq!(
        script.reader().read_blob(&hash).await,
        Err(ReadError::Mismatch)
    );
    script.assert_done();
}

#[tokio::test]
async fn refuses_a_chunk_above_the_requested_length_even_with_more_remaining() {
    let bytes = vec![0x42; CHUNK_LEN + 1];
    let hash = digest(&bytes);
    let mut script = Script::new([blob(&hash, 0, reply(0, bytes.len(), &bytes))]);
    assert_eq!(
        script.reader().read_blob(&hash).await,
        Err(ReadError::Mismatch)
    );
    script.assert_done();
}

#[tokio::test]
async fn refuses_wrong_reply_offset_even_with_matching_bytes() {
    let hash = digest(b"a");
    let mut script = Script::new([blob(&hash, 0, reply(1, 1, b"a"))]);
    assert_eq!(
        script.reader().read_blob(&hash).await,
        Err(ReadError::Mismatch)
    );
    script.assert_done();
}

#[test]
fn refuses_noncanonical_standard_base64() {
    for (case, input) in [
        ("missing padding", "YQ"),
        ("short padding", "YQ="),
        ("extra padding", "YQ==="),
        ("nonzero unused bits", "YR=="),
        ("URL-safe alphabet", "_w=="),
        ("whitespace", "YW Jj"),
    ] {
        assert_eq!(
            decode_chunk(input, 6),
            Err(ChunkError::InvalidBase64),
            "{case}"
        );
    }
}

#[tokio::test]
async fn refuses_a_member_smaller_than_its_inventory_even_with_matching_hash() {
    let mut script = Script::new([member(ARCHIVE_HASH, 0, reply(0, 1, b"a"))]);
    assert_eq!(
        script
            .reader()
            .read_member(ARCHIVE_HASH, MEMBER_PATH, 2, &digest(b"a"))
            .await,
        Err(ReadError::Mismatch)
    );
    script.assert_done();
}

#[tokio::test]
async fn refuses_a_complete_blob_with_wrong_hash() {
    let hash = digest(b"b");
    let mut script = Script::new([blob(&hash, 0, reply(0, 1, b"a"))]);
    assert_eq!(
        script.reader().read_blob(&hash).await,
        Err(ReadError::Mismatch)
    );
    script.assert_done();
}

#[tokio::test]
async fn treats_only_corrupt_blobs_and_missing_inventory_members_as_mismatches() {
    let refusal = |code: &str| Err(CallError::Refused(code.into(), None));
    let mut script = Script::new([
        blob(ARCHIVE_HASH, 0, refusal("blob_corrupt")),
        member(ARCHIVE_HASH, 0, refusal("member_not_found")),
        blob(ARCHIVE_HASH, 0, refusal("blob_unknown")),
        member(ARCHIVE_HASH, 0, refusal("blob_not_found")),
        blob(ARCHIVE_HASH, 0, refusal("blob_io")),
        blob(ARCHIVE_HASH, 0, Err(CallError::Transport)),
    ]);
    let mut reader = script.reader();
    assert_eq!(
        reader.read_blob(ARCHIVE_HASH).await,
        Err(ReadError::Mismatch)
    );
    assert_eq!(
        reader
            .read_member(ARCHIVE_HASH, MEMBER_PATH, 1, &digest(b"a"))
            .await,
        Err(ReadError::Mismatch)
    );
    assert_eq!(
        reader.read_blob(ARCHIVE_HASH).await,
        Err(ReadError::Call(CallError::Refused(
            "blob_unknown".into(),
            None
        )))
    );
    assert_eq!(
        reader
            .read_member(ARCHIVE_HASH, MEMBER_PATH, 1, &digest(b"a"))
            .await,
        Err(ReadError::Call(CallError::Refused(
            "blob_not_found".into(),
            None
        )))
    );
    assert_eq!(
        reader.read_blob(ARCHIVE_HASH).await,
        Err(ReadError::Call(CallError::Refused("blob_io".into(), None)))
    );
    assert_eq!(
        reader.read_blob(ARCHIVE_HASH).await,
        Err(ReadError::Call(CallError::Transport))
    );
    script.assert_done();
}

#[tokio::test(start_paused = true)]
async fn shares_one_19_second_deadline_across_blobs_members_and_chunks() {
    let blob_hash = digest(b"a");
    let mut script = Script::new([
        blob(&blob_hash, 0, reply(0, 1, b"a")).after(7),
        member(ARCHIVE_HASH, 0, reply(0, 2, b"b")).after(6),
        member(ARCHIVE_HASH, 1, reply(1, 2, b"c")).after(7),
    ]);
    let start = Instant::now();
    let mut reader = script.reader();
    assert_eq!(reader.read_blob(&blob_hash).await.unwrap(), b"a");
    assert_eq!(
        reader
            .read_member(ARCHIVE_HASH, MEMBER_PATH, 2, &digest(b"bc"))
            .await,
        Err(ReadError::Deadline)
    );
    assert_eq!(start.elapsed(), Duration::from_secs(19));
    assert_eq!(reader.read_blob(&blob_hash).await, Err(ReadError::Deadline));
    script.assert_done();
}
