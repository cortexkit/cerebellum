use std::fmt::Write;

use serde_json::Value;

use super::{
    invalid, push_member, review::COMMAND_MEMBERS, scan::Segment, schema::Keyword, PackageError,
    PackageReason,
};

pub(super) fn scan_error((reason, mut path): (PackageReason, Vec<Segment>)) -> PackageError {
    if reason == PackageReason::DuplicateMember {
        path.pop();
    }
    let mut walk = Walk::new();
    for segment in path {
        let known = match segment {
            Segment::Key(key) => walk.key(&key),
            Segment::Index(index) => walk.index(index),
        };
        if !known {
            break;
        }
    }
    invalid(walk.field, reason)
}

pub(super) fn validation_error(error: PackageError, manifest: &Value) -> PackageError {
    let mut walk = Walk::new();
    let mut node = manifest;
    // The validator uses escaped pointers. Recover the segment type from the
    // actual container so an object member spelled as digits isn't an index.
    for part in error.field.split('/').skip(1) {
        let next = match node {
            Value::Object(object) => {
                let key = part.replace("~1", "/").replace("~0", "~");
                object.get(&key).filter(|_| walk.key(&key))
            }
            Value::Array(items) => part
                .parse::<usize>()
                .ok()
                .and_then(|index| items.get(index).filter(|_| walk.index(index))),
            _ => None,
        };
        let Some(next) = next else { break };
        node = next;
    }
    invalid(walk.field, error.reason)
}

struct Walk {
    position: Position,
    field: String,
}

impl Walk {
    fn new() -> Self {
        Self {
            position: Position::Root,
            field: String::new(),
        }
    }

    fn key(&mut self, key: &str) -> bool {
        use Position::*;

        self.position = match (self.position, key) {
            (Root, "format" | "name" | "version" | "title") => End,
            (Root, "operations") => Operations,
            (Root, "reach") => Reach,
            (Root, "platforms") => Scalars,
            (Operation, "name" | "title" | "summary" | "acts") => End,
            (Operation, "input" | "output") => Schema,
            (Reach, "sites" | "stores") => Scalars,
            (Reach, "apps") => Apps,
            (Reach, "app_commands") => AppCommands,
            (App, "title") => End,
            (App, "macos") => MacIdentity,
            (App, "windows") => WindowsIdentity,
            (App, "linux") => LinuxIdentity,
            (MacIdentity, "bundle_id" | "team_id")
            | (WindowsIdentity, "publisher" | "exe")
            | (LinuxIdentity, "desktop_id") => End,
            (AppCommand, key) if COMMAND_MEMBERS.contains(&key) => End,

            // A schema keyword can be named even when it is misplaced. Never
            // descend into property names or objects inside literal values.
            (Schema, key) => match Keyword::parse(key) {
                Some(Keyword::Items) => Schema,
                Some(Keyword::AnyOf) => Schemas,
                Some(Keyword::Enum | Keyword::Required) => Scalars,
                Some(
                    Keyword::Type
                    | Keyword::Annotation
                    | Keyword::Default
                    | Keyword::Properties
                    | Keyword::AdditionalProperties
                    | Keyword::UniqueItems
                    | Keyword::ItemLimit
                    | Keyword::StringLimit
                    | Keyword::Format
                    | Keyword::IntegerLimit,
                ) => End,
                None => return false,
            },
            _ => return false,
        };
        push_member(&mut self.field, key);
        true
    }

    fn index(&mut self, index: usize) -> bool {
        use Position::*;

        self.position = match self.position {
            Operations => Operation,
            Apps => App,
            AppCommands => AppCommand,
            Schemas => Schema,
            Scalars => End,
            _ => return false,
        };
        write!(self.field, "/{index}").expect("writing to String");
        true
    }
}

#[derive(Clone, Copy)]
enum Position {
    Root,
    Operations,
    Operation,
    Reach,
    Apps,
    App,
    MacIdentity,
    WindowsIdentity,
    LinuxIdentity,
    AppCommands,
    AppCommand,
    Schemas,
    Schema,
    Scalars,
    End,
}
