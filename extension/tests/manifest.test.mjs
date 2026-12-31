import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { classifyCommand, resolveParams, runtimeDigest, verifyRuntime } from "../commands.mjs";
import { CHOOSE_OPTION, RUNTIME_FUNCTION_SHA256 } from "../runtime-functions.mjs";
import { bounded } from "../errors.mjs";

const manifest = JSON.parse(await readFile(new URL("../manifest.json", import.meta.url), "utf8"));

test("MV3 module manifest pins the native host's independently derived extension id", () => {
  const hex = createHash("sha256").update(Buffer.from(manifest.key, "base64")).digest("hex").slice(0, 32);
  const id = [...hex].map(nibble => String.fromCharCode("a".charCodeAt(0) + parseInt(nibble, 16))).join("");
  assert.equal(id, "ffbopfgglnaaeofdlccenjbaclhhfemi");
  assert.equal(manifest.manifest_version, 3);
  assert.equal(manifest.background.type, "module");
  for (const permission of ["debugger", "tabGroups", "nativeMessaging", "webRequest"]) assert.ok(manifest.permissions.includes(permission));
  assert.ok(!manifest.permissions.includes("webRequestBlocking"));
  assert.equal(manifest.content_scripts, undefined);
});

test("every icon the manifest names is a PNG of that size", async () => {
  // Chrome refuses to load an extension that names a missing icon.
  const icons = [...Object.entries(manifest.icons), ...Object.entries(manifest.action.default_icon)];
  assert.ok(icons.length);
  for (const [size, path] of icons) {
    const png = await readFile(new URL(`../${path}`, import.meta.url));
    assert.equal(png.toString("latin1", 1, 4), "PNG", path);
    assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], [Number(size), Number(size)], path);
  }
});

test("runtime function pins fail closed and use independently computed SHA-256", async () => {
  const declaration = "function() { return true; }";
  const digest = createHash("sha256").update(declaration).digest("hex");
  assert.equal(await runtimeDigest(declaration), digest);
  const command = { method: "Runtime.callFunctionOn", params: { objectId: "object", functionDeclaration: declaration, returnByValue: true } };
  await assert.rejects(verifyRuntime(command), { reason: "unsupported_cdp_method" });
  await verifyRuntime(command, [digest]);
  await assert.rejects(verifyRuntime({ ...command, params: { ...command.params, functionDeclaration: declaration + " " } }, [digest]), { reason: "unsupported_cdp_method" });
  for (const params of [
    { expression: "window.focus()", returnByValue: true },
    { expression: "window.devicePixelRatio", returnByValue: true },
  ]) assert.throws(() => classifyCommand({ method: "Runtime.evaluate", params }), { reason: "unsupported_cdp_method" });
  assert.throws(() => classifyCommand({ ...command, params: { ...command.params, arguments: [] } }), { reason: "unsupported_cdp_method" });
});

test("result references cannot traverse prototypes or refer to absent results", () => {
  for (const value of [{ $result: 0, path: [] }, { $result: -1, path: [] }, { $result: 0, path: ["__proto__"] }, { $result: 0, path: ["constructor"] }]) {
    assert.throws(() => resolveParams(value, value.$result === 0 && value.path.length ? [{ result: {} }] : []), { reason: "invalid_result_reference" });
  }
});

test("named phase deadlines reject a stuck operation", async () => {
  await assert.rejects(bounded(new Promise(() => {}), "attach", 1), { reason: "attach_deadline" });
});


test("documented Runtime pins match the executable list", async () => {
  const protocol = await readFile(new URL("../PROTOCOL.md", import.meta.url), "utf8");
  const block = protocol.match(/<!-- runtime-function-sha256 -->\s*```json\s*([\s\S]*?)\s*```\s*<!-- \/runtime-function-sha256 -->/);
  assert.ok(block, "named Runtime pin list must be documented");
  assert.deepEqual(JSON.parse(block[1]), [...RUNTIME_FUNCTION_SHA256]);
  assert.ok(RUNTIME_FUNCTION_SHA256.every(pin => /^[a-f0-9]{64}$/.test(pin)));
});

