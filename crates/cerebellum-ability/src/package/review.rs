use serde_json::Value;

use crate::app_command::AppCommand;

use super::{
    check_manifest, invalid,
    members::{array, object, string},
    reach_digest, read_manifest, redact, Grammar, PackageError,
    PackageReason::*,
};

/// A checked manifest's reach digest and command bindings, without an invocable package.
#[derive(Debug)]
pub struct ReviewedManifest {
    commands: Vec<CheckedCommand>,
    reach_digest: String,
}

impl ReviewedManifest {
    pub fn commands(&self) -> &[CheckedCommand] {
        &self.commands
    }

    pub fn reach_digest(&self) -> &str {
        &self.reach_digest
    }
}

/// A host command bound to an acting operation in the package.
#[derive(Debug)]
pub struct CheckedCommand {
    command: AppCommand,
    operation: String,
}

impl CheckedCommand {
    pub fn command(&self) -> AppCommand {
        self.command
    }

    pub fn operation(&self) -> &str {
        &self.operation
    }
}

/// Validate a manifest as an installed package, with review-only command declarations.
/// This does not load a module or grant authority to use a command.
pub fn review_manifest(bytes: &[u8]) -> Result<ReviewedManifest, PackageError> {
    let manifest = read_manifest(bytes, 0, Grammar::Review)?;
    let checked = check_manifest(&manifest, Grammar::Review)
        .map_err(|error| redact::validation_error(error, &manifest))?;
    Ok(ReviewedManifest {
        commands: checked.commands,
        reach_digest: reach_digest(&manifest),
    })
}

const COMMANDS: &str = "/reach/app_commands";
// Growing the host registry does not raise the limit for any one manifest.
const MAX_COMMANDS_PER_MANIFEST: usize = 2;
pub(super) const COMMAND_MEMBERS: &[&str] = &["platform", "app", "command", "operation", "outside"];

pub(super) struct Declaration<'a>(Vec<Entry<'a>>);

struct Entry<'a> {
    command: AppCommand,
    operation: &'a str,
}

pub(super) fn check_declaration(value: &Value) -> Result<Declaration<'_>, PackageError> {
    let entries = array(value, COMMANDS)?;
    if !(1..=MAX_COMMANDS_PER_MANIFEST).contains(&entries.len()) {
        return Err(invalid(COMMANDS, CountOutOfRange));
    }
    let mut checked: Vec<Entry<'_>> = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let entry = check_entry(entry, index)?;
        if checked.iter().any(|prior| prior.command == entry.command) {
            return Err(invalid(entry_field(index, "command"), BindingDuplicate));
        }
        checked.push(entry);
    }
    Ok(Declaration(checked))
}

fn entry_field(index: usize, member: &str) -> String {
    format!("{COMMANDS}/{index}/{member}")
}

fn check_entry(value: &Value, index: usize) -> Result<Entry<'_>, PackageError> {
    let entry = object(value, &format!("{COMMANDS}/{index}"), COMMAND_MEMBERS, &[])?;
    let platform = string(&entry["platform"], &entry_field(index, "platform"))?;
    let app = string(&entry["app"], &entry_field(index, "app"))?;
    let command = string(&entry["command"], &entry_field(index, "command"))?;
    let operation = string(&entry["operation"], &entry_field(index, "operation"))?;
    let outside = entry["outside"]
        .as_bool()
        .ok_or_else(|| invalid(entry_field(index, "outside"), WrongType))?;

    let unknown = |member| invalid(entry_field(index, member), ValueUnknown);
    let mut on_platform = AppCommand::ALL
        .into_iter()
        .filter(|candidate| candidate.spec().platform == platform)
        .peekable();
    if on_platform.peek().is_none() {
        return Err(unknown("platform"));
    }
    let mut in_app = on_platform
        .filter(|candidate| candidate.spec().app == app)
        .peekable();
    if in_app.peek().is_none() {
        return Err(unknown("app"));
    }
    let command = in_app
        .find(|candidate| candidate.spec().command == command)
        .ok_or_else(|| unknown("command"))?;
    if outside != command.spec().outside {
        return Err(unknown("outside"));
    }
    Ok(Entry { command, operation })
}

impl Declaration<'_> {
    pub(super) fn bind(
        self,
        operations: &Value,
        platforms: &[Value],
    ) -> Result<Vec<CheckedCommand>, PackageError> {
        let operations = operations.as_array().expect("checked operation list");
        if operations.len() != self.0.len() {
            return Err(invalid("/operations", CountOutOfRange));
        }
        let mut bound = Vec::with_capacity(operations.len());
        for (index, entry) in self.0.iter().enumerate() {
            let operation_index = operations
                .iter()
                .position(|operation| operation["name"] == entry.operation)
                .ok_or_else(|| invalid(entry_field(index, "operation"), ValueUnknown))?;
            if bound.contains(&operation_index) {
                return Err(invalid(entry_field(index, "operation"), BindingDuplicate));
            }
            bound.push(operation_index);
        }
        for (index, operation) in operations.iter().enumerate() {
            if operation["acts"] != true {
                return Err(invalid(
                    format!("/operations/{index}/acts"),
                    CommandNotActing,
                ));
            }
        }
        let [platform] = platforms else {
            return Err(invalid("/platforms", CountOutOfRange));
        };
        if self
            .0
            .iter()
            .any(|entry| platform != entry.command.spec().platform)
        {
            return Err(invalid("/platforms/0", ValueUnknown));
        }
        Ok(self
            .0
            .into_iter()
            .map(|entry| CheckedCommand {
                command: entry.command,
                operation: entry.operation.to_owned(),
            })
            .collect())
    }
}
