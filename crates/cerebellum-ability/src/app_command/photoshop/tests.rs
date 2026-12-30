use serde_json::json;

use super::{PhotoshopExport, PhotoshopFormat};
use crate::app_command::{decode, AppCommand, CommandArgs, CommandReason, CommandReason::*};

fn export(raw: &str) -> PhotoshopExport {
    let CommandArgs::PhotoshopExport(export) =
        decode(AppCommand::PhotoshopExport, raw.as_bytes()).unwrap()
    else {
        panic!("the export decoder returned the wrong command arguments");
    };
    export
}

fn refused(command: AppCommand, raw: &str, field: &str, reason: CommandReason) {
    let error = decode(command, raw.as_bytes())
        .err()
        .expect("input must be refused");
    assert_eq!(
        (error.field.as_str(), error.reason),
        (field, reason),
        "{raw}"
    );
}

#[test]
fn documents_accepts_only_an_empty_object() {
    let cmd = AppCommand::PhotoshopDocuments;
    assert!(matches!(
        decode(cmd, b" { \n } "),
        Ok(CommandArgs::PhotoshopDocuments)
    ));
    refused(cmd, r#"{"private":1}"#, "", MemberUnknown);
    refused(
        cmd,
        r#"{"private":1,"priv\u0061te":2}"#,
        "",
        DuplicateMember,
    );
    refused(cmd, "[]", "", WrongType);
    refused(cmd, "null", "", WrongType);
    refused(cmd, "{} {}", "", NotJson);
}

#[test]
fn export_checks_document_and_format_and_defaults_only_jpeg_quality() {
    let png = export(r#"{"document":1,"format":"png"}"#);
    assert_eq!(png.document(), 1);
    assert_eq!(png.format(), PhotoshopFormat::Png);
    assert_eq!(png.name(), None);

    let jpeg = export(r#"{"document":2147483647,"format":"jpeg","name":"cover"}"#);
    assert_eq!(jpeg.document(), i32::MAX);
    assert_eq!(jpeg.format(), PhotoshopFormat::Jpeg { quality: 80 });
    assert_eq!(jpeg.name(), Some("cover"));
    for quality in [1, 100] {
        let jpeg = export(&format!(
            r#"{{"document":1,"format":"jpeg","quality":{quality}}}"#
        ));
        assert_eq!(jpeg.format(), PhotoshopFormat::Jpeg { quality });
    }

    let cmd = AppCommand::PhotoshopExport;
    for (raw, field, reason) in [
        (r#"{"format":"png"}"#, "/document", MemberMissing),
        (r#"{"document":1}"#, "/format", MemberMissing),
        (
            r#"{"document":1,"format":"jpg"}"#,
            "/format",
            ValueNotAllowed,
        ),
        (r#"{"document":1,"format":null}"#, "/format", WrongType),
        (
            r#"{"document":1,"format":"png","quality":80}"#,
            "/quality",
            ValueNotAllowed,
        ),
        (
            r#"{"document":1,"docum\u0065nt":2,"format":"png"}"#,
            "",
            DuplicateMember,
        ),
        (
            r#"{"document":1,"format":"jpeg","quality":50,"quality":60}"#,
            "",
            DuplicateMember,
        ),
        (
            r#"{"document":1,"format":"png","private":true}"#,
            "",
            MemberUnknown,
        ),
        ("null", "", WrongType),
    ] {
        refused(cmd, raw, field, reason);
    }

    for (value, reason) in [
        ("0", NumberOutOfRange),
        ("-1", NumberOutOfRange),
        ("2147483648", NumberOutOfRange),
        ("18446744073709551615", NumberOutOfRange),
        ("1.5", WrongType),
        ("1.0", WrongType),
        ("null", WrongType),
        (r#""1""#, WrongType),
    ] {
        refused(
            cmd,
            &format!(r#"{{"document":{value},"format":"png"}}"#),
            "/document",
            reason,
        );
    }
    for (value, reason) in [
        ("0", NumberOutOfRange),
        ("101", NumberOutOfRange),
        ("80.5", WrongType),
        ("null", WrongType),
        ("true", WrongType),
    ] {
        refused(
            cmd,
            &format!(r#"{{"document":1,"format":"jpeg","quality":{value}}}"#),
            "/quality",
            reason,
        );
    }
}

#[test]
fn name_rejects_paths_and_image_extensions_but_leaves_cleaning_for_later() {
    let raw = |name| json!({"document": 1, "format": "png", "name": name}).to_string();
    let cmd = AppCommand::PhotoshopExport;
    for name in ["a/b", "a\\b", ".", "..", "cover.PnG", "cover.JpG", ".jPeG"] {
        refused(cmd, &raw(json!(name)), "/name", NameInvalid);
    }
    for name in [
        "",
        " \u{200B}",
        "a.b",
        "cover?",
        "cover.",
        "CON",
        "...",
        "cover.png ",
        "x.png.psd",
    ] {
        assert_eq!(export(&raw(json!(name))).name(), Some(name));
    }
    let length_limit = "🖼".repeat(256);
    assert_eq!(
        export(&raw(json!(length_limit))).name(),
        Some(length_limit.as_str())
    );
    refused(
        cmd,
        &raw(json!(format!("{length_limit}a"))),
        "/name",
        LengthOutOfRange,
    );
    refused(cmd, &raw(json!(null)), "/name", WrongType);
}
