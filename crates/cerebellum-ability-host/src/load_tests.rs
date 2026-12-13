use crate::load::MAX_FUNCTION_BODY_BYTES;

use super::Module;

const EXPORTS: &str = r#"
    (memory (export "memory") 1)
    (func $alloc (export "ck_alloc") (param i32) (result i32) i32.const 0)
    (func (export "ck_invoke") (param i32 i32 i32 i32) (result i64) i64.const 0)
"#;

fn load(wat: &str) -> Result<Module, super::LoadError> {
    let bytes = wat::parse_str(wat).expect("the fixture must encode as WebAssembly");
    Module::load(&bytes)
}

fn accepted(body: &str) {
    assert!(load(&format!("(module {body})")).is_ok(), "{body}");
}

fn refused(body: &str) {
    let result = load(&format!("(module {body})"));
    assert_eq!(
        result.err().map(|error| error.code()),
        Some("ability_module_invalid"),
        "{body}"
    );
}

#[test]
fn accepts_import_free_module_and_optional_ck_call() {
    accepted(EXPORTS);
    accepted(&format!(
        r#"(import "ck" "call" (func (param i32 i32 i32 i32) (result i64))) {EXPORTS}"#
    ));
}

#[test]
fn rejects_a_function_body_over_one_mib() {
    // A body is its local declarations, operators, and final `end` opcode.
    for (operators, accepted) in [
        (MAX_FUNCTION_BODY_BYTES - 2, true),
        (MAX_FUNCTION_BODY_BYTES - 1, false),
    ] {
        let bytes = wat::parse_str(format!(
            "(module {EXPORTS} (func {}))",
            "nop ".repeat(operators)
        ))
        .unwrap();
        assert_eq!(Module::load(&bytes).is_ok(), accepted, "{operators} nops");
    }
}

#[test]
fn enforces_wasmi_global_count_at_compilation() {
    let globals = "(global i32 (i32.const 0))".repeat(1_000);
    let at_limit = wat::parse_str(format!("(module {EXPORTS} {globals})")).unwrap();
    assert!(Module::load(&at_limit).is_ok());
    let over_limit = wat::parse_str(format!(
        "(module {EXPORTS} {globals} (global i32 (i32.const 0)))"
    ))
    .unwrap();
    assert_eq!(Module::load(&over_limit).unwrap_err(), super::LoadError);
}

#[test]
fn rejects_other_imports_and_bad_ck_call_type() {
    for import in [
        r#"(import "ck" "extra" (func (param i32 i32 i32 i32) (result i64)))"#,
        r#"(import "wasi_snapshot_preview1" "fd_write" (func))"#,
        r#"(import "env" "clock" (func (result i64)))"#,
        r#"(import "ck" "call" (table 1 1 funcref))"#,
        r#"(import "ck" "call" (func (param i64 i32 i32 i32) (result i64)))"#,
        r#"(import "ck" "call" (func (param i32 i32 i32 i32) (result i32)))"#,
        r#"(import "ck" "call" (func (param i32 i32 i32 i32) (result i64)))
           (import "ck" "call" (func (param i32 i32 i32 i32) (result i64)))"#,
    ] {
        refused(&format!("{import} {EXPORTS}"));
    }
}

#[test]
fn rejects_missing_or_mistyped_required_exports() {
    refused(&EXPORTS.replace("(export \"ck_invoke\")", ""));
    refused(&EXPORTS.replace("(export \"ck_alloc\")", ""));
    refused(&EXPORTS.replace("(export \"memory\")", ""));
    refused(&EXPORTS.replace(
        "(memory (export \"memory\") 1)",
        "(memory 1) (func (export \"memory\"))",
    ));
    refused(&EXPORTS.replace("(param i32)", "(param i64)"));
    refused(&EXPORTS.replace("(result i64) i64.const 0", "(result i32) i32.const 0"));
}

#[test]
fn rejects_start_without_executing_guest_code() {
    refused(&format!("{EXPORTS} (func $start) (start $start)"));
}

#[test]
fn enforces_single_32_bit_memory_with_bounded_initial_size() {
    refused(&format!("{EXPORTS} (memory 1)"));
    refused(&EXPORTS.replace("(export \"memory\") 1", "(export \"memory\") i64 1"));
    refused(&EXPORTS.replace("(export \"memory\") 1", "(export \"memory\") 1025"));
    accepted(&EXPORTS.replace("(export \"memory\") 1", "(export \"memory\") 1024"));
}

#[test]
fn enforces_single_table_with_bounded_maximum() {
    refused(&format!(
        "{EXPORTS} (table 1 1 funcref) (table 1 1 funcref)"
    ));
    refused(&format!("{EXPORTS} (table 1 funcref)"));
    refused(&format!("{EXPORTS} (table 1 10001 funcref)"));
    accepted(&format!("{EXPORTS} (table 1 10000 funcref)"));
}

#[test]
fn checks_active_data_and_element_segments_against_initial_size() {
    accepted(&format!(
        r#"{EXPORTS} (table 1 2 funcref) (elem (i32.const 0) $alloc)
           (data (i32.const 65535) "x")"#
    ));
    refused(&format!(r#"{EXPORTS} (data (i32.const 65535) "xy")"#));
    refused(&format!(
        "{EXPORTS} (table 1 2 funcref) (elem (i32.const 1) $alloc)"
    ));
}

#[test]
fn accepts_mvp_and_each_allowed_proposal() {
    accepted(&format!(
        r#"{EXPORTS}
        (global $counter (export "counter") (mut i32) (i32.const 0))
        (data $passive "x")
        (func
            f32.const 0.5 drop
            i32.const 255 i32.extend8_s global.set $counter
            i32.const 0 i32.const 0 i32.const 1 memory.init $passive
            data.drop $passive)"#
    ));
}

#[test]
fn rejects_proposals_outside_the_sandbox_profile() {
    for body in [
        "(func (result i32) f32.const 1 i32.trunc_sat_f32_s)",
        "(func (result i32 i32) i32.const 0 i32.const 0)",
        "(func (result i32) i32.const 1 return_call $alloc)",
        "(func ref.null func drop)",
        "(global i32 (i32.add (i32.const 1) (i32.const 2)))",
        "(func v128.const i32x4 0 0 0 0 drop)",
    ] {
        refused(&format!("{EXPORTS} {body}"));
    }
}

#[test]
fn skips_section_payloads_when_looking_for_start() {
    let payload = "\\08".repeat(130);
    accepted(&format!(r#"{EXPORTS} (data (i32.const 0) "{payload}")"#));
}

#[test]
fn malformed_binaries_have_the_same_public_error() {
    for bytes in [
        b"(module)".as_slice(),
        b"\0asm\x01\0\0\0\x00\x80",
        b"\0asm\x01\0\0\0\x00\x80\x80\x80\x80\x10",
        b"\0asm\x01\0\0\0\x00\x03\x01a",
        b"\0asm\x01\0\0\0\xff\x00",
    ] {
        assert_eq!(
            Module::load(bytes).unwrap_err().code(),
            "ability_module_invalid"
        );
    }
}