test("the exact admitted CDP subset excludes broader driver commands", () => {
  for (const method of ["Page.getNavigationHistory", "Page.getFrameTree", "Page.getLayoutMetrics", "Page.captureScreenshot", "Accessibility.enable", "Accessibility.getFullAXTree", "DOM.enable", "DOM.getFlattenedDocument", "DOM.getOuterHTML", "DOM.getContentQuads", "DOM.getNodeForLocation", "DOM.resolveNode", "Runtime.enable", "Input.dispatchMouseEvent", "Input.dispatchKeyEvent", "Input.insertText", "DOM.focus"]) {
    assert.ok(["read", "input"].includes(classifyCommand({ method, params: method === "DOM.getNodeForLocation" ? { x: 1.25, y: 1.25 } : {} })));
  }
  assert.equal(classifyCommand({ method: "Page.navigate", params: { url: "http://localhost/" } }), "navigate");
  assert.equal(classifyCommand({ method: "Emulation.setFocusEmulationEnabled", params: { enabled: true } }), "input");
  assert.equal(classifyCommand({ method: "DOM.scrollIntoViewIfNeeded", params: { backendNodeId: 9 } }), "input");
  assert.equal(classifyCommand({ method: "DOM.getOuterHTML", params: { backendNodeId: 9 } }), "read");
  for (const method of ["Runtime.resolveNode", "Runtime.evaluate", "Page.enable", "Page.createIsolatedWorld", "DOM.getDocument", "Accessibility.getRootAXNode", "Input.dispatchTouchEvent", "Target.setAutoAttach", "Network.enable"]) {
    assert.throws(() => classifyCommand({ method, params: {} }), { reason: "unsupported_cdp_method" });
  }
});


test("caller Runtime declarations match their pins and a one-byte change refuses", async () => {
  const { DECLARATIONS } = await import("./functions-fixture.mjs");
  const protocol = await readFile(new URL("../PROTOCOL.md", import.meta.url), "utf8");
  const names = ["SELECT", "APPEND_CARET"];
  assert.equal(RUNTIME_FUNCTION_SHA256.length, names.length);
  for (const [index, name] of names.entries()) {
    const declaration = DECLARATIONS[name];
    const documented = protocol.match(new RegExp(`const ${name} = ("[^"\\n]*");`));
    assert.ok(documented, `missing documented ${name} declaration`);
    assert.equal(JSON.parse(documented[1]), declaration);
    assert.equal(createHash("sha256").update(declaration, "utf8").digest("hex"), RUNTIME_FUNCTION_SHA256[index]);
    const command = { method: "Runtime.callFunctionOn", params: { objectId: "object", functionDeclaration: declaration, returnByValue: true } };
    await verifyRuntime(command);
    for (const params of [
      { ...command.params, objectId: null },
      { ...command.params, objectId: "" },
      { ...command.params, returnByValue: false },
      { ...command.params, arguments: [] },
    ]) await assert.rejects(verifyRuntime({ ...command, params }), { reason: "unsupported_cdp_method" });
    await assert.rejects(verifyRuntime({ ...command, params: { ...command.params, functionDeclaration: declaration + " " } }), { reason: "unsupported_cdp_method" });
  }
});

