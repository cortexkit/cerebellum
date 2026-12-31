use std::collections::HashMap;
use std::time::Instant;

use objc2_core_foundation::{
    CFAttributedString, CFBoolean, CFDictionary, CFNumber, CFString, CFType,
};

use super::{remaining, NotesError, NotesProcess};
use crate::ax_actions::{
    self, application, attr_element, attr_pairs, attributed_text_in_range, element_identifier,
    element_list, element_selected_range, element_string, element_text_value, select_element_range,
    AxTextAttribute,
};
use crate::ax_budget::bound_messages_until;
use crate::AxRetainedElement;

const MAX_TREE: usize = 4096;

pub struct FieldElement {
    element: AxRetainedElement,
    identifier: String,
    process: crate::apple_events::RunningProcess,
}

impl FieldElement {
    pub fn identifier(&self) -> &str {
        &self.identifier
    }
}

pub struct Field {
    pub text: String,
    pub runs: Vec<Run>,
    pub caret: Option<(usize, usize)>,
}

pub struct Run {
    pub range: (usize, usize),
    pub style_name: Option<String>,
    pub list_prefix: Option<String>,
    pub list_level: Option<u32>,
    pub attachment: Option<Attachment>,
    pub appearance: Vec<(String, String)>,
}

pub struct Attachment {
    pub role: Option<String>,
    pub subrole: Option<String>,
    pub kind_description: Option<String>,
    pub cells: Option<Vec<Vec<String>>>,
}

/// The name of every note's text field before macOS 27.
const UNNAMED_FIELD: &str = "Note Body Text View";

impl FieldElement {
    /// Whether the field's name leaves open which note it shows.
    pub fn is_unnamed(&self) -> bool {
        self.identifier == UNNAMED_FIELD
    }
}

impl NotesProcess {
    pub fn field_text(
        &self,
        field: &FieldElement,
        deadline: Instant,
    ) -> Result<String, NotesError> {
        let _budget = bound_messages_until(deadline);
        self.field_identity(field, deadline)?;
        element_text_value(&field.element)?.ok_or(NotesError::BadReply)
    }

    pub fn has_window(&self, deadline: Instant) -> Result<bool, NotesError> {
        let _budget = bound_messages_until(deadline);
        remaining(deadline)?;
        self.process.same_process()?;
        let app = application(self.pid())?;
        Ok(!element_list(&app, "AXWindows", 1)?.is_empty())
    }

    /// Return the only Notes text area in the focused window. With no focused
    /// window, hidden Notes can still report a single window.
    pub fn field_element(&self, deadline: Instant) -> Result<Option<FieldElement>, NotesError> {
        let _budget = bound_messages_until(deadline);
        remaining(deadline)?;
        self.process.same_process()?;
        let app = application(self.pid())?;
        let window =
            match ax_actions::element_attribute(&app, "AXFocusedWindow")?.and_then(attr_element) {
                Some(window) => window,
                None => {
                    let mut windows = element_list(&app, "AXWindows", 2)?;
                    if windows.len() != 1 {
                        return Ok(None);
                    }
                    windows.pop().ok_or(NotesError::NoWindow)?
                }
            };
        let mut pending = vec![window];
        // Different elements often have the same hash, so only equality tells that an
        // element was already here.
        let mut seen: HashMap<u64, Vec<AxRetainedElement>> = HashMap::new();
        let mut count = 0;
        let mut found = None;
        while let Some(element) = pending.pop() {
            remaining(deadline)?;
            let same_hash = seen.entry(element.identity_hash()).or_default();
            if same_hash.iter().any(|known| known.same_element(&element)) {
                continue;
            }
            #[cfg(feature = "desk-probe")]
            if !same_hash.is_empty() {
                println!("Two elements of the window have one hash");
            }
            same_hash.push(AxRetainedElement(element.0.clone()));
            count += 1;
            if count + pending.len() >= MAX_TREE {
                return Err(NotesError::Unavailable);
            }
            let role = element_string(&element, "AXRole")?;
            // The text is never in the lists of folders and notes, and those can have
            // thousands of elements, each of which costs a question.
            if matches!(role.as_deref(), Some("AXOutline" | "AXTable" | "AXToolbar")) {
                continue;
            }
            if role.as_deref() == Some("AXTextArea") {
                if let Some(identifier) = element_identifier(&element)? {
                    if identifier.starts_with("Note[id=") || identifier == UNNAMED_FIELD {
                        if found.is_some() {
                            return Ok(None);
                        }
                        found = Some(FieldElement {
                            element,
                            identifier,
                            process: self.process,
                        });
                    }
                }
                continue;
            }
            let limit = MAX_TREE - count - pending.len();
            pending.extend(element_list(&element, "AXChildren", limit)?);
        }
        Ok(found)
    }

