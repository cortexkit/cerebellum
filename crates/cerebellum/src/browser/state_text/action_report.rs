use super::{
    render_with_presentation, AxRecord, Line, NodeFacts, RenderInput, RenderedState, Tree,
};
use crate::action_result_line::Line as ResultLine;
use cerebellum_computer::app_state::render::MAX_DIFF_BYTES;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

const REPLACEMENT: &str = "State replaced:\n";
const CURRENT: &str = "Current state:\n";
const TRUNCATED: &str =
    "… more changes not shown: the diff stops at 4 KB; snapshot to see the rest\n";
pub(crate) const NO_CHANGE: &str = "No change seen since the last read.\n";
pub(crate) const SETTLEMENT_UNCONFIRMED: &str =
    "Settlement was not confirmed; the page may still be changing.";

#[derive(Debug, Clone)]
pub(crate) struct Outline {
    loader: String,
    lines: Vec<Line>,
    incomplete: bool,
}

impl Outline {
    pub(crate) fn capture(
        records: &[AxRecord],
        facts: &HashMap<String, NodeFacts>,
        loader: &str,
        incomplete: bool,
    ) -> Arc<Self> {
        // The outline uses the same masking even when a prior snapshot
        // exposed its records in a different mode.
        Arc::new(Self {
            loader: loader.to_owned(),
            lines: Tree::build(records, facts).outline_lines(),
            incomplete,
        })
    }

    pub(crate) fn refs(&self) -> impl Iterator<Item = &str> {
        self.lines
            .iter()
            .flat_map(|line| line.refs.iter().map(String::as_str))
    }
}

pub(crate) struct Readback {
    pub(crate) before: Option<Arc<Outline>>,
    pub(crate) navigated: bool,
    pub(crate) input_sent: bool,
}

tokio::task_local! {
    pub(crate) static READBACK: Readback;
}

pub(crate) fn render(
    input: &RenderInput<'_>,
    loader: &str,
    incomplete: bool,
    comparison_incomplete: bool,
) -> (RenderedState, Arc<Outline>) {
    let after = Outline::capture(
        input.records,
        input.facts,
        loader,
        incomplete || comparison_incomplete,
    );
    let rendered = READBACK
        .try_with(|read| {
            let cap = MAX_DIFF_BYTES
                - if read.input_sent {
                    ResultLine::PageUnchanged.bytes()
                } else {
                    0
                };
            let replacement = read.navigated
                || read
                    .before
                    .as_ref()
                    .is_some_and(|before| before.loader != loader);
            match (&read.before, replacement) {
                (Some(before), false) => changes(before, &after, cap),
                _ => {
                    let prefix = if replacement { REPLACEMENT } else { CURRENT };
                    let cap = cap - prefix.len();
                    let bounded = RenderInput {
                        max_bytes: cap,
                        ..*input
                    };
                    let mut rendered = render_with_presentation(&bounded, incomplete, false);
                    rendered.text.insert_str(0, prefix);
                    rendered
                }
            }
        })
        .unwrap_or_else(|_| super::render_with_capture_status(input, incomplete));
    (rendered, after)
}

fn line_id(line: &Line) -> Option<&str> {
    let (word, _) = line.text.split_once(' ')?;
    line.refs.iter().any(|id| id == word).then_some(word)
}

