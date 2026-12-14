use std::{
    cell::Cell,
    fmt::Write,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use super::*;
use crate::ReplySlot;

const BUMP: &str = "
    global.get $allocations i32.const 1 i32.add global.set $allocations
    global.get $next
    global.get $next local.get $len i32.add global.set $next";
const OK: &str = "i64.const 549755813899"; // (128 << 32) | 11
const STORE_CALL: &str = "i32.const 0 i32.const 5 i32.const 32 i32.const 2 call $call";
const FOREVER: &str = "loop $again br $again end unreachable";
const LIMIT: Duration = Duration::from_secs(5);

fn packed_reply(ptr: u32, len: u32) -> String {
    format!("i64.const {ptr} i64.const 32 i64.shl i64.const {len} i64.or")
}

fn fixture(import: bool, declarations: &str, alloc: &str, invoke: &str) -> Vec<u8> {
    let import = if import {
        r#"(import "ck" "call" (func $call (param i32 i32 i32 i32) (result i64)))"#
    } else {
        ""
    };
    wat::parse_str(format!(
        r#"(module {import}
            (memory (export "memory") 1 1024)
            (global $next (mut i32) (i32.const 512))
            (global $allocations (mut i32) (i32.const 0))
            (data (i32.const 0) "storebrowsercomputerunknown")
            (data (i32.const 32) "{{}}")
            (data (i32.const 128) "{{\22ok\22:true}}")
            {declarations}
            (func (export "ck_alloc") (param $len i32) (result i32) {alloc})
            (func (export "ck_invoke")
                (param $op i32) (param $op_len i32) (param $input i32) (param $input_len i32)
                (result i64) {invoke}))"#
    ))
    .expect("valid fixture WAT")
}

fn load(import: bool, declarations: &str, alloc: &str, invoke: &str) -> Module {
    Module::load(&fixture(import, declarations, alloc, invoke)).expect("fixture loads")
}

fn no_calls(_: CallKind, _: Vec<u8>, _: ReplySlot) {
    panic!("the guest must not reach the handler");
}

impl<F: Fn(CallKind, Vec<u8>, ReplySlot)> CallHandler for F {
    fn call(&self, kind: CallKind, request: Vec<u8>, reply: ReplySlot) {
        self(kind, request, reply);
    }
}

fn run(module: &Module, handler: &dyn CallHandler) -> Outcome {
    module.invoke(
        "events.list",
        b"{}",
        Instant::now() + LIMIT,
        &Cancel::new(),
        handler,
    )
}

fn refusal(outcome: Outcome, code: &str, host_calls: u32) {
    assert_eq!(outcome.host_calls, host_calls);
    assert_eq!(outcome.result.unwrap_err().code(), code);
}

