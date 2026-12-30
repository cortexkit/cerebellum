use std::{
    collections::{BTreeMap, HashSet},
    net::Ipv4Addr,
};

use serde_json::{Map, Value};

use crate::{canonical::canonical_grant_origin, label::shows_something, Token};

use super::{
    invalid, pointer, review, schema, valid_namespace, CheckedCommand, Grammar, OperationSchemas,
    PackageError, PackageReason::*,
};

pub(super) struct Checked<'a> {
    pub(super) name: &'a str,
    pub(super) namespace: Option<&'a str>,
    pub(super) operation_schemas: BTreeMap<String, OperationSchemas>,
    pub(super) commands: Vec<CheckedCommand>,
}

pub(super) fn check(manifest: &Value, grammar: Grammar) -> Result<Checked<'_>, PackageError> {
    let root = object(
        manifest,
        "",
        &[
            "format",
            "name",
            "version",
            "title",
            "operations",
            "reach",
            "platforms",
        ],
        // An installed package names its namespace in the catalog entry instead.
        if grammar.is_builtin() {
            &["namespace"]
        } else {
            &[]
        },
    )?;
    if string(&root["format"], "/format")? != "ck-ability/1" {
        return Err(invalid("/format", ValueUnknown));
    }
    let name = string(&root["name"], "/name")?;
    if !package_name(name) {
        return Err(invalid("/name", PatternMismatch));
    }
    if !version(string(&root["version"], "/version")?) {
        return Err(invalid("/version", VersionInvalid));
    }
    title(&root["title"], "/title")?;
    let namespace = root
        .get("namespace")
        .map(|value| {
            let namespace = string(value, "/namespace")?;
            if valid_namespace(namespace) {
                Ok(namespace)
            } else {
                Err(invalid("/namespace", PatternMismatch))
            }
        })
        .transpose()?;
    let operation_schemas = operations(&root["operations"], grammar)?;
    let declaration = reach(&root["reach"], grammar)?;
    let platforms = unique_strings(&root["platforms"], "/platforms", |value, field| {
        if matches!(value, "macos" | "windows" | "linux") {
            Ok(())
        } else {
            Err(invalid(field, ValueUnknown))
        }
    })?;
    if platforms.is_empty() {
        return Err(invalid("/platforms", CountOutOfRange));
    }
    let commands = match declaration {
        Some(declaration) => declaration.bind(&root["operations"], platforms)?,
        None => Vec::new(),
    };
    Ok(Checked {
        name,
        namespace,
        operation_schemas,
        commands,
    })
}

fn package_name(value: &str) -> bool {
    let Some((scope, name)) = value
        .strip_prefix('@')
        .and_then(|value| value.split_once('/'))
    else {
        return false;
    };
    fn part(value: &str, max: usize) -> bool {
        let alnum = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        value.len() <= max
            && value.as_bytes().first().copied().is_some_and(alnum)
            && value.bytes().all(|byte| alnum(byte) || byte == b'-')
    }
    part(scope, 64)
        && name
            .strip_prefix("ability-")
            .is_some_and(|name| part(name, 56))
}

fn version(value: &str) -> bool {
    fn digits(value: &str) -> bool {
        !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
    }
    fn no_leading_zero(value: &str) -> bool {
        value.len() == 1 || !value.starts_with('0')
    }
    let (core, prerelease) = value
        .split_once('-')
        .map_or((value, None), |(core, tail)| (core, Some(tail)));
    let mut parts = core.split('.');
    (0..3).all(|_| {
        parts
            .next()
            .is_some_and(|part| digits(part) && no_leading_zero(part))
    }) && parts.next().is_none()
        && prerelease.is_none_or(|tail| {
            tail.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    && (!digits(part) || no_leading_zero(part))
            })
        })
}

