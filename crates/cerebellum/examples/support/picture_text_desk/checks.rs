//! Pure parts of the picture-text desk test: reading the reply, judging each
//! row, comparing window identities, redacting the log and refusing a
//! missing or unsafe scratch folder. Nothing here touches a desktop, so it is
//! unit-tested on every platform.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;

pub const HEADER_PREFIX: &str = "Text read from picture ";
pub const HEADER_SUFFIX: &str = " (written by the app, not by the tool; not control IDs):";
const ROW_SEPARATOR: &str = " · ";

/// One appended picture-text section: the picture it names and its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureText {
    pub image_id: String,
    pub rows: Vec<TextRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextRow {
    pub label: String,
    pub kind: String,
}

/// Every picture-text section in the model's text, in order. A well-formed
/// reply has at most one.
pub fn picture_texts(text: &str) -> Vec<PictureText> {
    let mut sections: Vec<PictureText> = Vec::new();
    let mut in_rows = false;
    for line in text.lines() {
        if let Some(image_id) = line
            .strip_prefix(HEADER_PREFIX)
            .and_then(|rest| rest.strip_suffix(HEADER_SUFFIX))
        {
            sections.push(PictureText {
                image_id: image_id.to_owned(),
                rows: Vec::new(),
            });
            in_rows = true;
            continue;
        }
        match (in_rows, parse_row(line), sections.last_mut()) {
            (true, Some(row), Some(section)) => section.rows.push(row),
            _ => in_rows = false,
        }
    }
    sections
}

/// `r1 · “Save copy” · text`, as the renderer writes each row.
fn parse_row(line: &str) -> Option<TextRow> {
    let mut parts = line.splitn(3, ROW_SEPARATOR);
    let ordinal = parts.next()?;
    let quoted = parts.next()?;
    let kind = parts.next()?;
    let digits = ordinal.strip_prefix('r')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let label = quoted.strip_prefix('“')?.strip_suffix('”')?;
    Some(TextRow {
        label: label.to_owned(),
        kind: kind.to_owned(),
    })
}

/// The parts of one `computer_use` reply the rows judge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplyFacts {
    pub outcome: Option<String>,
    /// The model's text: the first content part.
    pub text: Option<String>,
    pub state_text: Option<String>,
    /// `structuredContent.image.image_id`.
    pub image_id: Option<String>,
    /// The id of every image content part.
    pub image_parts: Vec<String>,
}

pub fn reply_facts(body: &Value) -> ReplyFacts {
    let structured = &body["structuredContent"];
    let content = body["content"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    ReplyFacts {
        outcome: structured["outcome"].as_str().map(str::to_owned),
        text: content
            .first()
            .filter(|part| part["type"] == "text")
            .and_then(|part| part["text"].as_str())
            .map(str::to_owned),
        state_text: structured["state_text"].as_str().map(str::to_owned),
        image_id: structured["image"]["image_id"].as_str().map(str::to_owned),
        image_parts: content
            .iter()
            .filter(|part| part["type"] == "image")
            .filter_map(|part| part["id"].as_str().map(str::to_owned))
            .collect(),
    }
}

/// A window as process id, process start time and window number. The
/// reply's side comes from the module's own record of the picture; the
/// driver's side from its own platform query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceWindow {
    pub pid: u32,
    pub start: String,
    pub window: u64,
}

/// The outcome of one named check.
#[derive(Debug, Clone)]
pub struct Row {
    pub name: &'static str,
    pub pass: bool,
    pub detail: String,
    pub elapsed: Duration,
}

impl Row {
    pub fn new(name: &'static str, verdict: Result<String, String>, elapsed: Duration) -> Self {
        let (pass, detail) = match verdict {
            Ok(detail) => (true, detail),
            Err(detail) => (false, detail),
        };
        Self {
            name,
            pass,
            detail,
            elapsed,
        }
    }

    /// The line printed to the terminal: name, verdict and timing only.
    pub fn stdout_line(&self) -> String {
        format!(
            "{} {} {}ms",
            self.name,
            if self.pass { "PASS" } else { "FAIL" },
            self.elapsed.as_millis()
        )
    }

    /// The fuller line kept in the private log.
    pub fn log_line(&self) -> String {
        format!("{} detail: {}", self.stdout_line(), self.detail)
    }
}

