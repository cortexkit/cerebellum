//! Decodes a checkpoint file and refuses any record whose shape no writer of
//! this checkpoint produces, before any request is answered from it.
//!
//! Versions 1, 2 and 3 are decoded here. Every refusal is `unavailable`: the
//! file is left as it is, and no request is answered or replayed from it.
//!
//! Encoding, as serde writes it: `format_version` and `cuts` are required;
//! each cut requires `step`, `payloads` and `replies`; each saved reply
//! requires `request` and `reply`. A cut's `refs` may be `null` or omitted,
//! and is written back as `null`. `last` may be omitted or `{}`. Version 3
//! always has `activated`, and a cut there may have a `stage`. `null` is
//! refused in place of `cuts`, `last`, `activated`, `payloads`, `replies`, a
//! `sources` set or `stage`.
//!
//! An agent's owner string (a ref's `ref` and a payload's `agent_id`) is
//! compared exactly. Only the empty string counts as blank, as in the
//! agent-data contract's `check_ref`, so a whitespace-only owner from an
//! older writer stays a distinct, valid owner.

use super::{Cut, Document, Stage};
use crate::agent_data::{carried, door, Payload};
use cerebellum_ability::package::parse_json_with_unique_members;
use cortexkit_role_agent_data::{errors::ErrorBody, request::Request, step::Step, Op};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// The newest checkpoint version this decoder understands: the version the
/// build reports to staging's floor check.
pub(in crate::agent_data) const READABLE_VERSION: u64 =
    crate::agent_data::CHECKPOINT_READ_FORMAT.version;

/// Leads every stage proof, so the hash cannot be confused with any other
/// digest taken over the same bytes.
const STAGE_PROOF_DOMAIN: &[u8] = b"cerebellum-agent-data-stage/1";

/// The proof a version 3 checkpoint keeps for an imported cut's held
/// payloads: SHA-256 over the domain tag, then the cut ID, the canonical
/// import request (refs sorted) and the payload map, each serialized with
/// `serde_json` and preceded by its length as a big-endian u64. It is not
/// the digest of the incoming stream bytes. It leaves out the cut's stored
/// `refs`, which decoding requires to equal the request's refs and the
/// payload keys.
// No production caller yet: imports are still applied at once instead of
// being staged, so only the frozen test vector calls this.
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::agent_data) fn stage_proof(
    cut_id: &str,
    request: &Request,
    payloads: &BTreeMap<String, Payload>,
) -> String {
    let request = serde_json::to_vec(&request.with_sorted_refs().params())
        .expect("a JSON value always serializes");
    let payloads = serde_json::to_vec(payloads).expect("payloads always serialize");
    let mut hash = Sha256::new();
    hash.update(STAGE_PROOF_DOMAIN);
    for field in [cut_id.as_bytes(), &request, &payloads] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    door::hex(&hash.finalize())
}

fn damaged(why: &'static str) -> ErrorBody {
    crate::agent_data::unavailable(format!("checkpoint record is damaged: {why}"))
}

/// Decodes checkpoint bytes, refusing every record this module's rules
/// reject. Duplicate members are checked on the original bytes, because a
/// decoded JSON value keeps only the last of them.
pub(in crate::agent_data) fn decode(bytes: &[u8]) -> Result<Document, ErrorBody> {
    let value = parse_json_with_unique_members(bytes)
        .map_err(|_| damaged("not JSON with unique members"))?;
    let version = check_members(&value)?;
    let document: Document =
        serde_json::from_value(value).map_err(|_| damaged("member has the wrong type"))?;
    check_document(&document, version)?;
    Ok(document)
}

/// Prepare the writer's in-memory view of legacy parked cuts. Check ref
/// coverage, payload ownership and the saved request before marking any cut
/// as already applied. Nothing here changes the document's disk version.
#[allow(dead_code)]
pub(in crate::agent_data) fn convert_legacy_stages(
    document: &mut Document,
) -> Result<(), ErrorBody> {
    if !document.is_version_3() {
        check_document(document, document.format_version)?;
        for cut in document
            .cuts
            .values_mut()
            .filter(|cut| cut.step == Step::Imported)
        {
            cut.stage = Some(Stage::LegacyApplied(true));
        }
    }
    Ok(())
}

