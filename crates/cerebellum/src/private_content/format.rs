//! Version 4 keeps exact session rows separate from the historical bare refs.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, value::MapAccessDeserializer, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{merge_mark, Document, Mark, Retention, Source, RETENTION_MS};

pub(super) const EXACT_SESSION_VERSION: u64 = 4;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct SessionKey {
    pub(super) owner: String,
    pub(super) scope_ref: String,
    pub(super) scope_epoch: u64,
}

#[derive(Clone, Default)]
pub(super) struct SessionMarks {
    pub(super) marks: BTreeMap<Source, Mark>,
    // None is legacy (unknown attribution) and sorts before known agents.
    pub(super) vetoes: BTreeMap<Option<String>, Mark>,
}

#[derive(Clone, Default)]
pub(super) struct Sessions {
    pub(super) heads: BTreeMap<SessionKey, SessionMarks>,
    pub(super) runs: BTreeMap<SessionKey, SessionMarks>,
}

impl Sessions {
    pub(super) fn is_empty(&self) -> bool {
        self.heads.is_empty() && self.runs.is_empty()
    }

    pub(super) fn merge(&mut self, other: &Self) {
        for (ours, theirs) in [
            (&mut self.heads, &other.heads),
            (&mut self.runs, &other.runs),
        ] {
            for (key, incoming) in theirs {
                let existing = ours.entry(key.clone()).or_default();
                for (&source, mark) in &incoming.marks {
                    merge_mark(&mut existing.marks, source, mark);
                }
                for (agent, mark) in &incoming.vetoes {
                    let entry = existing
                        .vetoes
                        .entry(agent.clone())
                        .or_insert_with(|| mark.clone());
                    if mark.time() > entry.time() {
                        *entry = mark.clone();
                    }
                }
            }
        }
    }

    pub(super) fn prune(&mut self, now: u64) {
        self.runs.retain(|_, entry| {
            let live = |mark: &Mark| now.saturating_sub(mark.time()) < RETENTION_MS;
            entry.marks.retain(|_, mark| live(mark));
            entry.vetoes.retain(|_, mark| live(mark));
            !entry.marks.is_empty() || !entry.vetoes.is_empty()
        });
    }
}

/// Dispatch before the legacy reader collapses duplicate object keys.
pub(super) fn requires_v4(bytes: &[u8]) -> serde_json::Result<bool> {
    struct Scan;

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum RawVersion {
        Unsigned(u64),
        Other(IgnoredAny),
    }

    impl<'de> Visitor<'de> for Scan {
        type Value = bool;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a private-content marks object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
            let mut strict = false;
            while let Some(name) = map.next_key::<String>()? {
                if name == "version" {
                    match map.next_value()? {
                        RawVersion::Unsigned(1..=3) => {}
                        RawVersion::Unsigned(_) | RawVersion::Other(IgnoredAny) => strict = true,
                    }
                } else {
                    strict |= name == "sessions";
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(strict)
        }
    }

    let mut de = serde_json::Deserializer::from_slice(bytes);
    let strict = de.deserialize_map(Scan)?;
    de.end()?;
    Ok(strict)
}

// Serde struct derives also accept positional sequences. Require objects at
// every named record boundary, then let the derive check its named fields.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object with named fields")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        de.deserialize_map(ObjectVisitor(PhantomData))
    }
}

// Ordinary BTreeMap deserialization replaces duplicate keys. Version 4
// rejects duplicates after JSON escapes have been decoded by serde_json.
struct UniqueMap<K, V>(BTreeMap<K, V>);

impl<K, V> Default for UniqueMap<K, V> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<'de, K: Ord + Deserialize<'de>, V: Deserialize<'de>> Deserialize<'de> for UniqueMap<K, V> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct MapVisitor<K, V>(PhantomData<(K, V)>);

        impl<'de, K: Ord + Deserialize<'de>, V: Deserialize<'de>> Visitor<'de> for MapVisitor<K, V> {
            type Value = UniqueMap<K, V>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object with unique keys")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = BTreeMap::new();
                while let Some((key, value)) = map.next_entry()? {
                    if entries.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate object key"));
                    }
                }
                Ok(UniqueMap(entries))
            }
        }

        de.deserialize_map(MapVisitor(PhantomData))
    }
}

struct StrictMark(Mark);

impl<'de> Deserialize<'de> for StrictMark {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Attributed {
            at_ms: u64,
            agent_id: String,
        }

        struct MarkVisitor;

        impl<'de> Visitor<'de> for MarkVisitor {
            type Value = StrictMark;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an unsigned timestamp or an attributed mark object")
            }

            fn visit_u64<E: de::Error>(self, time: u64) -> Result<Self::Value, E> {
                Ok(StrictMark(Mark::Legacy(time)))
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                let Attributed { at_ms, agent_id } =
                    Attributed::deserialize(MapAccessDeserializer::new(map))?;
                if agent_id.is_empty() {
                    return Err(de::Error::custom("empty mark agent_id"));
                }
                Ok(StrictMark(Mark::Attributed { at_ms, agent_id }))
            }
        }

        de.deserialize_any(MarkVisitor)
    }
}

type StrictSources = UniqueMap<Source, StrictMark>;
type StrictMarks = UniqueMap<String, StrictSources>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    owner: String,
    #[serde(rename = "ref")]
    scope_ref: String,
    scope_epoch: u64,
    retention: Retention,
    marks: StrictSources,
    vetoes: Vec<StrictMark>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct V4Input {
    version: u64,
    heads: StrictMarks,
    runs: StrictMarks,
    #[serde(default)]
    agents: UniqueMap<String, Vec<Source>>,
    sessions: Vec<Object<Record>>,
}

