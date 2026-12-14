#![no_std]

const BROWSER: &[u8] = b"browser";
const NAVIGATE: &[u8] = br#"{"action":"navigate","url":"https://example.com","intent":"Read the example page title for an ability install check","severity":{"tier":1,"credential":false,"financial":false},"read_page":true,"max_bytes":4096}"#;
const UNKNOWN_OPERATION: &[u8] =
    br#"{"error":{"code":"unknown_operation","message":"This ability only supports page.title."}}"#;
const READ_FAILED: &[u8] = br#"{"error":{"code":"browser_read_failed","message":"The browser could not read the example page."}}"#;
const TITLE_UNAVAILABLE: &[u8] = br#"{"error":{"code":"title_unavailable","message":"The example page did not expose a title."}}"#;

// One host invocation owns this instance. Allow up to 1 MiB for the host's
// reply, plus space for the only operation name and its empty input object.
const ARENA_BYTES: usize = (1 << 20) + 64;
const OUTPUT_BYTES: usize = 2048;
static mut ARENA: [u8; ARENA_BYTES] = [0; ARENA_BYTES];
static mut USED: usize = 0;
static mut OUTPUT: [u8; OUTPUT_BYTES] = [0; OUTPUT_BYTES];

#[link(wasm_import_module = "ck")]
unsafe extern "C" {
    fn call(kind: *const u8, kind_len: usize, request: *const u8, request_len: usize) -> u64;
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}

#[unsafe(no_mangle)]
pub extern "C" fn ck_alloc(len: usize) -> *mut u8 {
    // The host allocates serially and never shares an instance between calls.
    unsafe {
        let start = USED;
        if len > ARENA_BYTES - start {
            core::arch::wasm32::unreachable();
        }
        USED = start + len;
        (&raw mut ARENA).cast::<u8>().add(start)
    }
}

/// # Safety
/// The operation bytes must be initialized in an allocation from `ck_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ck_invoke(
    op: *const u8,
    op_len: usize,
    _input: *const u8,
    _input_len: usize,
) -> u64 {
    if !same(
        unsafe { core::slice::from_raw_parts(op, op_len) },
        b"page.title",
    ) {
        return pack(UNKNOWN_OPERATION.as_ptr(), UNKNOWN_OPERATION.len());
    }
    // ck.call returns a pointer and length for a reply written into ck_alloc memory.
    let reply = unsafe {
        call(
            BROWSER.as_ptr(),
            BROWSER.len(),
            NAVIGATE.as_ptr(),
            NAVIGATE.len(),
        )
    };
    let reply =
        unsafe { core::slice::from_raw_parts((reply >> 32) as *const u8, reply as u32 as usize) };
    let Some(page) = member(reply, b"ok") else {
        return pack(READ_FAILED.as_ptr(), READ_FAILED.len());
    };
    if !succeeded(page) || !member(page, b"read_page").is_some_and(succeeded) {
        return pack(READ_FAILED.as_ptr(), READ_FAILED.len());
    }
    if let Some(title) = member(page, b"state_text").and_then(title) {
        return title_reply(title);
    }
    pack(TITLE_UNAVAILABLE.as_ptr(), TITLE_UNAVAILABLE.len())
}

fn pack(ptr: *const u8, len: usize) -> u64 {
    ((ptr as u64) << 32) | len as u64
}

fn title_reply(title: &[u8]) -> u64 {
    const PREFIX: &[u8] = br#"{"ok":{"title":""#;
    const SUFFIX: &[u8] = br#""}}"#;
    let len = PREFIX.len() + title.len() + SUFFIX.len();
    if len > OUTPUT_BYTES {
        return pack(TITLE_UNAVAILABLE.as_ptr(), TITLE_UNAVAILABLE.len());
    }
    // The already JSON-escaped title lives in ARENA. Preserve its bytes when
    // moving it between the quotes of the result, into a separate buffer.
    let out = (&raw mut OUTPUT).cast::<u8>();
    unsafe {
        core::ptr::copy_nonoverlapping(PREFIX.as_ptr(), out, PREFIX.len());
        core::ptr::copy_nonoverlapping(title.as_ptr(), out.add(PREFIX.len()), title.len());
        core::ptr::copy_nonoverlapping(
            SUFFIX.as_ptr(),
            out.add(PREFIX.len() + title.len()),
            SUFFIX.len(),
        );
    }
    pack(out, len)
}

fn succeeded(object: &[u8]) -> bool {
    matches!(
        member(object, b"outcome"),
        Some([b'"', b'o', b'k', b'"', ..])
    )
}

fn same(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| a == b)
}

// ck.call serializes its own compact JSON envelope. Find a direct member
// without treating a string or nested object from the page as an envelope key.
fn member<'a>(object: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let [b'{', rest @ ..] = object else {
        return None;
    };
    let mut rest = rest;
    let mut depth = 1;
    while let Some((&byte, tail)) = rest.split_first() {
        rest = tail;
        match byte {
            b'"' => {
                let (content, after) = quoted(rest, false)?;
                if depth == 1
                    && same(content, key)
                    && let [b':', value @ ..] = after
                {
                    return Some(value);
                }
                rest = after;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

// `body` starts after the opening quote. In first-line mode a JSON newline
// escape ends the line, but a literal backslash followed by `n` does not.
fn quoted(body: &[u8], first_line: bool) -> Option<(&[u8], &[u8])> {
    let mut i = 0;
    while let Some(&byte) = body.get(i) {
        match byte {
            b'\\' if first_line && body.get(i + 1) == Some(&b'n') => {
                return Some((body.get(..i)?, body.get(i + 2..)?));
            }
            b'\\' => i += 2,
            b'"' => return Some((body.get(..i)?, body.get(i + 1..)?)),
            _ => i += 1,
        }
    }
    None
}

fn title(value: &[u8]) -> Option<&[u8]> {
    let [b'"', body @ ..] = value else {
        return None;
    };
    let (header, _) = quoted(body, true)?;
    // The first line is `[title · ]URL · snapshot ID`. Find the separators
    // from the right so dots and quotes in the title survive unchanged.
    let before_snapshot = before_last(header, " · snapshot ".as_bytes())?;
    before_last(before_snapshot, " · ".as_bytes()).filter(|title| !title.is_empty())
}

fn before_last<'a>(bytes: &'a [u8], marker: &[u8]) -> Option<&'a [u8]> {
    let pos = bytes
        .windows(marker.len())
        .rposition(|window| same(window, marker))?;
    bytes.get(..pos)
}