fn operations(
    value: &Value,
    grammar: Grammar,
) -> Result<BTreeMap<String, OperationSchemas>, PackageError> {
    let list = array(value, "/operations")?;
    if !(1..=64).contains(&list.len()) {
        return Err(invalid("/operations", CountOutOfRange));
    }
    let mut names = HashSet::new();
    let mut schemas = Vec::with_capacity(list.len());
    let mut defaults = schema::Defaults::default();
    for (index, operation) in list.iter().enumerate() {
        let field = format!("/operations/{index}");
        let operation = object(
            operation,
            &field,
            &["name", "title", "summary", "acts", "input", "output"],
            if grammar.allows_changes() {
                &["changes"]
            } else {
                &[]
            },
        )?;
        let name_field = format!("{field}/name");
        let name = string(&operation["name"], &name_field)?;
        if name.len() > 48 {
            return Err(invalid(name_field, LengthOutOfRange));
        }
        if !operation_name(name) {
            return Err(invalid(name_field, PatternMismatch));
        }
        if !names.insert(name) {
            return Err(invalid(name_field, NotUnique));
        }
        title(&operation["title"], &format!("{field}/title"))?;
        text(
            &operation["summary"],
            &format!("{field}/summary"),
            400,
            |s| s.chars().count(),
        )?;
        if !operation["acts"].is_boolean() {
            return Err(invalid(format!("{field}/acts"), WrongType));
        }
        let changes = operation.get("changes");
        if let Some(changes) = changes {
            if !changes.is_boolean() {
                return Err(invalid(format!("{field}/changes"), WrongType));
            }
            if changes != true || operation["acts"] != false {
                return Err(invalid(format!("{field}/changes"), ValueUnknown));
            }
        }
        let input = defaults.check_root(&operation["input"], &format!("{field}/input"), true)?;
        let output = if changes.is_some() {
            defaults.check_change_output(&operation["output"], &format!("{field}/output"))?
        } else {
            defaults.check_root(&operation["output"], &format!("{field}/output"), false)?
        };
        schemas.push((name, input, output));
    }
    defaults.validate()?;
    Ok(schemas
        .into_iter()
        .map(|(name, input, output)| (name.to_owned(), OperationSchemas { input, output }))
        .collect())
}

fn operation_name(value: &str) -> bool {
    let mut parts = value.split('.');
    let valid = |part: &str| {
        let mut bytes = part.bytes();
        bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
            && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    };
    parts.next().is_some_and(valid) && parts.next().is_none_or(valid) && parts.next().is_none()
}

fn reach(value: &Value, grammar: Grammar) -> Result<Option<review::Declaration<'_>>, PackageError> {
    let reach = object(
        value,
        "/reach",
        &["apps", "sites", "stores"],
        if grammar.allows_commands() {
            &["app_commands"]
        } else if grammar == Grammar::HostBuiltin(super::HostReach::MailAddress) {
            &["mail_address"]
        } else {
            &[]
        },
    )?;
    let apps = array(&reach["apps"], "/reach/apps")?;
    let mut titles = HashSet::new();
    for (index, app) in apps.iter().enumerate() {
        let field = format!("/reach/apps/{index}");
        let app = object(app, &field, &["title"], &["macos", "windows", "linux"])?;
        let title_field = format!("{field}/title");
        let title = title(&app["title"], &title_field)?;
        if !titles.insert(title) {
            return Err(invalid(title_field, NotUnique));
        }
        if app.len() == 1 {
            return Err(invalid(field, MemberMissing));
        }
        for (system, required, optional) in [
            ("macos", &["bundle_id"][..], &["team_id"][..]),
            ("windows", &["publisher", "exe"][..], &[][..]),
            ("linux", &["desktop_id"][..], &[][..]),
        ] {
            if let Some(identity) = app.get(system) {
                let field = format!("{field}/{system}");
                let identity = object(identity, &field, required, optional)?;
                for (key, value) in identity {
                    text(value, &pointer(&field, key), 255, str::len)?;
                }
            }
        }
    }
    let sites = unique_strings(&reach["sites"], "/reach/sites", origin)?;
    let stores = unique_strings(&reach["stores"], "/reach/stores", |value, field| {
        Token::parse(value)
            .ok_or_else(|| invalid(field, ValueUnknown))
            .map(|_| ())
    })?;
    let empty = apps.is_empty() && sites.is_empty() && stores.is_empty();
    if let Some(mail_address) = reach.get("mail_address") {
        match mail_address.as_bool() {
            Some(true) => (),
            Some(false) => return Err(invalid("/reach/mail_address", ValueUnknown)),
            None => return Err(invalid("/reach/mail_address", WrongType)),
        }
        if !empty {
            return Err(invalid("/reach", ReachMixed));
        }
        return Ok(None);
    }
    match reach.get("app_commands") {
        Some(commands) => {
            let declaration = review::check_declaration(commands)?;
            if !empty {
                return Err(invalid("/reach", ReachMixed));
            }
            Ok(Some(declaration))
        }
        None if empty => Err(invalid("/reach", ReachEmpty)),
        None => Ok(None),
    }
}

