use std::{collections::HashMap, time::Instant};

use cerebellum_ability::{
    filter::TaggedItem,
    ids::validate_id,
    items::{Note, NoteFolder, NoteSummary, NoteTextState, NoteTicks, NoteTicksReason},
    notes::{fold_search_text, render_field, Field},
    page::{build_page, validate_result, ScopeChoice},
    BoundScope, Item, Token, ValidatedArgs,
};
use serde_json::{json, Value};

use crate::ability::Refusal;

#[derive(Clone, Eq, PartialEq)]
pub(super) struct Folder {
    pub id: String,
    pub raw_id: String,
    pub title: String,
    pub account: String,
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    pub account_id: String,
    pub picker_detail: String,
    pub shared: Option<bool>,
}

pub(super) struct Flag {
    pub id: String,
    pub direct_member: bool,
    pub locked: bool,
}

pub(super) trait Session {
    fn folders(&mut self, end: Instant) -> Result<Vec<Folder>, Refusal>;
    fn container(&mut self, id: &str, end: Instant) -> Result<Option<String>, Refusal>;
    fn locked(&mut self, id: &str, end: Instant) -> Result<bool, Refusal>;
    fn facts(&mut self, id: &str, end: Instant) -> Result<NoteSummary, Refusal>;
    fn text(&mut self, id: &str, end: Instant) -> Result<String, Refusal>;
    fn field(
        &mut self,
        id: &str,
        plaintext: &str,
        end: Instant,
    ) -> Result<Result<Field, NoteTicksReason>, Refusal>;
    fn flags(&mut self, folder: &str, end: Instant) -> Result<Vec<Flag>, Refusal>;
    fn summaries(&mut self, folder: &str, end: Instant) -> Result<Vec<NoteSummary>, Refusal>;
    fn texts(&mut self, folder: &str, end: Instant) -> Result<Vec<(String, String)>, Refusal>;
}

pub(super) fn choices(folders: Vec<Folder>) -> Vec<ScopeChoice> {
    folders
        .into_iter()
        .filter(|f| validate_id("folder", &f.id).is_ok())
        .map(|f| ScopeChoice {
            id: f.id,
            label: f.title,
            account: None,
            kind: None,
            detail: Some(f.picker_detail),
        })
        .collect()
}

pub(super) fn read(
    source: &mut impl Session,
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    end: Instant,
    stopped: impl Fn() -> bool,
) -> Result<Option<Value>, Refusal> {
    let check = || {
        if stopped() || Instant::now() >= end {
            Err(Refusal::SourceTimeout)
        } else {
            Ok(())
        }
    };
    let result = (|| {
        check()?;
        let folders = picked_folders(source, scope, end)?;
        check()?;
        let value = match op {
            "folders.list" => page(
                op,
                args,
                scope,
                folders.into_values().map(|folder| {
                    Item::NoteFolder(NoteFolder {
                        id: folder.id,
                        title: Some(folder.title),
                        account: Some(folder.account),
                        shared: folder.shared,
                        truncated: Vec::new(),
                    })
                }),
                0,
            )?,
            "notes.list" => {
                let id = args.as_json()["folder"]
                    .as_str()
                    .ok_or(Refusal::ArgsInvalid)?;
                let folder = folders.get(id).ok_or(Refusal::OutOfScope)?;
                let (items, left_out) = list(source, folder, args, scope, end, check)?;
                page(
                    op,
                    args,
                    scope,
                    items.into_iter().map(Item::NoteSummary),
                    left_out,
                )?
            }
            "notes.get" => {
                let id = args.as_json()["id"].as_str().ok_or(Refusal::ArgsInvalid)?;
                get(source, id, &folders, scope, end, check)?
            }
            _ => return Err(Refusal::ArgsInvalid),
        };
        validate_result(Token::Notes, op, args, scope, value).map_err(|_| Refusal::SourceFailed)
    })();
    if stopped() {
        Ok(None)
    } else {
        check()?;
        result.map(Some)
    }
}

fn picked_folders(
    source: &mut impl Session,
    scope: &BoundScope,
    end: Instant,
) -> Result<HashMap<String, Folder>, Refusal> {
    let mut picked = HashMap::new();
    for folder in source.folders(end)? {
        if scope.contains(&folder.id) && picked.insert(folder.id.clone(), folder).is_some() {
            return Err(Refusal::SourceFailed);
        }
    }
    if picked.len() != scope.ids().len() {
        return Err(Refusal::ScopeStale);
    }
    Ok(picked)
}

fn page(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    items: impl IntoIterator<Item = Item>,
    left_out: usize,
) -> Result<Value, Refusal> {
    let page = build_page(
        Token::Notes,
        op,
        args,
        scope,
        items.into_iter().map(TaggedItem::from_item),
    )
    .map_err(|_| Refusal::SourceFailed)?;
    let mut value = serde_json::to_value(page).map_err(|_| Refusal::SourceFailed)?;
    if left_out != 0 {
        value["left_out"] = json!(left_out);
    }
    Ok(value)
}