    pub fn caret(
        &self,
        field: &FieldElement,
        deadline: Instant,
    ) -> Result<Option<(usize, usize)>, NotesError> {
        let _budget = bound_messages_until(deadline);
        self.field_identity(field, deadline)?;
        Ok(element_selected_range(&field.element)?)
    }

    pub fn read_field(&self, field: &FieldElement, deadline: Instant) -> Result<Field, NotesError> {
        let _budget = bound_messages_until(deadline);
        self.field_identity(field, deadline)?;
        let text = element_text_value(&field.element)?.ok_or(NotesError::BadReply)?;
        let length = text.encode_utf16().count();
        remaining(deadline)?;
        let mut runs = Vec::new();
        if length != 0 {
            let (attributed, slices) = attributed_text_in_range(&field.element, (0, length))?;
            if attributed != text {
                return Err(NotesError::BadReply);
            }
            for slice in slices {
                remaining(deadline)?;
                let mut run = Run {
                    range: slice.range,
                    style_name: None,
                    list_prefix: None,
                    list_level: None,
                    attachment: None,
                    appearance: Vec::new(),
                };
                for (key, value) in slice.attrs {
                    match key.as_str() {
                        "AXStyleName" | "AXTextStyle" => run.style_name = attr_text(&value),
                        "AXListItemPrefix" => run.list_prefix = attr_text(&value),
                        "AXListItemLevel" => {
                            run.list_level = value
                                .downcast_ref::<CFNumber>()
                                .and_then(CFNumber::as_i32)
                                .and_then(|n| n.try_into().ok())
                        }
                        "AXAttachment" => {
                            run.attachment = Some(read_attachment(attr_element(value), deadline)?)
                        }
                        // List positions and spelling are recomputed by the editor.
                        "AXListItemIndex" | "AXMisspelled" | "AXMarkedMisspelled"
                        | "AXAutocorrected" => (),
                        _ => {
                            if let Some(description) = appearance(&value, 0) {
                                run.appearance.push((key, description));
                            }
                        }
                    }
                }
                run.appearance.sort_unstable();
                runs.push(run);
            }
        }
        let caret = self.caret(field, deadline)?;
        Ok(Field { text, runs, caret })
    }

    pub fn set_range(
        &self,
        field: &FieldElement,
        range: (usize, usize),
        deadline: Instant,
    ) -> Result<(), NotesError> {
        let _budget = bound_messages_until(deadline);
        self.field_identity(field, deadline)?;
        remaining(deadline)?;
        Ok(select_element_range(&field.element, range)?)
    }

    pub fn write_selected_text(
        &self,
        field: &FieldElement,
        text: &str,
        deadline: Instant,
    ) -> Result<(), NotesError> {
        let _budget = bound_messages_until(deadline);
        self.field_identity(field, deadline)?;
        self.write_checked_selected_text(field, text, deadline, || {})
    }

    /// Send to an element whose current field and selection the caller already
    /// checked. Don't ask Notes to identify the field again after the caller
    /// has committed authorization for this one write.
    pub fn write_checked_selected_text(
        &self,
        field: &FieldElement,
        text: &str,
        deadline: Instant,
        issued: impl FnOnce(),
    ) -> Result<(), NotesError> {
        if field.process != self.process {
            return Err(NotesError::ProcessChanged);
        }
        self.process.same_process()?;
        let _budget = bound_messages_until(deadline);
        remaining(deadline)?;
        Ok(crate::ax_actions::write_element_text_on_issue(
            &field.element,
            AxTextAttribute::SelectedText,
            text,
            issued,
        )?)
    }