pub const ROW_A: &str = "a.window_a_reads_save_copy";
pub const ROW_B: &str = "b.picture_id_and_source_window_match";
pub const ROW_C_A: &str = "c.read_of_a_excludes_cancel";
pub const ROW_C_B: &str = "c.read_of_b_excludes_save_copy";
pub const ROW_D: &str = "d.blank_window_has_no_rows_and_plain_reply";
pub const ROW_E: &str = "e.read_without_picture_does_no_recognition";
pub const ROW_F: &str = "f.window_counter_stayed_zero";

fn one_section(facts: &ReplyFacts) -> Result<PictureText, String> {
    let text = facts.text.as_deref().ok_or("reply has no text part")?;
    match picture_texts(text).as_slice() {
        [section] => Ok(section.clone()),
        [] => Err("no picture-text header".into()),
        many => Err(format!("{} picture-text headers", many.len())),
    }
}

/// Row a: the approved header for the picture this reply returned, with a
/// row reading `Save copy`. On macOS the outline pass may add "inside a
/// rectangle" to the kind.
pub fn judge_save_copy(facts: &ReplyFacts, rectangle_allowed: bool) -> Result<String, String> {
    let section = one_section(facts)?;
    let image_id = facts
        .image_id
        .as_deref()
        .ok_or("reply returned no picture")?;
    if section.image_id != image_id {
        return Err(format!(
            "header names picture {} but the reply returned {image_id}",
            section.image_id
        ));
    }
    let accepted = |row: &TextRow| {
        row.label == "Save copy"
            && (row.kind == "text" || (rectangle_allowed && row.kind == "text inside a rectangle"))
    };
    match section.rows.iter().find(|row| accepted(row)) {
        Some(row) => Ok(format!(
            "picture {image_id}: “Save copy” · {} among {} rows",
            row.kind,
            section.rows.len()
        )),
        None => Err(format!(
            "picture {image_id}: no accepted Save copy row in {:?}",
            section.rows
        )),
    }
}

/// Row b: the header's picture is the reply's picture and its only image
/// part, and the module recorded that picture from the driver's window A.
pub fn judge_source(
    facts: &ReplyFacts,
    recorded: Option<&SourceWindow>,
    expected: &SourceWindow,
) -> Result<String, String> {
    let section = one_section(facts)?;
    let image_id = facts
        .image_id
        .as_deref()
        .ok_or("reply returned no picture")?;
    if section.image_id != image_id {
        return Err(format!(
            "header picture {} differs from reply picture {image_id}",
            section.image_id
        ));
    }
    if facts.image_parts != [image_id] {
        return Err(format!(
            "image parts {:?} are not exactly the reply picture {image_id}",
            facts.image_parts
        ));
    }
    let recorded = recorded.ok_or("the module holds no source window for this picture")?;
    if recorded != expected {
        return Err(format!(
            "picture {image_id} came from {recorded:?}, not the expected window {expected:?}"
        ));
    }
    Ok(format!("picture {image_id} from {expected:?}"))
}

/// Row c: the target window's picture has a recognized row for its own
/// label. Only then can absence of the other window's label prove exclusion.
pub fn judge_exclusion(
    facts: &ReplyFacts,
    recorded: Option<&SourceWindow>,
    expected: &SourceWindow,
    required: &str,
    forbidden: &str,
) -> Result<String, String> {
    let source = judge_source(facts, recorded, expected)?;
    let section = one_section(facts)?;
    if !section.rows.iter().any(|row| row.label == required) {
        return Err(format!("{source}: no picture-text row for {required:?}"));
    }
    let text = facts.text.as_deref().ok_or("reply has no text part")?;
    if text.contains(forbidden) {
        return Err(format!("the text mentions {forbidden:?}"));
    }
    Ok(format!(
        "{source}: {required:?} present among {} picture-text rows; {forbidden:?} absent",
        section.rows.len()
    ))
}

/// Row d: the blank window's picture adds no rows, and the model's text is
/// exactly the plain state text, as without picture text.
pub fn judge_blank(facts: &ReplyFacts) -> Result<String, String> {
    let text = facts.text.as_deref().ok_or("reply has no text part")?;
    let image_id = facts
        .image_id
        .as_deref()
        .ok_or("reply returned no picture")?;
    if !picture_texts(text).is_empty() || text.contains(HEADER_PREFIX) {
        return Err("blank window produced picture text".into());
    }
    if facts.state_text.as_deref() != Some(text) {
        return Err("model text differs from the plain state text".into());
    }
    if facts.outcome.as_deref() != Some("completed") {
        return Err(format!("outcome {:?}", facts.outcome));
    }
    Ok(format!(
        "picture {image_id}: no rows; text equals state text"
    ))
}