fn list(
    source: &mut impl Session,
    folder: &Folder,
    args: &ValidatedArgs,
    scope: &BoundScope,
    end: Instant,
    check: impl Fn() -> Result<(), Refusal>,
) -> Result<(Vec<NoteSummary>, usize), Refusal> {
    let before = flags(source, &folder.raw_id, end)?;
    check()?;
    let summaries = source.summaries(&folder.raw_id, end)?;
    check()?;
    let query = args.as_json()["query"].as_str().map(fold_search_text);
    let texts = if query.is_some() {
        source
            .texts(&folder.raw_id, end)?
            .into_iter()
            .collect::<HashMap<_, _>>()
    } else {
        HashMap::new()
    };
    check()?;
    picked_folders(source, scope, end)?;
    check()?;
    let after = flags(source, &folder.raw_id, end)?;
    let left_out = before
        .iter()
        .filter(|(id, flag)| flag.locked && after.get(*id).is_some_and(|flag| flag.locked))
        .count();
    let mut items = Vec::new();
    for mut summary in summaries {
        check()?;
        if after.get(&summary.id).is_none_or(|flag| flag.locked) {
            continue;
        }
        if !before.get(&summary.id).is_some_and(|flag| !flag.locked) {
            continue;
        }
        if let Some(query) = &query {
            let matches =
                |value: &str| !query.is_empty() && fold_search_text(value).contains(query);
            if !summary.title.as_deref().is_some_and(matches)
                && !texts.get(&summary.id).is_some_and(|text| matches(text))
            {
                continue;
            }
        }
        summary.folder.clone_from(&folder.id);
        items.push(summary);
    }
    Ok((items, left_out))
}

fn flags(
    source: &mut impl Session,
    folder: &str,
    end: Instant,
) -> Result<HashMap<String, Flag>, Refusal> {
    let mut by_id = HashMap::new();
    for flag in source.flags(folder, end)? {
        if flag.direct_member && by_id.insert(flag.id.clone(), flag).is_some() {
            return Err(Refusal::SourceFailed);
        }
    }
    Ok(by_id)
}

fn get(
    source: &mut impl Session,
    id: &str,
    folders: &HashMap<String, Folder>,
    scope: &BoundScope,
    end: Instant,
    check: impl Fn() -> Result<(), Refusal>,
) -> Result<Value, Refusal> {
    let raw = source.container(id, end)?.ok_or(Refusal::ItemNotFound)?;
    let picked = folders
        .values()
        .find(|f| f.raw_id == raw)
        .ok_or(Refusal::ItemNotFound)?;
    check()?;
    if source.locked(id, end)? {
        return Err(Refusal::ItemNotFound);
    }
    check()?;
    let summary = source.facts(id, end)?;
    if summary.id != id {
        return Err(Refusal::SourceFailed);
    }
    check()?;
    let plaintext = source.text(id, end)?;
    check()?;
    if source.container(id, end)?.as_deref() != Some(&raw) {
        return Err(Refusal::ItemNotFound);
    }
    check()?;
    if source.locked(id, end)? {
        return Err(Refusal::ItemNotFound);
    }
    let field = source.field(id, &plaintext, end)?;
    let (text, contains, ticks, ticks_reason) = match &field {
        Ok(field) => {
            let (text, objects) = render_field(field);
            (text, objects, NoteTicks::Read, None)
        }
        Err(reason) => {
            // Plain text has one character for either, and doesn't say which.
            let text = plaintext.replace('\u{fffc}', "[table or attachment]");
            (text, Vec::new(), NoteTicks::NotRead, Some(*reason))
        }
    };
    check()?;
    let latest = picked_folders(source, scope, end)?;
    if latest
        .get(&picked.id)
        .is_none_or(|folder| folder.raw_id != raw)
    {
        return Err(Refusal::ItemNotFound);
    }
    check()?;
    if source.container(id, end)?.as_deref() != Some(&raw) {
        return Err(Refusal::ItemNotFound);
    }
    check()?;
    if source.locked(id, end)? {
        return Err(Refusal::ItemNotFound);
    }
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    let revision = cerebellum_ability::notes::revision::for_note(
        id,
        &picked.id,
        summary.changed_ms,
        &plaintext,
        field.as_ref().ok(),
    );
    let item = Note {
        id: summary.id,
        folder: picked.id.clone(),
        title: summary.title,
        created_ms: summary.created_ms,
        changed_ms: summary.changed_ms,
        shared: summary.shared,
        text_state: if text.is_empty() {
            NoteTextState::Empty
        } else {
            NoteTextState::Ok
        },
        text,
        ticks,
        ticks_reason,
        contains,
        truncated: Vec::new(),
    };
    let reply = json!({"item": Item::Note(item)});
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    let reply = {
        let mut reply = reply;
        reply["item"]["revision"] = json!(revision);
        reply
    };
    Ok(reply)
}

#[cfg(test)]
mod tests;
