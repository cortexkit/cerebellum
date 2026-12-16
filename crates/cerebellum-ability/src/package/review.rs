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
    command: Option<CheckedCommand>,
    reach_digest: String,
}

impl ReviewedManifest {
    pub fn commands(&self) -> &[CheckedCommand] {
        self.command.as_slice()
    }

    pub fn reach_digest(&self) -> &str {
        &self.reach_digest
    }
}

/// A host command bound to the package's sole acting operation.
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
        command: checked.command,
        reach_digest: reach_digest(&manifest),
    })
}

const COMMANDS: &str = "/reach/app_commands";
const PLATFORM: &str = "/reach/app_commands/0/platform";
const APP: &str = "/reach/app_commands/0/app";
const COMMAND: &str = "/reach/app_commands/0/command";
const OPERATION: &str = "/reach/app_commands/0/operation";
const OUTSIDE: &str = "/reach/app_commands/0/outside";
pub(super) const COMMAND_MEMBERS: &[&str] = &["platform", "app", "command", "operation", "outside"];

pub(super) struct Declaration<'a> {
    command: AppCommand,
    operation: &'a str,
}

pub(super) fn check_declaration(value: &Value) -> Result<Declaration<'_>, PackageError> {
    let [entry] = array(value, COMMANDS)? else {
        return Err(invalid(COMMANDS, CountOutOfRange));
    };
    let entry = object(entry, "/reach/app_commands/0", COMMAND_MEMBERS, &[])?;
    let platform = string(&entry["platform"], PLATFORM)?;
    let app = string(&entry["app"], APP)?;
    let command = string(&entry["command"], COMMAND)?;
    let operation = string(&entry["operation"], OPERATION)?;
    let outside = entry["outside"]
        .as_bool()
        .ok_or_else(|| invalid(OUTSIDE, WrongType))?;

    let allowed = AppCommand::MailCreateDraft;
    let spec = allowed.spec();
    for (matches, field) in [
        (platform == spec.platform, PLATFORM),
        (app == spec.app, APP),
        (command == spec.command, COMMAND),
        (outside == spec.outside, OUTSIDE),
    ] {
        if !matches {
            return Err(invalid(field, ValueUnknown));
        }
    }
    Ok(Declaration {
        command: allowed,
        operation,
    })
}

impl Declaration<'_> {
    pub(super) fn bind(
        self,
        operations: &Value,
        platforms: &[Value],
    ) -> Result<CheckedCommand, PackageError> {
        let [operation] = operations
            .as_array()
            .expect("checked operation list")
            .as_slice()
        else {
            return Err(invalid("/operations", CountOutOfRange));
        };
        if operation["name"] != self.operation {
            return Err(invalid(OPERATION, ValueUnknown));
        }
        if operation["acts"] != true {
            return Err(invalid("/operations/0/acts", CommandNotActing));
        }
        let [platform] = platforms else {
            return Err(invalid("/platforms", CountOutOfRange));
        };
        if platform != self.command.spec().platform {
            return Err(invalid("/platforms/0", ValueUnknown));
        }
        Ok(CheckedCommand {
            command: self.command,
            operation: self.operation.to_owned(),
        })
    }
}