fn origin(value: &str, field: &str) -> Result<(), PackageError> {
    let canonical = canonical_grant_origin(value).ok_or_else(|| invalid(field, OriginInvalid))?;
    let authority = canonical
        .strip_prefix("https://")
        .ok_or_else(|| invalid(field, OriginInvalid))?;
    if canonical != value {
        return Err(invalid(field, OriginNotCanonical));
    }
    let host = authority.split(':').next().expect("split yields one part");
    if !valid_host(host) {
        return Err(invalid(field, OriginInvalid));
    }
    Ok(())
}

fn valid_host(host: &str) -> bool {
    let mut labels = host.split('.');
    let last = labels.next_back().expect("split yields one part");
    let numeric = last.bytes().all(|byte| byte.is_ascii_digit())
        || last
            .strip_prefix("0x")
            .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit()));
    // Rust's IPv4 parser requires exactly four decimal octets with no leading zeros.
    if numeric {
        return host.parse::<Ipv4Addr>().is_ok();
    }
    host.len() <= 253
        && labels.chain([last]).all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

pub(super) fn object<'a>(
    value: &'a Value,
    field: &str,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>, PackageError> {
    let object = value.as_object().ok_or_else(|| invalid(field, WrongType))?;
    if let Some(key) = object
        .keys()
        .find(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return Err(invalid(pointer(field, key), MemberUnknown));
    }
    if required.iter().any(|key| !object.contains_key(*key)) {
        return Err(invalid(field, MemberMissing));
    }
    Ok(object)
}

pub(super) fn array<'a>(value: &'a Value, field: &str) -> Result<&'a [Value], PackageError> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(field, WrongType))
}

pub(super) fn string<'a>(value: &'a Value, field: &str) -> Result<&'a str, PackageError> {
    value.as_str().ok_or_else(|| invalid(field, WrongType))
}

fn unique_strings<'a>(
    value: &'a Value,
    field: &str,
    check: impl Fn(&str, &str) -> Result<(), PackageError>,
) -> Result<&'a [Value], PackageError> {
    let list = array(value, field)?;
    let mut seen = HashSet::new();
    for (index, item) in list.iter().enumerate() {
        let field = format!("{field}/{index}");
        let item = string(item, &field)?;
        check(item, &field)?;
        if !seen.insert(item) {
            return Err(invalid(field, NotUnique));
        }
    }
    Ok(list)
}

fn title<'a>(value: &'a Value, field: &str) -> Result<&'a str, PackageError> {
    let title = text(value, field, MAX_TITLE_CHARS, |s| s.chars().count())?;
    // The person decides by titles, so none may look empty. An invisible
    // character inside a visible title is fine: many emoji carry one.
    if title.trim() != title || !shows_something(title) {
        return Err(invalid(field, TextControl));
    }
    Ok(title)
}

fn text<'a>(
    value: &'a Value,
    field: &str,
    max: usize,
    length: impl FnOnce(&str) -> usize,
) -> Result<&'a str, PackageError> {
    let text = string(value, field)?;
    if contains_control(text) {
        return Err(invalid(field, TextControl));
    }
    if !(1..=max).contains(&length(text)) {
        return Err(invalid(field, LengthOutOfRange));
    }
    Ok(text)
}

pub(crate) fn contains_control(text: &str) -> bool {
    text.chars().any(is_text_control)
}

/// The longest title a consent card shows.
pub const MAX_TITLE_CHARS: usize = 80;

/// Whether `c` is a control character or an invisible formatting character,
/// such as one that changes the direction of the text around it. Text that a
/// consent card shows contains neither.
pub fn is_text_control(c: char) -> bool {
    c.is_control() || format_control(c)
}

// Every Unicode 15.1.0 General_Category=Cf scalar, grouped by adjacent code points.
fn format_control(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{0600}'..='\u{0605}' | '\u{061C}' | '\u{06DD}' | '\u{070F}'
        | '\u{0890}'..='\u{0891}' | '\u{08E2}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}'
        | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{110BD}' | '\u{110CD}'
        | '\u{13430}'..='\u{1343F}' | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0001}' | '\u{E0020}'..='\u{E007F}'
    )
}