test("the isolated-world selection function matches the browser adapter's documented pin", async () => {
  const { DECLARATIONS } = await import("./functions-fixture.mjs");
  const protocol = await readFile(new URL("../PROTOCOL.md", import.meta.url), "utf8");
  const documented = protocol.match(/const CHOOSE_OPTION = ("[^"\n]*");/);
  assert.equal(CHOOSE_OPTION, DECLARATIONS.CHOOSE_OPTION);
  assert.equal(CHOOSE_OPTION, JSON.parse(documented[1]));
  const digest = createHash("sha256").update(CHOOSE_OPTION, "utf8").digest("hex");
  assert.ok(protocol.includes(`| CHOOSE_OPTION | \`${digest}\` |`));
  assert.ok(!RUNTIME_FUNCTION_SHA256.includes(digest));
});

test("both browsers find the element at a point with the same function", async () => {
  const { ELEMENT_AT } = await import("../frame-geometry.mjs");
  const source = await readFile(new URL("../../crates/cerebellum-browser/src/browser/functions.rs", import.meta.url), "utf8");
  assert.equal(ELEMENT_AT, source.match(/const ELEMENT_AT: &str = r#"([\s\S]*?)"#;/)[1]);
});

test("the isolated-world press guard is byte-identical in Rust and is not caller-callable", async () => {
  const { PRESS_GUARD } = await import("../runtime-functions.mjs");
  const source = await readFile(new URL("../../crates/cerebellum-browser/src/browser/functions.rs", import.meta.url), "utf8");
  assert.equal(PRESS_GUARD, source.match(/const PRESS_GUARD: &str = r#"([\s\S]*?)"#;/)[1]);
  assert.ok(!RUNTIME_FUNCTION_SHA256.includes(createHash("sha256").update(PRESS_GUARD).digest("hex")));
  const hit = await readFile(new URL("../../crates/cerebellum-browser/src/browser/navigation/hit.rs", import.meta.url), "utf8");
  const roles = hit.match(/const CONTROL_ROLES: &\[&str\] = &\[([\s\S]*?)\];/)[1];
  assert.deepEqual(PRESS_GUARD.match(/const controlRoles = "([^"]+)"/)[1].split(" "),
    [...roles.matchAll(/"([^"]+)"/g)].map(([, role]) => role));
});

test("the isolated-world focus function matches its documented pin and is not caller-callable", async () => {
  const { HAS_FOCUS } = await import("../runtime-functions.mjs");
  const { DECLARATIONS } = await import("./functions-fixture.mjs");
  const protocol = await readFile(new URL("../PROTOCOL.md", import.meta.url), "utf8");
  assert.equal(HAS_FOCUS, DECLARATIONS.HAS_FOCUS);
  assert.equal(HAS_FOCUS, JSON.parse(protocol.match(/const HAS_FOCUS = ("[^"\n]*");/)[1]));
  const digest = createHash("sha256").update(HAS_FOCUS, "utf8").digest("hex");
  assert.ok(protocol.includes(`| HAS_FOCUS | \`${digest}\` |`));
  await assert.rejects(verifyRuntime({ method: "Runtime.callFunctionOn", params: {
    objectId: "node", functionDeclaration: HAS_FOCUS, returnByValue: true,
  } }), { reason: "unsupported_cdp_method" });
});

test("terminal read accounting covers frame queries without admitting target mutations", async () => {
  const readOnly = JSON.parse(await readFile(new URL("../terminal-read-only-methods.json", import.meta.url), "utf8"));
  for (const method of ["Accessibility.enable", "DOM.enable", "Runtime.enable", "DOM.getFrameOwner", "DOM.getOuterHTML", "DOM.getContentQuads", "DOM.getNodeForLocation"]) {
    assert.ok(readOnly.includes(method), `${method} must not mark a child read dispatched`);
    assert.equal(classifyCommand({ method, params: method === "DOM.getNodeForLocation" ? { x: 1.25, y: 1.25 } : {} }), "read");
  }
  for (const method of ["Input.dispatchMouseEvent", "Input.insertText", "DOM.focus", "DOM.scrollIntoViewIfNeeded", "Extension.wait", "Extension.chooseNativeOption", "Runtime.callFunctionOn", "Target.setAutoAttach", "Page.createIsolatedWorld", "DOM.newReadMethod"]) {
    assert.ok(!readOnly.includes(method), `${method} must not become unconditionally read-only`);
  }
  assert.ok(readOnly.includes("Extension.hasFocus"));
});