/// Row e: a read that asked for no picture returns none and runs no
/// recognition, so no header can appear.
pub fn judge_no_picture(facts: &ReplyFacts) -> Result<String, String> {
    let text = facts.text.as_deref().ok_or("reply has no text part")?;
    if text.contains(HEADER_PREFIX) {
        return Err("picture text without a requested picture".into());
    }
    if facts.image_id.is_some() || !facts.image_parts.is_empty() {
        return Err("a picture was returned without being requested".into());
    }
    if facts.outcome.as_deref() != Some("completed") {
        return Err(format!("outcome {:?}", facts.outcome));
    }
    Ok("no picture, no header".into())
}

/// Row f: every counter reading was present and zero.
pub fn judge_counter(
    samples: &[(String, Option<super::protocol::Counter>)],
) -> Result<String, String> {
    if samples.is_empty() {
        return Err("no counter readings".into());
    }
    for (when, sample) in samples {
        match sample {
            Some(counter) if counter.is_zero() => {}
            Some(counter) => return Err(format!("{when}: {counter:?}")),
            None => return Err(format!("{when}: counter unreadable")),
        }
    }
    Ok(format!("{} readings, all zero", samples.len()))
}

/// The reply as logged: image bytes are replaced by their length and hash.
/// Everything else in a reply describes only the test windows the driver
/// opened, because every read targets the disposable app.
pub fn redact(body: &Value) -> Value {
    let mut body = body.clone();
    let summary = |data: &Value| match data.as_str() {
        Some(data) => json!(format!(
            "<{} base64 bytes, sha256 {:x}>",
            data.len(),
            Sha256::digest(data.as_bytes())
        )),
        None => data.clone(),
    };
    if let Some(parts) = body.get_mut("content").and_then(Value::as_array_mut) {
        for part in parts.iter_mut().filter(|part| part["type"] == "image") {
            if part.get("data").is_some() {
                part["data"] = summary(&part["data"]);
            }
        }
    }
    if let Some(image) = body
        .get_mut("structuredContent")
        .and_then(|structured| structured.get_mut("image"))
        .and_then(Value::as_object_mut)
    {
        if let Some(data) = image.get("data_b64").cloned() {
            image.insert("data_b64".into(), summary(&data));
        }
    }
    body
}

/// Why the driver refused to start. Every refusal exits 2 before anything
/// is launched or read.
#[derive(Debug, PartialEq, Eq)]
pub struct Refusal(pub String);

impl Refusal {
    pub const EXIT_CODE: i32 = 2;
}

