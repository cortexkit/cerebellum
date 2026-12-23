//! The calls of the reader for one address that `source` can make, and the line
//! each of them leaves for `mail_source.py`, which judges them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

/// The most a call may ask for, so that a large inbox takes few calls.
const PAGE: usize = 50;

#[derive(Debug, PartialEq, Eq)]
pub enum Ask<'a> {
    /// All pages of the list.
    List,
    Get(Vec<&'a str>),
    /// Checks for new mail until one says that there is nothing more to look at.
    Check(Option<&'a str>),
    /// What Mail itself says about whether the mails with these Message-IDs are
    /// read.
    ReadStates(Vec<&'a str>),
    /// All three calls while Mail isn't running, one of them with this id.
    Closed(&'a str),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Source<'a> {
    /// The step of the run that the calls belong to.
    pub label: &'a str,
    pub ask: Ask<'a>,
}

impl<'a> Source<'a> {
    pub fn read(args: &[&'a str]) -> Option<Self> {
        let [label, args @ ..] = args else {
            return None;
        };
        let ask = match args {
            ["list"] => Ask::List,
            ["get", ids @ ..] if !ids.is_empty() => Ask::Get(ids.to_vec()),
            ["check"] => Ask::Check(None),
            ["check", cursor] => Ask::Check(Some(cursor)),
            ["read-states", ids @ ..] if !ids.is_empty() => Ask::ReadStates(ids.to_vec()),
            ["closed", id] => Ask::Closed(id),
            _ => return None,
        };
        simple_name(label).then_some(Self { label, ask })
    }

    pub fn needs_mail_closed(&self) -> bool {
        matches!(self.ask, Ask::Closed(_))
    }
}

/// Whether a name can be part of a file name and means nothing more there.
pub fn simple_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// The calls go into a file of their own next to the report.
pub fn calls_path(report: &Path) -> Option<PathBuf> {
    let name = report.file_name()?.to_str()?.strip_suffix(".log")?;
    Some(report.with_file_name(format!("{name}-calls.log")))
}

pub fn page_input(cursor: Option<&str>) -> Value {
    let mut input = json!({"limit": PAGE});
    if let Some(cursor) = cursor {
        input["cursor"] = cursor.into();
    }
    input
}

/// Where the next call goes on, if there has to be one.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Ended,
    From(String),
    /// Another call wouldn't help.
    Stuck(&'static str),
}

pub fn after_page(asked: Option<&str>, reply: &Value) -> Next {
    if !reply["items"].is_array() {
        return Next::Stuck("a page of the list failed");
    }
    match reply["next_cursor"].as_str() {
        None => Next::Ended,
        Some(next) if Some(next) == asked => Next::Stuck("the list doesn't move on"),
        Some(next) => Next::From(next.into()),
    }
}

pub fn after_check(reply: &Value) -> Next {
    match (reply["cursor"].as_str(), reply["more"].as_bool()) {
        (Some(_), Some(false)) => Next::Ended,
        (Some(next), Some(true)) => Next::From(next.into()),
        _ => Next::Stuck("a check failed"),
    }
}

/// `timing` is missing for what isn't a call of the reader.
pub fn line(
    label: &str,
    operation: &str,
    input: &Value,
    answer: &Value,
    timing: Option<(Duration, u64)>,
) -> String {
    let mut line =
        json!({"label": label, "operation": operation, "input": input, "answer": answer});
    if let Some((took, pauses)) = timing {
        line["ms"] = json!(took.as_millis() as u64);
        line["pauses"] = pauses.into();
    }
    line.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const JUDGE: &str = include_str!("../../../../scripts/desk/mail-speed/mail_source.py");

    #[test]
    fn a_step_names_its_label_and_one_kind_of_call() {
        let read = |args: &[&'static str]| Source::read(args).map(|source| source.ask);
        assert_eq!(read(&["200-list", "list"]), Some(Ask::List));
        assert_eq!(
            read(&["200-get", "get", "a", "b"]),
            Some(Ask::Get(vec!["a", "b"]))
        );
        assert_eq!(read(&["a", "check"]), Some(Ask::Check(None)));
        assert_eq!(read(&["a", "check", "c"]), Some(Ask::Check(Some("c"))));
        assert_eq!(
            read(&["a", "read-states", "m@example.com"]),
            Some(Ask::ReadStates(vec!["m@example.com"]))
        );
        assert_eq!(read(&["a", "closed", "id"]), Some(Ask::Closed("id")));
        for wrong in [
            &[][..],
            &["a"],
            &["a/b", "list"],
            &["a", "list", "x"],
            &["a", "get"],
            &["a", "read-states"],
            &["a", "check", "c", "d"],
            &["a", "closed"],
            &["a", "send"],
        ] {
            assert_eq!(read(wrong), None, "{wrong:?}");
        }
        assert!(Source::read(&["a", "closed", "id"])
            .unwrap()
            .needs_mail_closed());
        assert!(!Source::read(&["a", "list"]).unwrap().needs_mail_closed());
    }

    #[test]
    fn a_list_goes_on_until_a_page_has_no_cursor() {
        let page = |next: Value| json!({"items": [], "next_cursor": next});
        assert_eq!(after_page(None, &json!({"items": []})), Next::Ended);
        assert_eq!(
            after_page(None, &page("b".into())),
            Next::From("b".to_owned())
        );
        assert!(matches!(
            after_page(Some("b"), &page("b".into())),
            Next::Stuck(_)
        ));
        let failed = json!({"outcome": "mail_unavailable"});
        assert!(matches!(after_page(None, &failed), Next::Stuck(_)));
        assert!(matches!(after_check(&failed), Next::Stuck(_)));
        assert_eq!(page_input(None), json!({"limit": 50}));
        assert_eq!(page_input(Some("b")), json!({"limit": 50, "cursor": "b"}));
    }

    #[test]
    fn checks_go_on_while_one_says_there_is_more() {
        let check = |more: bool| json!({"cursor": "c", "count": 0, "more": more});
        assert_eq!(after_check(&check(false)), Next::Ended);
        assert_eq!(after_check(&check(true)), Next::From("c".to_owned()));
    }

    #[test]
    fn a_line_has_the_fields_that_the_judge_reads() {
        let timing = Some((Duration::from_micros(1_500), 2));
        let answer = json!({"text": "two\nlines"});
        let line = line(
            "200-get",
            "messages.get",
            &json!({"id": "a"}),
            &answer,
            timing,
        );
        assert!(!line.contains('\n'));
        let read: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            read,
            json!({
                "label": "200-get", "operation": "messages.get", "input": {"id": "a"},
                "answer": answer, "ms": 1, "pauses": 2,
            })
        );
        for field in ["label", "operation", "input", "answer", "ms", "pauses"] {
            assert!(JUDGE.contains(&format!("\"{field}\"")), "{field}");
        }
    }

    #[test]
    fn the_calls_lie_next_to_the_report() {
        assert_eq!(
            calls_path(Path::new("/tmp/cereb-desk/run-a.log")).as_deref(),
            Some(Path::new("/tmp/cereb-desk/run-a-calls.log"))
        );
        assert_eq!(calls_path(Path::new("/tmp/cereb-desk/run-a")), None);
    }
}
