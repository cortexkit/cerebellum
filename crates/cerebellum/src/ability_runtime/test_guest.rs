// ck_invoke forwards its input to ck.call("store", ...) and returns the
// resulting envelope. The guest must resume to return either envelope.
pub(crate) const STORE_GUEST: &[u8] = b"\x00asm\x01\x00\x00\x00\
    \x01\x0e\x02\x60\x04\x7f\x7f\x7f\x7f\x01\x7e\x60\x01\x7f\x01\x7f\
    \x02\x0b\x01\x02ck\x04call\x00\x00\x03\x03\x02\x01\x00\x05\x03\x01\x00\x01\
    \x06\x07\x01\x7f\x01\x41\x80\x02\x0b\
    \x07\x21\x03\x06memory\x02\x00\x08ck_alloc\x00\x01\x09ck_invoke\x00\x02\
    \x0a\x1a\x02\x0b\x00\x23\x00\x23\x00\x20\x00\x6a\x24\x00\x0b\
    \x0c\x00\x41\x00\x41\x05\x20\x02\x20\x03\x10\x00\x0b\
    \x0b\x0b\x01\x00\x41\x00\x0b\x05store";

// The same forwarding guest, calling the own-browser building block.
pub(super) const BROWSER_GUEST: &[u8] = b"\x00asm\x01\x00\x00\x00\
    \x01\x0e\x02\x60\x04\x7f\x7f\x7f\x7f\x01\x7e\x60\x01\x7f\x01\x7f\
    \x02\x0b\x01\x02ck\x04call\x00\x00\x03\x03\x02\x01\x00\x05\x03\x01\x00\x01\
    \x06\x07\x01\x7f\x01\x41\x80\x02\x0b\
    \x07\x21\x03\x06memory\x02\x00\x08ck_alloc\x00\x01\x09ck_invoke\x00\x02\
    \x0a\x1a\x02\x0b\x00\x23\x00\x23\x00\x20\x00\x6a\x24\x00\x0b\
    \x0c\x00\x41\x00\x41\x07\x20\x02\x20\x03\x10\x00\x0b\
    \x0b\x0d\x01\x00\x41\x00\x0b\x07browser";

/// A guest that calls each block in order, ignores intermediate replies, and
/// returns the last envelope unchanged. An aborted slot stops the sequence.
pub(crate) fn scripted(blocks: &[(&str, serde_json::Value)]) -> Vec<u8> {
    scripted_module(blocks, None)
}

/// A guest that calls each block in order, ignores every reply, and returns
/// `envelope`: its own reply, whatever the blocks answered.
#[cfg(feature = "test-support")]
pub(crate) fn scripted_returning(
    blocks: &[(&str, serde_json::Value)],
    envelope: &serde_json::Value,
) -> Vec<u8> {
    scripted_module(blocks, Some(envelope))
}

fn scripted_module(
    blocks: &[(&str, serde_json::Value)],
    envelope: Option<&serde_json::Value>,
) -> Vec<u8> {
    assert!(!blocks.is_empty());
    // Same import, allocator and exports as the forwarding guests, with the
    // allocation pointer at 16 KiB to leave room for the scripted requests.
    let mut module = b"\x00asm\x01\x00\x00\x00\
        \x01\x0e\x02\x60\x04\x7f\x7f\x7f\x7f\x01\x7e\x60\x01\x7f\x01\x7f\
        \x02\x0b\x01\x02ck\x04call\x00\x00\x03\x03\x02\x01\x00\x05\x03\x01\x00\x01\
        \x06\x08\x01\x7f\x01\x41\x80\x80\x01\x0b\
        \x07\x21\x03\x06memory\x02\x00\x08ck_alloc\x00\x01\x09ck_invoke\x00\x02"
        .to_vec();
    let mut data = Vec::new();
    let mut invoke = vec![0]; // no local variables
    for (index, (kind, arguments)) in blocks.iter().enumerate() {
        let kind_offset = data.len();
        data.extend_from_slice(kind.as_bytes());
        let args_offset = data.len();
        let args = serde_json::to_vec(arguments).unwrap();
        data.extend_from_slice(&args);
        for value in [kind_offset, kind.len(), args_offset, args.len()] {
            invoke.push(0x41); // i32.const
            leb(&mut invoke, value, true);
        }
        invoke.extend([0x10, 0]); // call the ck.call import
        if envelope.is_some() || index + 1 != blocks.len() {
            invoke.push(0x1a); // drop the intermediate envelope
        }
    }
    if let Some(envelope) = envelope {
        let envelope = serde_json::to_vec(envelope).unwrap();
        invoke.push(0x42); // i64.const: the offset and length, packed
        leb(&mut invoke, (data.len() << 32) | envelope.len(), true);
        data.extend(envelope);
    }
    invoke.push(0x0b);
    assert!(data.len() < 16 * 1024);
    let mut code = b"\x02\x0b\x00\x23\x00\x23\x00\x20\x00\x6a\x24\x00\x0b".to_vec();
    leb(&mut code, invoke.len(), false);
    code.extend(invoke);
    section(&mut module, 10, &code);
    let mut segment = b"\x01\x00\x41\x00\x0b".to_vec();
    leb(&mut segment, data.len(), false);
    segment.extend(data);
    section(&mut module, 11, &segment);
    module
}

fn section(module: &mut Vec<u8>, id: u8, contents: &[u8]) {
    module.push(id);
    leb(module, contents.len(), false);
    module.extend_from_slice(contents);
}

fn leb(bytes: &mut Vec<u8>, mut value: usize, signed: bool) {
    loop {
        let low = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 && (!signed || low & 0x40 == 0) {
            bytes.push(low);
            return;
        }
        bytes.push(low | 0x80);
    }
}