/// Checks which members are present and which are `null`, which a typed
/// decode cannot tell apart from absent values, and that no label set
/// repeats a category, which a decoded set would silently merge.
fn check_members(value: &Value) -> Result<u64, ErrorBody> {
    let top = value.as_object().ok_or_else(|| damaged("not an object"))?;
    let version = top
        .get("format_version")
        .ok_or_else(|| damaged("format_version is missing"))?
        .as_u64()
        .filter(|v| (1..=READABLE_VERSION).contains(v))
        .ok_or_else(|| crate::agent_data::unavailable("unsupported checkpoint version"))?;
    let v3 = version == 3;
    only(
        top,
        if v3 {
            &["format_version", "cuts", "last", "activated"]
        } else {
            &["format_version", "cuts", "last"]
        },
    )?;
    let cuts = object(top.get("cuts"), "cuts is missing or not an object")?;
    if let Some(last) = top.get("last") {
        label_sets(last)?;
    }
    if v3 {
        label_sets(
            top.get("activated")
                .ok_or_else(|| damaged("activated is missing"))?,
        )?;
    }
    for cut in cuts.values() {
        let cut = cut
            .as_object()
            .ok_or_else(|| damaged("cut is not an object"))?;
        only(
            cut,
            if v3 {
                &["step", "refs", "payloads", "replies", "stage"]
            } else {
                &["step", "refs", "payloads", "replies"]
            },
        )?;
        if !cut.contains_key("step") {
            return Err(damaged("cut step is missing"));
        }
        for payload in object(cut.get("payloads"), "payloads is missing or not an object")?.values()
        {
            let payload = payload
                .as_object()
                .ok_or_else(|| damaged("payload is not an object"))?;
            unique_sources(
                payload
                    .get("sources")
                    .ok_or_else(|| damaged("sources is missing"))?,
            )?;
        }
        for reply in object(cut.get("replies"), "replies is missing or not an object")?.values() {
            let reply = reply
                .as_object()
                .ok_or_else(|| damaged("reply is not an object"))?;
            if !reply.contains_key("request") || !reply.contains_key("reply") {
                return Err(damaged("saved reply is incomplete"));
            }
        }
        if cut.get("stage").is_some_and(|stage| !stage.is_object()) {
            return Err(damaged("stage is not an object"));
        }
    }
    Ok(version)
}

fn only(object: &Map<String, Value>, allowed: &[&str]) -> Result<(), ErrorBody> {
    if object.keys().all(|key| allowed.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(damaged("member not allowed in this version"))
    }
}

fn object<'a>(
    value: Option<&'a Value>,
    why: &'static str,
) -> Result<&'a Map<String, Value>, ErrorBody> {
    value.and_then(Value::as_object).ok_or_else(|| damaged(why))
}

fn label_sets(value: &Value) -> Result<(), ErrorBody> {
    object(Some(value), "label map is not an object")?
        .values()
        .try_for_each(unique_sources)
}

fn unique_sources(value: &Value) -> Result<(), ErrorBody> {
    let mut seen = BTreeSet::new();
    for source in value
        .as_array()
        .ok_or_else(|| damaged("label set is not a list"))?
    {
        let source = source
            .as_str()
            .ok_or_else(|| damaged("label is not a string"))?;
        if !seen.insert(source) {
            return Err(damaged("label set repeats a category"));
        }
    }
    Ok(())
}

fn check_document(document: &Document, version: u64) -> Result<(), ErrorBody> {
    // Version 1 never carried the recorded flags.
    if version < 2 && !document.last.is_empty() {
        return Err(crate::agent_data::unavailable(
            "unsupported checkpoint version",
        ));
    }
    if document.last.keys().any(String::is_empty) {
        return Err(damaged("blank owner in last"));
    }
    for (owner, sources) in document.activated.iter().flatten() {
        if owner.is_empty() || sources.is_empty() {
            return Err(damaged("blank owner or empty set in activated"));
        }
    }
    document
        .cuts
        .iter()
        .try_for_each(|(id, cut)| check_cut(id, cut, version))
}

