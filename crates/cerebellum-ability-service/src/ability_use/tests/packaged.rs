use std::{fs, time::Duration};

use cerebellum_ability::package::load_dir;
use cerebellum_ability_host::{CallHandler, CallKind, Cancel, Module, Outcome, ReplySlot};
use cortexkit_test_support::ScratchDir;

use super::*;

// Test-only WASM: echo the input as {"ok":<input>}. For the three-letter
// operation "ask", first send the input to ck.call("store", ...).
const GUEST: &[u8] = b"\x00asm\x01\x00\x00\x00\
    \x01\x0e\x02\x60\x04\x7f\x7f\x7f\x7f\x01\x7e\x60\x01\x7f\x01\x7f\
    \x02\x0b\x01\x02ck\x04call\x00\x00\
    \x03\x03\x02\x01\x00\
    \x05\x03\x01\x00\x01\
    \x06\x07\x01\x7f\x01\x41\x80\x02\x0b\
    \x07\x21\x03\x06memory\x02\x00\x08ck_alloc\x00\x01\x09ck_invoke\x00\x02\
    \x0a\x48\x02\
    \x0b\x00\x23\x00\x23\x00\x20\x00\x6a\x24\x00\x0b\
    \x3a\x00\x20\x01\x41\x03\x46\x04\x40\
    \x41\x00\x41\x05\x20\x02\x20\x03\x10\x00\x1a\x0b\
    \x41\xc6\x00\x20\x02\x20\x03\xfc\x0a\x00\x00\
    \x41\xc6\x00\x20\x03\x6a\x41\xfd\x00\x3a\x00\x00\
    \x42\x80\x80\x80\x80\x80\x08\x20\x03\xad\x7c\x42\x07\x7c\x0b\
    \x0b\x17\x02\x00\x41\x00\x0b\x05store\x00\x41\xc0\x00\x0b\x06{\"ok\":";

// Use the host bridge in place of this deny-all handler when testing guest
// dispatch. This handler cannot forward requests.
struct DenyHostCalls;

impl CallHandler for DenyHostCalls {
    fn call(&self, _: CallKind, _: Vec<u8>, reply: ReplySlot) {
        reply.abort("ability_unavailable");
    }
}

async fn invoke(module: Module, action: &'static str, input: Value) -> Outcome {
    tokio::task::spawn_blocking(move || {
        module.invoke(
            action,
            &serde_json::to_vec(&input).unwrap(),
            std::time::Instant::now() + Duration::from_secs(5),
            &Cancel::new(),
            &DenyHostCalls,
        )
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn guest_observes_prepared_defaults() {
    let folder = ScratchDir::new("packaged-guest-input");
    let path = folder.path().join("@acme/ability-window");
    fs::create_dir_all(&path).unwrap();
    fs::write(
        path.join("ability.json"),
        include_bytes!("../../../../cerebellum/tests/fixtures/test-ability-package.json"),
    )
    .unwrap();
    fs::write(path.join("module.wasm"), GUEST).unwrap();
    let package = load_dir(path).unwrap();
    let operation = &operations(&package)[0];
    let Ok(values::PreparedInput::Packaged { input, module }) =
        values::prepare(&package, operation, &json!({"from_ms":0,"to_ms":10}), None)
    else {
        panic!("expected a prepared package input");
    };
    let outcome = invoke(Module::load(module).unwrap(), "echo", input).await;
    assert_eq!(outcome.host_calls, 0);
    let envelope: Value = serde_json::from_slice(&outcome.result.unwrap()).unwrap();
    assert_eq!(envelope, json!({"ok":{"from_ms":0,"to_ms":10,"limit":3}}));
    assert!(values::check_output(&package, "echo", &envelope["ok"], None).is_ok());
}

#[tokio::test]
async fn test_guest_host_request_aborts_without_building_block_dispatch() {
    let outcome = invoke(Module::load(GUEST).unwrap(), "ask", json!({})).await;
    assert_eq!(outcome.host_calls, 1);
    assert!(matches!(
        outcome.result.unwrap_err(),
        cerebellum_ability_host::InvokeError::Aborted { code } if code == "ability_unavailable"
    ));
}