fn changes(before: &Outline, after: &Outline, cap: usize) -> RenderedState {
    let by_id = |outline: &Outline| {
        outline
            .lines
            .iter()
            .filter_map(|line| Some((line_id(line)?.to_owned(), line.text.clone())))
            .collect::<HashMap<_, _>>()
    };
    let before_by_id = by_id(before);
    let after_by_id = by_id(after);
    let mut before_text = HashMap::new();
    let mut after_text = HashMap::new();
    for (lines, occurrences) in [
        (&before.lines, &mut before_text),
        (&after.lines, &mut after_text),
    ] {
        for line in lines.iter().filter(|line| line_id(line).is_none()) {
            *occurrences.entry(line.text.as_str()).or_insert(0usize) += 1;
        }
    }
    let mut text = String::new();
    let mut printed_refs = BTreeSet::new();
    let mut cut_bytes = 0;
    let mut cut_lines = 0;
    let mut emit = |prefix: char, line: &Line, refs: bool| {
        // A removed frame can now be out of scope. Identify the kind of
        // change without repeating its previous page text or printing a dead ref.
        let body = if prefix == '-' {
            "outline line removed"
        } else {
            &line.text
        };
        let indent = line.depth * 2;
        let len = 3 + indent + body.len();
        if text.len() + len + TRUNCATED.len() > cap {
            cut_bytes += len;
            cut_lines += 1;
            return;
        }
        text.push(prefix);
        text.push(' ');
        text.push_str(&" ".repeat(indent));
        text.push_str(body);
        text.push('\n');
        if refs {
            printed_refs.extend(line.refs.iter().cloned());
        }
    };
    for line in &after.lines {
        if let Some(id) = line_id(line) {
            match before_by_id.get(id) {
                None => emit('+', line, true),
                Some(old) if old != &line.text => emit('~', line, true),
                _ => {}
            }
        } else if !consume(&mut before_text, &line.text) {
            emit('+', line, true);
        }
    }
    if !after.incomplete {
        for line in &before.lines {
            let gone = line_id(line).map_or_else(
                || !consume(&mut after_text, &line.text),
                |id| !after_by_id.contains_key(id),
            );
            if gone && line.covered_bytes.is_none() {
                emit('-', line, false);
            }
        }
    }
    if cut_lines > 0 {
        text.push_str(TRUNCATED);
    } else if text.is_empty() {
        text.push_str(if before.incomplete || after.incomplete {
            "No change seen in the captured part of the page.\n"
        } else {
            NO_CHANGE
        });
    }
    RenderedState {
        text,
        filter_matched: false,
        printed_refs,
        cut_bytes,
        cut_lines,
    }
}

fn consume(occurrences: &mut HashMap<&str, usize>, text: &str) -> bool {
    if let Some(remaining) = occurrences.get_mut(text).filter(|count| **count > 0) {
        *remaining -= 1;
        true
    } else {
        false
    }
}

pub(crate) fn add_to_reply(
    reply: &mut Value,
    page: Option<&Value>,
    settled: bool,
    input_sent: bool,
) {
    mark_settlement(reply, settled);
    let Some(page) = page else {
        reply["state_text"] =
            json!("The page could not be read after input. Take a snapshot before acting again.\n");
        if input_sent {
            ResultLine::PageUnchanged.prepend(reply);
        }
        return;
    };
    let Some(text) = page["state_text"].as_str() else {
        if input_sent {
            ResultLine::PageUnchanged.prepend(reply);
        }
        return;
    };
    let change = text.starts_with(REPLACEMENT)
        || text.starts_with(['+', '~', '-'])
        || text.starts_with(TRUNCATED);
    reply["state_report"] = json!(if text.starts_with(REPLACEMENT) {
        "replacement"
    } else if text.starts_with(CURRENT) {
        "snapshot"
    } else {
        "diff"
    });
    reply["state_text"] = page["state_text"].clone();
    reply["snapshot_id"] = page["snapshot_id"].clone();
    reply["truncated"] = page["truncated"].clone();
    reply["refs_truncated"] = page["refs_truncated"].clone();
    if input_sent {
        if change {
            ResultLine::PageChanged
        } else {
            ResultLine::PageUnchanged
        }
        .prepend(reply);
    }
}

pub(crate) fn mark_settlement(reply: &mut Value, settled: bool) {
    reply["settled"] = json!(settled);
    if settled {
        if let Some(fields) = reply.as_object_mut() {
            fields.remove("settlement_reason");
        }
    } else {
        reply["settlement_reason"] = json!(SETTLEMENT_UNCONFIRMED);
    }
}