fn check_cut(id: &str, cut: &Cut, version: u64) -> Result<(), ErrorBody> {
    // Ref coverage: stored refs and payload keys name the same owners. Every
    // writer stores only agent refs, keyed by owner, so a second ref for one
    // owner could not have its own payload.
    match &cut.refs {
        Some(refs) => {
            let mut owners = BTreeSet::new();
            for r in refs.as_slice() {
                if r.ref_kind != "agent" {
                    return Err(damaged("stored ref is not an agent ref"));
                }
                if r.r#ref.is_empty() || !owners.insert(r.r#ref.as_str()) {
                    return Err(damaged("blank or repeated owner"));
                }
            }
            if !cut.payloads.keys().map(String::as_str).eq(owners) {
                return Err(damaged("payloads do not cover exactly the stored refs"));
            }
        }
        None if !cut.payloads.is_empty() => {
            return Err(damaged("payloads without stored refs"));
        }
        None if matches!(cut.step, Step::Prepared | Step::Exported | Step::Imported) => {
            return Err(damaged("cut step needs stored refs"));
        }
        None => {}
    }
    for (owner, payload) in &cut.payloads {
        if payload.v != 1 || payload.agent_id != *owner {
            return Err(damaged("payload version or owner does not match its ref"));
        }
    }
    // A saved success must belong to the step it set; replaying it on a cut
    // at another step would answer for a change that never happened. Import
    // is saved together with `imported`, which only activate or abort follow.
    for (op, steps) in [
        (Op::Activate, &[Step::Activated][..]),
        (Op::Abort, &[Step::Aborted]),
        (Op::Release, &[Step::Released]),
        (
            Op::Import,
            &[Step::Imported, Step::Activated, Step::Aborted],
        ),
    ] {
        if cut.replies.contains_key(op.method()) && !steps.contains(&cut.step) {
            return Err(damaged("saved reply does not match the cut step"));
        }
    }
    match (&cut.stage, cut.step) {
        (Some(Stage::Proof(proof)), Step::Imported) if version == 3 => {
            if proof.len() != 64
                || !proof
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(damaged("malformed stage proof"));
            }
        }
        (Some(Stage::LegacyApplied(applied)), Step::Imported) if version == 3 => {
            if !applied {
                return Err(damaged("malformed legacy stage"));
            }
        }
        (Some(_), _) => return Err(damaged("stage on a cut that is not waiting")),
        (None, Step::Imported) if version == 3 => {
            return Err(damaged("imported cut has no stage"));
        }
        (None, _) => {}
    }
    if cut.step == Step::Imported {
        check_import_request(id, cut)?;
    }
    Ok(())
}

/// An imported cut keeps the import request that set its step: a valid,
/// canonical import request for this same cut, naming exactly its refs.
/// The saved reply's items are not compared with the refs, because an agent
/// with no labels has no item.
fn check_import_request(id: &str, cut: &Cut) -> Result<(), ErrorBody> {
    let saved = cut
        .replies
        .get(Op::Import.method())
        .ok_or_else(|| damaged("imported cut has no saved import"))?;
    let invalid = || damaged("saved import request is invalid for its cut");
    let request = Request::decode(Op::Import.method(), &saved.request).map_err(|_| invalid())?;
    let refs = request.refs().ok_or_else(invalid)?;
    if request.cut_id().map(|c| c.as_str()) != Some(id)
        || request.with_sorted_refs().params() != saved.request
        || refs.as_slice().iter().any(|r| r.ref_kind != "agent")
        || !cut
            .refs
            .as_ref()
            .is_some_and(|stored| stored.same_set(refs))
    {
        return Err(invalid());
    }
    if let Some(carried) = carried::of(&request) {
        carried::check_shape(refs, carried).map_err(|_| invalid())?;
    }
    Ok(())
}