fn into_marks(marks: StrictMarks) -> serde_json::Result<super::Marks> {
    marks
        .0
        .into_iter()
        .map(|(scope, sources)| {
            if scope.is_empty() {
                return Err(de::Error::custom("empty legacy scope ref"));
            }
            Ok((scope, into_sources(sources)))
        })
        .collect()
}

fn into_sources(sources: StrictSources) -> BTreeMap<Source, Mark> {
    sources
        .0
        .into_iter()
        .map(|(source, StrictMark(mark))| (source, mark))
        .collect()
}

pub(super) fn read_v4(bytes: &[u8]) -> serde_json::Result<Document> {
    let Object(input) = serde_json::from_slice::<Object<V4Input>>(bytes)?;
    if input.version != EXACT_SESSION_VERSION {
        return Err(de::Error::custom(
            "expected private-content marks version 4",
        ));
    }
    let mut document = Document {
        version: input.version,
        heads: into_marks(input.heads)?,
        runs: into_marks(input.runs)?,
        ..Document::default()
    };
    for (agent, sources) in input.agents.0 {
        if agent.is_empty() {
            return Err(de::Error::custom("empty importing agent ID"));
        }
        let count = sources.len();
        let sources: BTreeSet<_> = sources.into_iter().collect();
        if sources.len() != count {
            return Err(de::Error::custom("duplicate imported source"));
        }
        document.agents.insert(agent, sources);
    }
    for Object(row) in input.sessions {
        if row.owner.is_empty() || row.scope_ref.is_empty() {
            return Err(de::Error::custom("empty exact session owner or ref"));
        }
        let marks = into_sources(row.marks);
        if marks.contains_key(&Source::Unattributed) || (marks.is_empty() && row.vetoes.is_empty())
        {
            return Err(de::Error::custom("invalid exact session marks"));
        }
        let mut vetoes = BTreeMap::new();
        for StrictMark(veto) in row.vetoes {
            if vetoes
                .insert(veto.agent().map(str::to_owned), veto)
                .is_some()
            {
                return Err(de::Error::custom("duplicate veto attribution"));
            }
        }
        let entries = match row.retention {
            Retention::Head => &mut document.sessions.heads,
            Retention::Run => &mut document.sessions.runs,
        };
        let key = SessionKey {
            owner: row.owner,
            scope_ref: row.scope_ref,
            scope_epoch: row.scope_epoch,
        };
        if entries
            .insert(key, SessionMarks { marks, vetoes })
            .is_some()
        {
            return Err(de::Error::custom("duplicate exact session key"));
        }
    }
    Ok(document)
}

#[derive(Serialize)]
struct V4Output<'a> {
    version: u64,
    heads: &'a super::Marks,
    runs: &'a super::Marks,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    agents: &'a BTreeMap<String, BTreeSet<Source>>,
    sessions: SessionRows<'a>,
}

struct SessionRows<'a>(&'a Sessions);

impl Serialize for SessionRows<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Row<'a> {
            owner: &'a str,
            #[serde(rename = "ref")]
            scope_ref: &'a str,
            scope_epoch: u64,
            retention: Retention,
            marks: &'a BTreeMap<Source, Mark>,
            vetoes: VetoRows<'a>,
        }

        serializer.collect_seq(
            [
                (Retention::Head, &self.0.heads),
                (Retention::Run, &self.0.runs),
            ]
            .into_iter()
            .flat_map(|(retention, rows)| {
                rows.iter().map(move |(key, entry)| Row {
                    owner: &key.owner,
                    scope_ref: &key.scope_ref,
                    scope_epoch: key.scope_epoch,
                    retention,
                    marks: &entry.marks,
                    vetoes: VetoRows(&entry.vetoes),
                })
            }),
        )
    }
}

struct VetoRows<'a>(&'a BTreeMap<Option<String>, Mark>);

impl Serialize for VetoRows<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.values())
    }
}

pub(super) fn write_document(document: &Document) -> serde_json::Result<Vec<u8>> {
    if document.version < EXACT_SESSION_VERSION {
        if document.sessions.is_empty() {
            return serde_json::to_vec(document);
        }
        // Only the bytes project to bare refs. Both the live records and the
        // saved timestamps used to skip repeat writes keep their exact keys.
        let mut projection = Document {
            version: document.version,
            heads: document.heads.clone(),
            runs: document.runs.clone(),
            agents: document.agents.clone(),
            ..Document::default()
        };
        for (legacy, exact) in [
            (&mut projection.heads, &document.sessions.heads),
            (&mut projection.runs, &document.sessions.runs),
        ] {
            for (key, row) in exact {
                let marks = legacy.entry(key.scope_ref.clone()).or_default();
                for (&source, mark) in &row.marks {
                    merge_mark(marks, source, mark);
                }
                for veto in row.vetoes.values() {
                    merge_mark(marks, Source::Unattributed, veto);
                }
            }
        }
        return serde_json::to_vec(&projection);
    }
    serde_json::to_vec(&V4Output {
        version: document.version,
        heads: &document.heads,
        runs: &document.runs,
        agents: &document.agents,
        sessions: SessionRows(&document.sessions),
    })
}
