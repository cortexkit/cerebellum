use std::{env, fs, hint::black_box, time::Instant};

use cerebellum_ability_host::Module;

// Leave space for the tar headers, alignment, manifest, and short guide.
const MAX_BYTES: usize = 10 * 1024 * 1024 - 4096;
const BODY_BYTES: usize = 1024 * 1024;

fn leb(mut n: usize, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push((n as u8 & 127) | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn section(out: &mut Vec<u8>, id: u8, data: &[u8]) {
    out.push(id);
    leb(data.len(), out);
    out.extend(data);
}

fn name(out: &mut Vec<u8>, name: &str) {
    leb(name.len(), out);
    out.extend(name.as_bytes());
}

fn module(types: usize, extra_count: usize, body: &[u8], pages: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(MAX_BYTES);
    out.extend(b"\0asm\x01\0\0\0");
    let mut ty = Vec::new();
    leb(types, &mut ty);
    ty.extend([0x60, 1, 0x7f, 1, 0x7f]); // ck_alloc
    ty.extend([0x60, 4, 0x7f, 0x7f, 0x7f, 0x7f, 1, 0x7e]); // ck_invoke
    ty.extend([0x60, 0, 0]); // probe function

    // Include distinct unused signatures so this is not just a deduplication test.
    for mut id in 0..types - 3 {
        if id < 740_000 {
            ty.extend([0x60, 10]);
            for _ in 0..10 {
                ty.push(0x7f - (id & 3) as u8);
                id >>= 2;
            }
            ty.push(0);
        } else {
            ty.extend([0x60, 0, 0]);
        }
    }
    section(&mut out, 1, &ty);
    let mut functions = Vec::new();
    leb(2 + extra_count, &mut functions);
    functions.extend([0, 1]);
    functions.resize(functions.len() + extra_count, 2);
    section(&mut out, 3, &functions);
    let mut memory = vec![1, 0];
    leb(pages, &mut memory);
    section(&mut out, 5, &memory);
    let mut exports = vec![3];
    for (n, kind, i) in [("memory", 2, 0), ("ck_alloc", 0, 0), ("ck_invoke", 0, 1)] {
        name(&mut exports, n);
        exports.extend([kind, i]);
    }
    section(&mut out, 7, &exports);
    let mut code = Vec::new();
    leb(2 + extra_count, &mut code);
    code.extend([4, 0, 0x41, 0, 0x0b, 4, 0, 0x42, 0, 0x0b]);
    for _ in 0..extra_count {
        leb(body.len(), &mut code);
        code.extend(body);
    }
    section(&mut out, 10, &code);
    out
}

fn fixture(shape: &str, amount: Option<usize>) -> Vec<u8> {
    match shape {
        "large-body" | "large-body-at-cap" => {
            let default = if shape == "large-body-at-cap" {
                BODY_BYTES
            } else {
                MAX_BYTES - 128
            };
            let mut body = vec![0];
            body.extend(std::iter::repeat_n(0x01, amount.unwrap_or(default) - 2));
            body.push(0x0b);
            module(3, 1, &body, 1)
        }
        "max-types" => module(amount.unwrap_or(1_000_000), 0, &[], 1),
        "max-memory" => module(3, 0, &[], 1024),
        "max-types-max-memory" => module(1_000_000, 0, &[], 1024),
        "max-types-nested" | "max-types-nested-max-memory" => {
            let count = 26_666;
            let mut body = vec![0];
            for _ in 0..count {
                body.extend([0x02, 0x40]);
            }
            body.resize(body.len() + count + 1, 0x0b);
            module(
                1_000_000,
                1,
                &body,
                if shape.ends_with("max-memory") {
                    1024
                } else {
                    1
                },
            )
        }
        "max-locals" => {
            let mut body = vec![1];
            leb(30_000, &mut body);
            body.push(0x7f);
            body.resize(40, 0x01); // Meet Wasmi's code-size minimum average.
            body.push(0x0b);
            module(3, amount.unwrap_or(9_998), &body, 1)
        }
        "local-lookups-multi" => {
            let mut body = Vec::with_capacity(BODY_BYTES);
            leb(30_000, &mut body);
            for _ in 0..30_000 {
                body.extend([1, 0x7f]);
            }
            // Force a binary search through all local groups for each access.
            while body.len() + 5 < BODY_BYTES {
                body.push(0x20);
                leb(29_999, &mut body);
                body.push(0x1a);
            }
            body.resize(BODY_BYTES - 1, 0x01);
            body.push(0x0b);
            module(3, 9, &body, 1)
        }
        "custom-payload" => {
            let mut out = module(3, 0, &[], 1);
            let mut payload = vec![4, b'n', b'a', b'm', b'e'];
            payload.resize(MAX_BYTES - out.len() - 5, 0);
            section(&mut out, 0, &payload);
            out
        }
        "custom-count" => {
            let mut out = module(3, 0, &[], 1);
            while out.len() + 3 <= MAX_BYTES {
                out.extend([0, 1, 0]); // Empty name and payload.
            }
            out
        }
        "branch-table" => {
            let count = amount.unwrap_or(79);
            // Read a nonconstant selector and emit many branch targets.
            let mut body = vec![0, 0x02, 0x40, 0x3f, 0, 0x0e];
            leb(130_000, &mut body);
            body.resize(body.len() + 130_001, 0);
            body.extend([0x0b, 0x0b]);
            module(3, count, &body, 1)
        }
        "nested-blocks" | "nested-blocks-at-cap" => {
            let default = if shape == "nested-blocks-at-cap" {
                (BODY_BYTES - 2) / 3
            } else {
                (MAX_BYTES - 128) / 3
            };
            let count = amount.unwrap_or(default);
            let mut body = vec![0];
            for _ in 0..count {
                body.extend([0x02, 0x40]);
            }
            body.resize(body.len() + count + 1, 0x0b);
            if shape == "nested-blocks-at-cap" {
                body.pop();
                body.resize(BODY_BYTES - 1, 0x01);
                body.push(0x0b);
            }
            module(3, 1, &body, 1)
        }
        "nested-ifs-at-cap" | "nested-ifs-multi" | "nested-ifs-multi-max-memory" => {
            let count = (BODY_BYTES - 2) / 5;
            let mut body = vec![0];
            for _ in 0..count {
                // memory.size gives each `if` a nonconstant condition.
                body.extend([0x3f, 0, 0x04, 0x40]);
            }
            body.resize(body.len() + count, 0x0b);
            body.resize(BODY_BYTES - 1, 0x01);
            body.push(0x0b);
            let functions = if shape == "nested-ifs-at-cap" { 1 } else { 9 };
            let pages = if shape.ends_with("max-memory") {
                1024
            } else {
                1
            };
            module(3, functions, &body, pages)
        }
        _ => unreachable!("unknown fixture {shape}"),
    }
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [command, shape, path, rest @ ..] if command == "generate" => {
            let bytes = fixture(shape, rest.first().map(|n| n.parse().unwrap()));
            assert!(bytes.len() <= MAX_BYTES, "{} bytes", bytes.len());
            fs::write(path, bytes).unwrap();
        }
        [command, path] if command == "measure" => {
            let bytes = fs::read(path).unwrap();
            let start = Instant::now();
            let result = black_box(Module::load(black_box(&bytes)));
            let elapsed = start.elapsed().as_secs_f64();
            println!(
                "bytes={} load_s={elapsed:.6} accepted={}",
                bytes.len(),
                result.is_ok()
            );
        }
        _ => panic!("generate SHAPE PATH [AMOUNT] | measure PATH"),
    }
}