    fn field_identity(&self, field: &FieldElement, deadline: Instant) -> Result<(), NotesError> {
        remaining(deadline)?;
        self.process.same_process()?;
        if field.process != self.process
            || element_identifier(&field.element)?.as_deref() != Some(&field.identifier)
        {
            return Err(NotesError::ProcessChanged);
        }
        Ok(())
    }
}

/// Notes gives the mark of a list item as formatted text.
fn attr_text(value: &CFType) -> Option<String> {
    if let Some(text) = value.downcast_ref::<CFAttributedString>() {
        return text.string().map(|text| text.to_string());
    }
    value.downcast_ref::<CFString>().map(ToString::to_string)
}

fn appearance(value: &CFType, depth: usize) -> Option<String> {
    if let Some(text) = attr_text(value) {
        return Some(text);
    }
    if let Some(number) = value.downcast_ref::<CFNumber>() {
        return number.as_f64().map(|n| n.to_string());
    }
    if let Some(boolean) = value.downcast_ref::<CFBoolean>() {
        return Some(boolean.as_bool().to_string());
    }
    if let Some(dict) = value.downcast_ref::<CFDictionary>() {
        if depth >= 3 {
            return None;
        }
        let mut pairs = attr_pairs(dict);
        pairs.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        return pairs
            .into_iter()
            .map(|(key, value)| {
                let value = appearance(&value, depth + 1)?;
                Some(format!("{}:{key}{}:{value}", key.len(), value.len()))
            })
            .collect();
    }
    let desc = ax_actions::attribute_description(value)?;
    Some(without_addresses(&desc))
}

/// A CF description names the address of each object in it, which differs between
/// two readings of the same text.
fn without_addresses(description: &str) -> String {
    let mut parts = description.split("0x");
    let mut rest = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        rest.push_str(part.trim_start_matches(|c: char| c.is_ascii_hexdigit()));
    }
    rest
}

/// Notes gives a cell's text as its title. It could also be its value or stand in
/// an element below. A cell without any of them is empty.
fn cell_text(
    element: &AxRetainedElement,
    depth: usize,
    deadline: Instant,
) -> Result<Option<String>, NotesError> {
    remaining(deadline)?;
    for text in [
        element_string(element, "AXTitle")?,
        element_text_value(element)?,
    ] {
        if text.as_ref().is_some_and(|text| !text.is_empty()) {
            return Ok(text);
        }
    }
    if depth > 0 {
        for child in element_list(element, "AXChildren", 16)? {
            if let Some(text) = cell_text(&child, depth - 1, deadline)? {
                return Ok(Some(text));
            }
        }
    }
    Ok(None)
}

fn read_attachment(
    element: Option<AxRetainedElement>,
    deadline: Instant,
) -> Result<Attachment, NotesError> {
    let mut attachment = Attachment {
        role: None,
        subrole: None,
        kind_description: None,
        cells: None,
    };
    if let Some(element) = element {
        remaining(deadline)?;
        attachment.role = element_string(&element, "AXRole")?;
        attachment.subrole = element_string(&element, "AXSubrole")?;
        attachment.kind_description = element_string(&element, "AXRoleDescription")?;
        let mut tables = Vec::new();
        if attachment.role.as_deref() == Some("AXTable") {
            tables.push(element);
        } else {
            for child in element_list(&element, "AXChildren", 32)? {
                remaining(deadline)?;
                if element_string(&child, "AXRole")?.as_deref() == Some("AXTable") {
                    tables.push(child);
                }
            }
        }
        if tables.len() == 1 {
            let mut rows = Vec::new();
            for row in element_list(&tables[0], "AXRows", 1024)? {
                remaining(deadline)?;
                let mut cells = Vec::new();
                for cell in element_list(&row, "AXChildren", 1024)? {
                    remaining(deadline)?;
                    cells.push(cell_text(&cell, 4, deadline)?.unwrap_or_default());
                }
                rows.push(cells);
            }
            attachment.cells = Some(rows);
        }
    }
    Ok(attachment)
}