#[test]
fn discards_custom_sections_without_changing_invocation() {
    let wasm = load(false, r#"(@custom "debug" "metadata")"#, BUMP, OK);
    assert!(wasm.wasm.custom_sections().next().is_none());
    let outcome = run(&wasm, &no_calls);
    assert_eq!(outcome.host_calls, 0);
    assert_eq!(outcome.result.unwrap(), br#"{"ok":true}"#);
}

#[test]
fn bare_operation_and_input_reach_guest_and_reply_depends_on_host() {
    let op_prefix = i64::from_le_bytes(*b"events.l");
    let op_suffix = u16::from_le_bytes(*b"is");
    let input = i32::from_le_bytes(*b"[17]");
    let wasm = load(
        true,
        r#"(data (i32.const 160) "{\22ok\22:0}")"#,
        BUMP,
        &format!(
            r#"(local $reply i64)
                local.get $op_len i32.const 11 i32.ne if unreachable end
                local.get $op i32.const 512 i32.ne if unreachable end
                local.get $op i64.load i64.const {op_prefix} i64.ne if unreachable end
                local.get $op i32.load16_u offset=8 i32.const {op_suffix} i32.ne if unreachable end
                local.get $op i32.load8_u offset=10 i32.const 116 i32.ne if unreachable end
                local.get $input_len i32.const 4 i32.ne if unreachable end
                local.get $input i32.const 523 i32.ne if unreachable end
                local.get $input i32.load i32.const {input} i32.ne if unreachable end
                global.get $allocations i32.const 2 i32.ne if unreachable end
                i32.const 0 i32.const 5 local.get $input local.get $input_len call $call
                local.set $reply
                global.get $allocations i32.const 3 i32.ne if unreachable end
                local.get $reply i32.wrap_i64 i32.const 1 i32.ne if unreachable end
                i32.const 166
                local.get $reply i64.const 32 i64.shr_u i32.wrap_i64 i32.load8_u
                i32.store8
                {packed}"#,
            packed = packed_reply(160, 8),
        ),
    );
    for (digit, expected) in [(b'7', br#"{"ok":7}"#), (b'9', br#"{"ok":9}"#)] {
        let handler = |kind, request: Vec<u8>, reply: ReplySlot| {
            assert_eq!(kind, CallKind::Store);
            assert_eq!(request, b"[17]");
            reply.send(vec![digit]);
        };
        let outcome = wasm.invoke(
            "events.list",
            b"[17]",
            Instant::now() + LIMIT,
            &Cancel::new(),
            &handler,
        );
        assert_eq!(outcome.host_calls, 1);
        assert_eq!(outcome.result.unwrap(), expected);
    }
}

fn reply_fixture(reply: &[u8]) -> Module {
    let mut data = String::new();
    for byte in reply {
        write!(&mut data, "\\{byte:02x}").unwrap();
    }
    load(
        false,
        &format!(r#"(data (i32.const 256) "{data}")"#),
        BUMP,
        &packed_reply(256, reply.len() as u32),
    )
}

#[test]
fn reply_requires_exact_wrapper_members_on_the_wire() {
    for reply in [
        br#"{"ok":1,"error":{"code":"x","message":"y"}}"#.as_slice(),
        br#"{"error":{"code":"x","message":"y","extra":0}}"#,
        br#"{"ok":1,"ok":2}"#,
        br#"{"ok":1,"\u006fk":2}"#,
        br#"{"error":{"code":"x","code":"y","message":"z"}}"#,
        br#"{"error":{"code":"x","message":"y"},"error":{"code":"z","message":"w"}}"#,
        br#"{"error":{"code":1,"message":"y"}}"#,
        b"{\"ok\":\"\xff\"}",
        br#"{"ok":}"#,
    ] {
        refusal(
            run(&reply_fixture(reply), &no_calls),
            "ability_abi_violation",
            0,
        );
    }
    for reply in [
        br#" {"error": {"message": "escaped \" { \\ :", "code": "x:y"}} "#.as_slice(),
        br#"{"ok":{"nested":1,"nested":2}}"#,
        br#"{"ok":null}"#,
    ] {
        assert_eq!(run(&reply_fixture(reply), &no_calls).result.unwrap(), reply);
    }
}

#[test]
fn abi_violations_do_not_reach_handler() {
    let recursive_alloc = format!("{STORE_CALL} drop {BUMP}");
    let bad_reply_ptr = packed_reply(u32::MAX, 1);
    let bad_request_ptr = "i32.const 0 i32.const 5 i32.const -1 i32.const 1 call $call";
    let unknown_kind = "i32.const 20 i32.const 7 i32.const 32 i32.const 2 call $call";
    for (alloc, invoke) in [
        (BUMP, bad_reply_ptr.as_str()),
        ("i32.const 65535", OK),
        (&recursive_alloc, OK),
        (BUMP, bad_request_ptr),
        (BUMP, unknown_kind),
    ] {
        refusal(
            run(&load(true, "", alloc, invoke), &no_calls),
            "ability_abi_violation",
            0,
        );
    }
}

#[test]
fn reply_allocator_cannot_dispatch_a_call_either() {
    let alloc =
        format!("global.get $allocations i32.const 2 i32.eq if {STORE_CALL} drop end {BUMP}");
    let wasm = load(true, "", &alloc, STORE_CALL);
    let calls = Cell::new(0);
    let handle = |_, _: Vec<u8>, slot: ReplySlot| {
        calls.set(calls.get() + 1);
        slot.send(b"{}".to_vec());
    };
    refusal(run(&wasm, &handle), "ability_abi_violation", 1);
    assert_eq!(calls.get(), 1);
}

fn finite_loop(iterations: u32) -> String {
    format!(
        "(local $n i32)
         i32.const {iterations} local.set $n
         loop $again
            local.get $n i32.const 1 i32.sub local.tee $n br_if $again
         end"
    )
}

#[test]
fn fuel_slices_resume_the_same_guest_state() {
    assert_eq!(ABILITY_FUEL, 2_000_000_000);
    assert_eq!(ABILITY_FUEL_SLICE, 10_000_000);
    let bytes = fixture(false, "", BUMP, &format!("{} {OK}", finite_loop(1000)));
    let wasm = Module::load_with_fuel(&bytes, 20_000, 41).unwrap();
    let cancel = Cancel::new();
    let slices = Cell::new(0);
    let count_slice = || slices.set(slices.get() + 1);
    let mut guest =
        Execution::new(&wasm, Wait::new(&cancel, Instant::now() + LIMIT), &no_calls).unwrap();
    guest.after_slice = Some(&count_slice);
    assert_eq!(guest.run("events.list", b"{}").unwrap(), br#"{"ok":true}"#);
    assert!(slices.get() > 1);
}

#[test]
fn infinite_loops_exhaust_fuel_in_invoke_and_allocate() {
    let reply_alloc = format!("global.get $allocations i32.const 2 i32.eq if {FOREVER} end {BUMP}");
    for (import, alloc, invoke, calls) in [
        (false, BUMP, FOREVER, 0),
        (false, FOREVER, OK, 0),
        (true, &reply_alloc, STORE_CALL, 1),
    ] {
        let wasm = Module::load_with_fuel(&fixture(import, "", alloc, invoke), 2000, 41).unwrap();
        let handler = |_, _: Vec<u8>, slot: ReplySlot| slot.send(b"{}".to_vec());
        refusal(run(&wasm, &handler), "ability_fuel_exhausted", calls);
    }
}

#[test]
fn cancel_from_another_thread_stops_at_a_fuel_boundary() {
    let wasm = Module::load_with_fuel(&fixture(false, "", BUMP, FOREVER), 20_000, 41).unwrap();
    let cancel = Cancel::new();
    let (slice_tx, slice_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    thread::scope(|scope| {
        let other_thread = cancel.clone();
        scope.spawn(move || {
            slice_rx.recv_timeout(LIMIT).unwrap();
            other_thread.cancel();
            done_tx.send(()).unwrap();
        });
        let boundary = || {
            slice_tx.send(()).unwrap();
            done_rx.recv_timeout(LIMIT).unwrap();
        };
        let mut guest =
            Execution::new(&wasm, Wait::new(&cancel, Instant::now() + LIMIT), &no_calls).unwrap();
        guest.after_slice = Some(&boundary);
        assert_eq!(guest.run("events.list", b"{}"), Err(InvokeError::Cancelled));
        assert_eq!(guest.host_calls, 0);
    });
}

#[test]
fn cancellation_and_deadline_are_checked_on_entry() {
    let wasm = load(false, "", BUMP, OK);
    let cancel = Cancel::new();
    cancel.clone().cancel();
    refusal(
        wasm.invoke(
            "events.list",
            b"{}",
            Instant::now() + LIMIT,
            &cancel,
            &no_calls,
        ),
        "cancelled",
        0,
    );
    refusal(
        wasm.invoke(
            "events.list",
            b"{}",
            Instant::now() - LIMIT,
            &Cancel::new(),
            &no_calls,
        ),
        "ability_deadline",
        0,
    );
}

#[test]
fn a_running_guest_that_never_calls_host_still_hits_wall_deadline() {
    let wasm =
        Module::load_with_fuel(&fixture(false, "", BUMP, FOREVER), ABILITY_FUEL, 1000).unwrap();
    let outcome = wasm.invoke(
        "events.list",
        b"{}",
        Instant::now() + Duration::from_millis(50),
        &Cancel::new(),
        &no_calls,
    );
    refusal(outcome, "ability_deadline", 0);
}

#[test]
fn memory_growth_past_host_limit_traps_before_guest_gets_minus_one() {
    // Initial memory is one page; adding 1039 pages requests 65 MiB.
    let wasm = load(
        true,
        "",
        BUMP,
        &format!("i32.const 1039 memory.grow i32.const -1 i32.eq if {STORE_CALL} drop end {OK}"),
    );
    refusal(run(&wasm, &no_calls), "ability_memory_limit", 0);
}

#[test]
fn five_hundred_calls_dispatch_and_the_next_one_does_not_count() {
    for count in [500, 501] {
        let wasm = load(
            true,
            "",
            BUMP,
            &format!(
                "(local $n i32) i32.const {count} local.set $n
             loop $again
                {STORE_CALL} drop
                local.get $n i32.const 1 i32.sub local.tee $n br_if $again
             end
             global.get $allocations i32.const 502 i32.ne if unreachable end
             {OK}"
            ),
        );
        let calls = Cell::new(0);
        let handler = |kind, request: Vec<u8>, slot: ReplySlot| {
            assert_eq!(kind, CallKind::Store);
            assert_eq!(request, b"{}");
            calls.set(calls.get() + 1);
            slot.send(b"{}".to_vec());
        };
        let outcome = run(&wasm, &handler);
        assert_eq!(calls.get(), 500);
        assert_eq!(outcome.host_calls, 500);
        if count == 500 {
            assert_eq!(outcome.result.unwrap(), br#"{"ok":true}"#);
        } else {
            refusal(outcome, "ability_host_call_limit", 500);
        }
    }
}

#[test]
fn one_mib_limits_apply_before_guest_code_or_range_checks() {
    let oversized = 1_048_577;
    let never_enters_allocator = load(false, "", "unreachable", OK);
    let input = vec![b' '; oversized];
    refusal(
        never_enters_allocator.invoke(
            "events.list",
            &input,
            Instant::now() + LIMIT,
            &Cancel::new(),
            &no_calls,
        ),
        "ability_input_too_large",
        0,
    );

    let invoke_reply = load(false, "", BUMP, &packed_reply(u32::MAX, oversized as u32));
    refusal(run(&invoke_reply, &no_calls), "ability_output_too_large", 0);

    let request = load(
        true,
        "",
        BUMP,
        &format!("i32.const 0 i32.const 5 i32.const -1 i32.const {oversized} call $call"),
    );
    refusal(run(&request, &no_calls), "ability_output_too_large", 0);

    let alloc = format!("global.get $allocations i32.const 2 i32.eq if unreachable end {BUMP}");
    let call_reply = load(true, "", &alloc, STORE_CALL);
    let handler = |_, _: Vec<u8>, slot: ReplySlot| slot.send(vec![0; oversized]);
    refusal(run(&call_reply, &handler), "ability_output_too_large", 1);
}

#[test]
fn guest_trap_reports_only_a_kind() {
    let wasm = load(false, "", BUMP, "unreachable");
    let outcome = run(&wasm, &no_calls);
    assert_eq!(outcome.host_calls, 0);
    let error = outcome.result.unwrap_err();
    assert_eq!(
        error,
        InvokeError::Trapped {
            kind: TrapKind::Wasm(TrapCode::UnreachableCodeReached)
        }
    );
    assert_eq!(error.to_string(), "trapped");
}

fn held_reply_ends_without_answer(cancel_it: bool) {
    let wasm = load(
        true,
        "",
        BUMP,
        &format!("{STORE_CALL} drop {STORE_CALL} drop {OK}"),
    );
    let (slot_tx, slot_rx) = mpsc::channel();
    let (outcome_tx, outcome_rx) = mpsc::channel();
    let handler = |_, _: Vec<u8>, reply: ReplySlot| slot_tx.send(reply).unwrap();
    let cancel = Cancel::new();
    let deadline = Instant::now()
        + if cancel_it {
            2 * LIMIT
        } else {
            Duration::from_millis(500)
        };
    thread::scope(|scope| {
        scope.spawn(|| {
            let outcome = wasm.invoke("events.list", b"{}", deadline, &cancel, &handler);
            outcome_tx.send(outcome).unwrap();
        });
        let held = slot_rx.recv_timeout(LIMIT).unwrap();
        if cancel_it {
            cancel.cancel();
        }
        let outcome = outcome_rx
            .recv_timeout(LIMIT)
            .expect("must finish with the slot still held");
        let code = if cancel_it {
            "cancelled"
        } else {
            "ability_deadline"
        };
        refusal(outcome, code, 1);
        held.send(b"too late".to_vec());
        assert!(matches!(slot_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    });
}

#[test]
fn cancellation_wakes_an_invocation_waiting_for_a_held_slot() {
    held_reply_ends_without_answer(true);
}

#[test]
fn deadline_expires_while_a_reply_slot_is_held() {
    held_reply_ends_without_answer(false);
}

#[test]
fn abort_and_drop_end_invocation_with_their_codes() {
    let wasm = load(true, "", BUMP, &format!("{STORE_CALL} drop unreachable"));
    let abort = |_, _: Vec<u8>, slot: ReplySlot| slot.abort("consent_pending");
    let ignore = |_, _: Vec<u8>, _: ReplySlot| {};
    for (handler, code) in [
        (&abort as &dyn CallHandler, "consent_pending"),
        (&ignore as &dyn CallHandler, "ability_reply_dropped"),
    ] {
        assert_eq!(
            run(&wasm, handler),
            Outcome {
                host_calls: 1,
                result: Err(InvokeError::Aborted { code: code.into() }),
            }
        );
    }
}

#[test]
fn each_invocation_starts_with_initial_globals_and_memory() {
    let wasm = load(
        false,
        r#"(global $marker (mut i32) (i32.const 17)) (data (i32.const 255) "M")"#,
        BUMP,
        &format!(
            "global.get $marker i32.const 17 i32.ne if unreachable end
         i32.const 255 i32.load8_u i32.const 77 i32.ne if unreachable end
         i32.const 0 global.set $marker
         i32.const 255 i32.const 0 i32.store8
         {OK}"
        ),
    );
    for _ in 0..2 {
        assert_eq!(
            run(&wasm, &no_calls),
            Outcome {
                host_calls: 0,
                result: Ok(br#"{"ok":true}"#.to_vec())
            }
        );
    }
}
