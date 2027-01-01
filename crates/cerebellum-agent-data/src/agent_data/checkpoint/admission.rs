//! Account for the exact checkpoint image and the remaining space needed to
//! finish each parked import. A parked cut never lends its payload space to
//! another write: only replacing that cut in the candidate frees those bytes.

use super::{Cut, Document, Reply, Stage, SIZE_LIMIT, VERSION_3};
use crate::agent_data::{unavailable, ErrorBody, Op, Payload, Source, Step, FLAGS_FORMAT, STREAM};
use cortexkit_role_agent_data::refs::Refs;
use serde::{ser::SerializeMap, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
};

#[cfg(test)]
mod tests;

type Labels = BTreeMap<String, BTreeSet<Source>>;

/// A v1 candidate is written as v2; a v2 image omits the legacy stages held
/// in memory. Keeping serialization borrowed avoids a second copy of the
/// parked payloads while producing the exact bytes that will be replaced.
#[derive(Serialize)]
struct Image<'a> {
    format_version: u64,
    cuts: Cuts<'a>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    last: &'a Labels,
    #[serde(skip_serializing_if = "Option::is_none")]
    activated: Option<&'a Labels>,
}

struct Cuts<'a> {
    document: &'a Document,
    include_stage: bool,
}

#[derive(Serialize)]
struct CutImage<'a> {
    step: Step,
    refs: Option<&'a Refs>,
    payloads: &'a BTreeMap<String, Payload>,
    replies: &'a BTreeMap<String, Reply>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stage: Option<&'a Stage>,
}

impl Serialize for Cuts<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.document.cuts.len()))?;
        for (id, cut) in &self.document.cuts {
            map.serialize_entry(
                id,
                &CutImage {
                    step: cut.step,
                    refs: cut.refs.as_ref(),
                    payloads: &cut.payloads,
                    replies: &cut.replies,
                    stage: if self.include_stage {
                        cut.stage.as_ref()
                    } else {
                        None
                    },
                },
            )?;
        }
        map.end()
    }
}

impl<'a> Image<'a> {
    fn of(document: &'a Document) -> Self {
        let v3 = document.is_version_3();
        Self {
            format_version: if v3 {
                VERSION_3
            } else {
                crate::agent_data::CHECKPOINT_WRITE_FORMAT.version
            },
            cuts: Cuts {
                document,
                include_stage: v3,
            },
            last: &document.last,
            activated: document.activated.as_ref(),
        }
    }
}

fn too_large() -> ErrorBody {
    unavailable("checkpoint exceeds size limit with reserved space")
}

fn add(left: usize, right: usize) -> Result<usize, ErrorBody> {
    left.checked_add(right).ok_or_else(too_large)
}

#[derive(Default)]
struct Count(usize);

