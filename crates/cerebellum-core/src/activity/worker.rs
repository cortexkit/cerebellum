use super::{Code, Disk, Id, Line, Message, Place, State, Trouble, Who};
use serde_json::{json, Value};
use std::{
    fmt::Write,
    sync::{atomic::Ordering::Relaxed, mpsc::Receiver, Arc},
    time::{Duration, Instant},
};

pub(super) fn run(
    queue: Receiver<Message>,
    state: Arc<State>,
    mut disk: impl Disk,
    capacity: usize,
    retry: Duration,
) {
    let (mut text, mut after) = (String::new(), None);
    while let Ok(first) = queue.recv() {
        text.clear();
        let (mut count, mut answer) = (0, None);
        let lost = state.lost.swap(0, Relaxed);
        if lost != 0 {
            let t = super::now_ms();
            let _ = writeln!(text, "{{\"t\":{t},\"do\":\"lost\",\"count\":{lost}}}");
        }
        let pending = std::iter::once(first).chain(queue.try_iter());
        for item in pending.take(capacity) {
            match item {
                Message::Flush(sender) => {
                    answer = Some(sender);
                    break;
                }
                Message::Line(t, line) => {
                    count += 1;
                    let _ = writeln!(text, "{}", encode(t, line));
                }
            }
        }
        let attempted = count != 0 && after.is_none_or(|at| Instant::now() >= at);
        let result = attempted.then(|| disk.write(&text));
        match &result {
            Some(Ok(())) => {
                after = None;
                state.set_trouble(None);
            }
            Some(Err(error)) => {
                if after.is_some() {
                    state.set_trouble(Some(Trouble::WriteFailed(error.kind())));
                }
                after = Instant::now().checked_add(retry);
            }
            None => {}
        }
        if !matches!(result, Some(Ok(()))) {
            state.lost.fetch_add(lost + count, Relaxed);
        }
        if let Some(answer) = answer {
            let _ = answer.send(());
        }
    }
}

fn encode(t: u64, line: Line) -> Value {
    let id = |(run, sequence): Id| format!("{run:016x}-{sequence}");
    fn action(t: u64, kind: &str, who: Who, what: Code, place: Place) -> Value {
        let mut row = json!(who);
        row["t"] = json!(t);
        row["do"] = json!(kind);
        row["what"] = json!(what);
        row["where"] = json!(place);
        row
    }
    let (mut record, details) = match line {
        Line::Begin(key, who, what, place) => {
            let mut row = action(t, "begin", who, what, place);
            row["id"] = json!(id(key));
            return row;
        }
        Line::Note(who, what, place, how, details) => {
            let mut row = action(t, "note", who, what, place);
            row["how"] = json!(how);
            (row, details)
        }
        Line::End(key, how, ms, details) => {
            let how = how.map_or_else(|| json!("not_finished"), |code| json!(code));
            let row = json!({"t": t, "do": "end", "id": id(key), "how": how, "ms": ms});
            (row, details)
        }
    };
    let fields = (*details).into_iter().flatten().map(|d| d.field());
    let with: serde_json::Map<_, _> = fields.map(|(key, value)| (key.into(), value)).collect();
    if !with.is_empty() {
        record["with"] = Value::Object(with);
    }
    record
}