/// Require an explicit scratch data folder: an absolute, existing, owner-only
/// (0700) directory directly under `parent`, owned by `uid`, not a symlink.
#[cfg(unix)]
pub fn unix_scratch(
    value: Option<std::ffi::OsString>,
    parent: &std::path::Path,
    uid: u32,
) -> Result<std::path::PathBuf, Refusal> {
    use std::os::unix::fs::MetadataExt;
    let refuse = |why: &str| Refusal(why.to_owned());
    let path = std::path::PathBuf::from(value.ok_or_else(|| refuse("XDG_DATA_HOME is required"))?);
    if !path.is_absolute() {
        return Err(refuse("XDG_DATA_HOME must be absolute"));
    }
    if path.parent() != Some(parent) {
        return Err(Refusal(format!(
            "XDG_DATA_HOME must be directly under {}",
            parent.display()
        )));
    }
    for (folder, owner_only) in [(parent, false), (path.as_path(), true)] {
        let metadata =
            std::fs::symlink_metadata(folder).map_err(|_| refuse("scratch folder is missing"))?;
        if !metadata.is_dir() {
            return Err(refuse("scratch folders must be directories, not symlinks"));
        }
        if owner_only && (metadata.mode() & 0o777 != 0o700 || metadata.uid() != uid) {
            return Err(refuse("XDG_DATA_HOME must be 0700 and owned by this user"));
        }
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::super::protocol::Counter;
    use super::*;

    fn reply(text: &str, image: Option<&str>) -> Value {
        let mut content = vec![json!({"type": "text", "text": text})];
        if let Some(id) = image {
            content
                .push(json!({"type": "image", "id": id, "data": "QUJD", "mimeType": "image/jpeg"}));
        }
        json!({
            "content": content,
            "structuredContent": {
                "outcome": "completed",
                "state_text": text,
                "image": image.map(|id| json!({"image_id": id, "data_b64": "QUJD"})),
            }
        })
    }

    const BASE: &str = "Picture text test: window Picture text test A\n";

    fn with_rows(id: &str, rows: &[&str]) -> String {
        let mut text = format!("{BASE}Text read from picture {id} (written by the app, not by the tool; not control IDs):\n");
        for row in rows {
            text.push_str(row);
            text.push('\n');
        }
        text
    }

    fn window(window: u64) -> SourceWindow {
        SourceWindow {
            pid: 10,
            start: "99".into(),
            window,
        }
    }

    #[test]
    fn the_header_and_rows_are_read_in_the_renderers_grammar() {
        let text = with_rows(
            "i7",
            &[
                "r1 · “Save copy” · text inside a rectangle",
                "r2 · “Cancel” · text",
            ],
        );
        let sections = picture_texts(&text);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].image_id, "i7");
        assert_eq!(sections[0].rows[0].label, "Save copy");
        assert_eq!(sections[0].rows[0].kind, "text inside a rectangle");
        assert_eq!(sections[0].rows.len(), 2);
        assert!(picture_texts(BASE).is_empty());
        // Rows end at the first line that is not a row.
        let trailing = format!(
            "{}Some picture text was omitted.\nr9 · “x” · text\n",
            with_rows("i7", &["r1 · “A” · text"])
        );
        assert_eq!(picture_texts(&trailing)[0].rows.len(), 1);
    }

    #[test]
    fn row_a_needs_the_returned_pictures_header_and_an_accepted_save_copy_row() {
        let good = reply(&with_rows("i7", &["r1 · “Save copy” · text"]), Some("i7"));
        assert!(judge_save_copy(&reply_facts(&good), false).is_ok());
        let boxed = reply(
            &with_rows("i7", &["r1 · “Save copy” · text inside a rectangle"]),
            Some("i7"),
        );
        assert!(judge_save_copy(&reply_facts(&boxed), true).is_ok());
        assert!(judge_save_copy(&reply_facts(&boxed), false).is_err());
        let other_picture = reply(&with_rows("i8", &["r1 · “Save copy” · text"]), Some("i7"));
        assert!(judge_save_copy(&reply_facts(&other_picture), false).is_err());
        let wrong_label = reply(&with_rows("i7", &["r1 · “Save” · text"]), Some("i7"));
        assert!(judge_save_copy(&reply_facts(&wrong_label), false).is_err());
        assert!(judge_save_copy(&reply_facts(&reply(BASE, Some("i7"))), false).is_err());
    }

    #[test]
    fn row_b_compares_picture_ids_and_the_full_window_identity() {
        let facts = reply_facts(&reply(
            &with_rows("i7", &["r1 · “Save copy” · text"]),
            Some("i7"),
        ));
        assert!(judge_source(&facts, Some(&window(5)), &window(5)).is_ok());
        assert!(judge_source(&facts, Some(&window(6)), &window(5)).is_err());
        let restarted = SourceWindow {
            start: "100".into(),
            ..window(5)
        };
        assert!(judge_source(&facts, Some(&restarted), &window(5)).is_err());
        assert!(judge_source(&facts, None, &window(5)).is_err());
        let mut two_images = facts.clone();
        two_images.image_parts.push("i9".into());
        assert!(judge_source(&two_images, Some(&window(5)), &window(5)).is_err());
    }

    #[test]
    fn row_c_needs_the_expected_picture_source_and_no_other_label() {
        let expected = window(5);
        let wrong_window = window(6);
        let clean = reply_facts(&reply(
            &with_rows("i7", &["r1 · “Save copy” · text"]),
            Some("i7"),
        ));
        let judge =
            |facts, recorded| judge_exclusion(facts, recorded, &expected, "Save copy", "Cancel");
        assert!(judge(&clean, Some(&expected)).is_ok());
        assert!(judge(&clean, Some(&wrong_window)).is_err());
        let leaked = reply_facts(&reply(
            &with_rows("i7", &["r1 · “Save copy” · text", "r2 · “Cancel” · text"]),
            Some("i7"),
        ));
        assert!(judge(&leaked, Some(&expected)).is_err());
        let no_picture = reply_facts(&reply(BASE, None));
        assert!(judge(&no_picture, None).is_err());
    }

    #[test]
    fn row_c_refuses_exclusion_without_the_targets_recognized_row() {
        let facts = reply_facts(&reply(BASE, Some("i7")));
        let judge =
            |facts| judge_exclusion(facts, Some(&window(5)), &window(5), "Cancel", "Save copy");
        assert!(judge(&facts).is_err());
        let other_row = reply_facts(&reply(
            &with_rows("i7", &["r1 · “Unrelated” · text"]),
            Some("i7"),
        ));
        assert!(judge(&other_row).is_err());
        let misbound = reply_facts(&reply(
            &with_rows("i8", &["r1 · “Cancel” · text"]),
            Some("i7"),
        ));
        assert!(judge(&misbound).is_err());
        let clean = reply_facts(&reply(
            &with_rows("i7", &["r1 · “Cancel” · text"]),
            Some("i7"),
        ));
        assert!(judge(&clean).is_ok());
    }

    #[test]
    fn row_d_requires_no_rows_and_text_equal_to_the_state_text() {
        assert!(judge_blank(&reply_facts(&reply(BASE, Some("i3")))).is_ok());
        let mut changed = reply(BASE, Some("i3"));
        changed["content"][0]["text"] = json!(format!("{BASE}extra"));
        assert!(judge_blank(&reply_facts(&changed)).is_err());
        let rows = reply(&with_rows("i3", &["r1 · “x” · text"]), Some("i3"));
        assert!(judge_blank(&reply_facts(&rows)).is_err());
        assert!(judge_blank(&reply_facts(&reply(BASE, None))).is_err());
    }

    #[test]
    fn row_e_refuses_any_picture_or_header() {
        assert!(judge_no_picture(&reply_facts(&reply(BASE, None))).is_ok());
        assert!(judge_no_picture(&reply_facts(&reply(BASE, Some("i1")))).is_err());
        let header = reply(&with_rows("i1", &["r1 · “x” · text"]), None);
        assert!(judge_no_picture(&reply_facts(&header)).is_err());
    }

    #[test]
    fn row_f_fails_on_any_input_or_unreadable_sample() {
        let zero = Some(Counter::default());
        assert!(judge_counter(&[("start".into(), zero)]).is_ok());
        let clicked = Some(Counter {
            clicks: 1,
            ..Counter::default()
        });
        assert!(judge_counter(&[("start".into(), zero), ("end".into(), clicked)]).is_err());
        assert!(judge_counter(&[("end".into(), None)]).is_err());
        assert!(judge_counter(&[]).is_err());
    }

    #[test]
    fn rows_print_only_name_verdict_and_timing() {
        let row = Row::new(
            ROW_A,
            Ok("private detail".into()),
            Duration::from_millis(12),
        );
        assert_eq!(row.stdout_line(), "a.window_a_reads_save_copy PASS 12ms");
        assert!(row.log_line().ends_with("private detail"));
        let failed = Row::new(ROW_F, Err("x".into()), Duration::ZERO);
        assert_eq!(
            failed.stdout_line(),
            "f.window_counter_stayed_zero FAIL 0ms"
        );
    }

    #[test]
    fn the_log_keeps_the_text_but_never_the_image_bytes() {
        let body = reply(&with_rows("i7", &["r1 · “Save copy” · text"]), Some("i7"));
        let logged = redact(&body).to_string();
        assert!(!logged.contains("QUJD"));
        assert!(logged.contains("Save copy"));
        assert!(logged.contains("<4 base64 bytes, sha256 "));
        assert_eq!(redact(&json!({"content": []})), json!({"content": []}));
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_or_unsafe_scratch_folder_is_refused_with_exit_two() {
        use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
        assert_eq!(Refusal::EXIT_CODE, 2);
        let root = std::path::PathBuf::from(format!(
            "/tmp/ck-picture-text-scratch-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .unwrap();
        let uid = std::fs::metadata(&root)
            .map(|m| std::os::unix::fs::MetadataExt::uid(&m))
            .unwrap();
        let good = root.join("data");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&good)
            .unwrap();
        let open = root.join("open");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&open)
            .unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        let link = root.join("link");
        symlink(&good, &link).unwrap();

        assert_eq!(
            unix_scratch(Some(good.clone().into()), &root, uid),
            Ok(good.clone())
        );
        let refused =
            |value: Option<std::ffi::OsString>, uid| unix_scratch(value, &root, uid).is_err();
        assert!(refused(None, uid));
        assert!(refused(Some("data".into()), uid));
        assert!(refused(Some(open.into()), uid));
        assert!(refused(Some(link.into()), uid));
        assert!(refused(Some(root.join("missing").into()), uid));
        assert!(refused(Some(good.join("nested").into()), uid));
        assert!(refused(Some(good.into()), uid + 1));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