impl Write for Count {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::other("checkpoint size overflow"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn serialized_len(value: &impl Serialize) -> Result<usize, ErrorBody> {
    let mut count = Count::default();
    serde_json::to_writer(&mut count, value).map_err(unavailable)?;
    Ok(count.0)
}

/// The byte cost of appending a member to a nonempty object, including both
/// separators and any escaping needed by the member name.
fn member(key: &str, value: &impl Serialize) -> Result<usize, ErrorBody> {
    add(add(serialized_len(&key)?, 2)?, serialized_len(value)?)
}

fn all_sources() -> BTreeSet<Source> {
    // Exhaustive match forces any new category to be considered here too.
    fn category(source: Source) -> Source {
        match source {
            Source::PersonBrowser
            | Source::DesktopApp
            | Source::SignedInSite
            | Source::Unattributed => source,
        }
    }
    [
        Source::PersonBrowser,
        Source::DesktopApp,
        Source::SignedInSite,
        Source::Unattributed,
    ]
    .map(category)
    .into_iter()
    .collect()
}

/// Admit the candidate, returning exactly the bytes to save. `source_growth`
/// bounds only the still-unknown prepare/export bytes; pass zero when all
/// bytes are known. Finalization candidates have already dropped their own
/// staging, so that one row is no longer included in the parked reserves.
pub(in crate::agent_data) fn admit(
    document: &Document,
    source_growth: usize,
) -> Result<Vec<u8>, ErrorBody> {
    let reserve = add(source_growth, parked_growth(document)?)?;
    let remaining = SIZE_LIMIT.checked_sub(reserve).ok_or_else(too_large)?;
    let bytes = serde_json::to_vec(&Image::of(document)).map_err(unavailable)?;
    if bytes.len() > remaining {
        return Err(too_large());
    }
    Ok(bytes)
}

fn parked_growth(document: &Document) -> Result<usize, ErrorBody> {
    let mut reserve = 0;
    let v2 = !document.is_version_3();
    let full_set = all_sources();
    if v2
        && (document.activated.is_some()
            || document.cuts.values().any(|cut| {
                cut.stage.is_some()
                    && (cut.step != Step::Imported || cut.stage != Some(Stage::LegacyApplied(true)))
            }))
    {
        return Err(unavailable("version 2 image cannot hold version 3 state"));
    }
    if v2 {
        reserve = member("activated", &Labels::new())?;
    }
    for cut in document
        .cuts
        .values()
        .filter(|cut| cut.step == Step::Imported)
    {
        if v2 {
            reserve = add(reserve, member("stage", &Stage::LegacyApplied(true))?)?;
        }
        reserve = add(reserve, finish_growth(cut, &full_set)?)?;
    }
    Ok(reserve)
}

fn finish_growth(cut: &Cut, full_set: &BTreeSet<Source>) -> Result<usize, ErrorBody> {
    let import = cut
        .replies
        .get(Op::Import.method())
        .ok_or_else(|| unavailable("parked cut needs its import request"))?;
    // Activate must repeat every parameter of import. Abort cannot carry
    // streams, but may supply a sourceCutId even if import had none. The
    // cutId is already validated and has that field's exact wire length.
    let activate = Reply {
        request: import.request.clone(),
        reply: json!({}),
    };
    let abort = Reply {
        request: json!({"cutId": import.request["cutId"], "refs": import.request["refs"], "sourceCutId": import.request["cutId"]}),
        reply: json!({}),
    };
    let active_step_growth =
        serialized_len(&Step::Activated)?.saturating_sub(serialized_len(&Step::Imported)?);
    let mut active_growth = add(
        active_step_growth,
        member(Op::Activate.method(), &activate)?,
    )?;
    if !cut.payloads.is_empty() {
        // `last` may have been omitted; `activated` is already reserved.
        active_growth = add(active_growth, member("last", &Labels::new())?)?;
    }
    for (owner, payload) in &cut.payloads {
        // Existing keys and smaller sets can only cost less. Use the full
        // vocabulary because new permanent labels could arrive before this
        // cut is activated. An empty payload never inserts into `activated`.
        let entry = member(owner, full_set)?;
        active_growth = add(active_growth, entry)?;
        if !payload.sources.is_empty() {
            active_growth = add(active_growth, entry)?;
        }
    }
    Ok(active_growth.max(member(Op::Abort.method(), &abort)?))
}

/// Bound the additions to a prepare candidate with its final step, canonical
/// request and an empty reply item list. If the snapshot is still unknown,
/// start with empty source sets for every ref, reserving their maximum size
/// and assuming every ref needs a reply item. For a saved snapshot, the sets
/// are already measured in the candidate and only its reply growth remains.
pub(in crate::agent_data) fn prepare_growth(
    cut: &Cut,
    snapshot_unknown: bool,
) -> Result<usize, ErrorBody> {
    let full_set = all_sources();
    let mut items = 0;
    let mut growth = 0;
    for (owner, payload) in &cut.payloads {
        if !snapshot_unknown && payload.sources.is_empty() {
            continue;
        }
        let payload_growth = if snapshot_unknown {
            serialized_len(&full_set)?
                .checked_sub(serialized_len(&payload.sources)?)
                .ok_or_else(too_large)?
        } else {
            0
        };
        let end = add(serialized_len(payload)?, payload_growth)?;
        // Upload derives sessionRef and digest locally as fixed-width hex.
        // The backup service must confirm the calculated offset, so its reply
        // cannot enlarge the saved item.
        let item = json!({
            "ref_kind": "agent", "ref": owner, "format": FLAGS_FORMAT, "frozen": false,
            "sessionRef": "0".repeat(32), "stream": STREAM, "endOffset": end,
            "digest": "0".repeat(64),
        });
        growth = add(growth, add(payload_growth, serialized_len(&item)?)?)?;
        items = add(items, 1)?;
    }
    add(growth, items.saturating_sub(1))
}

/// Bound the additions to an export candidate with its final step, canonical
/// request, and empty reply item list. The fixed `last` entries should
/// already be in the candidate: they come from this same saved snapshot,
/// not from the backup service's response or from new local labels.
pub(in crate::agent_data) fn export_growth(cut: &Cut) -> Result<usize, ErrorBody> {
    let mut items = 0;
    let mut growth = 0;
    for payload in cut
        .payloads
        .values()
        .filter(|payload| !payload.sources.is_empty())
    {
        let item = json!({"sessionRef": "0".repeat(32), "endOffset": serialized_len(payload)?});
        growth = add(growth, serialized_len(&item)?)?;
        items = add(items, 1)?;
    }
    add(growth, items.saturating_sub(1))
}
