// `Extension.editText` in a real Chrome, with the extension's own files. Only its
// native port is a stand-in: this test plays the service and sends the plans that
// the browser adapter sends. The page is local, the profile is new, and the test
// itself is the person who uses the page through Chrome's debugging pipe.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { cp, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const LONG_TEXT = `${"abcdefghij\n".repeat(20)}${"x".repeat(1528)}`;
const FIELDS = {
  textarea: `<textarea id="field"></textarea>`,
  editable: `<div id="field" contenteditable="true"></div>`,
  "editable with a break": `<div id="field" contenteditable="true"><br></div>`,
  "plain editable": `<div id="field" contenteditable="plaintext-only"></div>`,
  "editable that keeps spaces": `<div id="field" contenteditable="true" style="white-space:pre-wrap"></div>`,
  text: `<input id="field" type="text">`,
  search: `<input id="field" type="search">`,
  email: `<input id="field" type="email">`,
  password: `<input id="field" type="password">`,
  disabled: `<textarea id="field" disabled></textarea>`,
  "read-only": `<textarea id="field" readonly></textarea>`,
  short: `<textarea id="field" maxlength="5"></textarea>`,
  "beside a password": `<input id="field" type="text" name="username"><input id="neighbour" type="password">`,
  "beside a card number": `<textarea id="field"></textarea><input id="neighbour" autocomplete="cc-number">`,
  "paragraph editor": `<div id="field" contenteditable="true"><p><br></p></div>`,
};
// What the page does about the edit. Runs in the page's own world.
const REACTIONS = {
  none: "",
  refuses: `field.addEventListener("beforeinput", event => event.preventDefault())`,
  "refuses and writes later": `field.addEventListener("beforeinput", event => { event.preventDefault(); setTimeout(() => write(event.data), 300); })`,
  "moves the focus first": `field.addEventListener("beforeinput", () => other.focus())`,
  "moves the focus after": `field.addEventListener("input", () => other.focus(), { once: true })`,
  "writes itself": `field.addEventListener("beforeinput", event => { event.preventDefault(); write("page"); })`,
  "changes the text after": `field.addEventListener("input", () => write("page"))`,
  "selects something else": `field.addEventListener("beforeinput", () => select(1, 2))`,
  "removes the field": `field.addEventListener("beforeinput", () => field.remove())`,
  // Like a page whose Send button follows only what is typed with keys.
  "listens to keys only": `for (const type of ["keydown", "keypress", "keyup"]) field.addEventListener(type, () => { send.disabled = false; send.textContent = "Send now"; })`,
  "asks for a password": `field.addEventListener("beforeinput", () => field.setAttribute("autocomplete", "current-password"))`,
};

function pageSource(field, reaction, old) {
  return `<!doctype html><meta charset="utf-8"><style>#field { width: 400px; min-height: 60px }</style>
    <form>${FIELDS[field]}</form><textarea id="other"></textarea><button id="send" type="button" disabled>Send</button><script>
    const field = document.getElementById("field"), other = document.getElementById("other"), send = document.getElementById("send");
    const write = text => { if ("value" in field) field.value = text; else field.textContent = text; };
    const select = (start, end) => {
      if ("value" in field) return field.setSelectionRange(start, end, "backward");
      getSelection().setBaseAndExtent(field.firstChild, end, field.firstChild, start);
    };
    // The lines of the field, without what innerText adds for blocks.
    const value = () => "value" in field ? field.value : [...field.childNodes].reduce((text, node) => node.nodeType === 3 ? text + node.data
      : node.localName === "br" ? text + (node.nextSibling ? "\\n" : "") : text + (node.previousSibling ? "\\n" : "") + node.textContent, "").replace(/\\u00a0/g, " ");
    const events = [];
    for (const type of ["keydown", "keypress", "keyup", "beforeinput", "input", "paste"]) addEventListener(type, event => {
      events.push([type, event.isTrusted, event.target.id]);
    }, true);
    if (${JSON.stringify(old)}) { write(${JSON.stringify(old)}); }
    ${REACTIONS[reaction]};
    const caret = () => "value" in field && field.selectionStart !== null ? [field.selectionStart, field.selectionEnd, field.selectionDirection]
      : [getSelection().anchorOffset, getSelection().focusOffset, getSelection().rangeCount];
    const state = () => ({ value: value(), other: other.value, neighbour: document.getElementById("neighbour")?.value ?? "", caret: caret(),
      send: [send.disabled, send.textContent], focus: document.activeElement.id, events });
  </script>`;
}

async function serve(t, host) {
  const server = createServer((request, response) => {
    const url = new URL(request.url, "http://fixture");
    const { field, reaction, old, frame } = Object.fromEntries(url.searchParams);
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    if (url.pathname !== "/page") response.end("<!doctype html>");
    else if (frame) {
      url.searchParams.delete("frame");
      response.end(`<!doctype html><iframe style="width:600px;height:300px" src="http://${frame}/page${url.search}"></iframe>`);
    } else response.end(pageSource(field, reaction ?? "none", old ?? ""));
  });
  server.listen(0, host);
  await once(server, "listening");
  t.after(() => { server.closeAllConnections(); server.close(); });
  return `${host}:${server.address().port}`;
}

async function until(what, ready) {
  for (let tries = 0; tries < 400; tries++) {
    if (await ready()) return;
    await sleep(50);
  }
  throw new Error(`Waited 20 s for ${what}`);
}

function pipe(browser, input, output) {
  const pending = new Map();
  let serial = 0;
  let buffer = "";
  output.setEncoding("utf8").on("data", chunk => {
    buffer += chunk;
    let end;
    while ((end = buffer.indexOf("\0")) >= 0) {
      const message = JSON.parse(buffer.slice(0, end));
      buffer = buffer.slice(end + 1);
      const reply = pending.get(message.id);
      pending.delete(message.id);
      if (reply) message.error ? reply.reject(new Error(JSON.stringify(message.error))) : reply.resolve(message.result);
    }
  });
  browser.once("exit", () => {
    for (const reply of pending.values()) reply.reject(new Error("Chrome exited"));
    pending.clear();
  });
  return (method, params = {}, sessionId) => new Promise((resolve, reject) => {
    const id = ++serial;
    pending.set(id, { resolve, reject });
    input.write(JSON.stringify({ id, method, params, sessionId }) + "\0");
  });
}

// Goes before the extension's own worker code: the service at the other end of
// the native port.
function serviceSource() {
  const event = () => {
    const listeners = new Set();
    return { addListener: fn => listeners.add(fn), removeListener: fn => listeners.delete(fn), emit: value => { for (const fn of listeners) fn(value); } };
  };
  const epoch = 50;
  const waiting = new Map();
  let port;
  const connectNative = () => {
    port = { onMessage: event(), onDisconnect: event(), disconnect() {}, postMessage({ message: { id, body } }) {
      if (["attached", "completed", "refused", "cancelled"].includes(body.type)) waiting.get(id)?.(body);
    } };
    setTimeout(() => {
      port.onMessage.emit({ type: "host_accepted", protocol: 1, epoch });
      relay(0, { type: "contract", revision: globalThis.fixtureRevision });
      globalThis.fixture.ready = true;
    });
    return port;
  };
  Object.defineProperty(chrome.runtime, "connectNative", { value: connectNative, configurable: true });
  const relay = (id, body) => port.onMessage.emit({ type: "relay", message: { id, epoch, body } });
  let last = 0;
  const invoke = async command => {
    const id = ++last;
    const next = () => new Promise(resolve => waiting.set(id, resolve));
    let reply = next();
    relay(id, { type: "attach", route: { channel: 1, epoch: 1 }, command: { version: 2, ...command } });
    let body = await reply;
    if (body.type === "attached") {
      reply = next();
      relay(id, { type: "dispatch" });
      body = await reply;
    }
    waiting.delete(id);
    return body.type === "refused" ? { ...body, reason: JSON.parse(body.reason) } : body;
  };
  const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
  globalThis.fixture = {
    invoke,
    // The person visits the form, hands it over and returns to a different tab.
    async open(url) {
      const [cover] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
      const { id } = await chrome.tabs.create({ url, active: true });
      for (let tries = 0; (await chrome.tabs.get(id)).status !== "complete"; tries++) {
        if (tries === 400) throw new Error("The page didn't load in 20 s");
        await pause(50);
      }
      const [{ result: painted }] = await chrome.scripting.executeScript({
        target: { tabId: id },
        func: async () => {
          for (let tries = 0; tries < 100; tries++) {
            if (performance.getEntriesByName("first-paint", "paint").length) return true;
            await new Promise(resolve => setTimeout(resolve, 50));
          }
          return false;
        },
      });
      if (!painted) throw new Error("The form never painted");
      const { tabs, epochs } = globalThis.fixtureExtension;
      await tabs.toggle(id);
      await epochs.install(id);
      await chrome.tabs.update(cover.id, { active: true });
      if ((await chrome.tabs.get(id)).active) throw new Error("The form is still in front");
      const tab = tabs.tabs.get(id).handle;
      const claimed = await invoke({ action: "claim_tab", tab });
      if (claimed.type !== "completed") throw new Error(JSON.stringify(claimed));
      return { id, tab };
    },
    close: id => chrome.tabs.remove(id),
  };
}

test("one checked edit enters ordinary text in Chrome", { timeout: 600_000 }, async t => {
  const chromePath = process.env.CK_CHECKED_EDIT_CFT;
  if (!chromePath) {
    assert.equal(process.env.GITHUB_ACTIONS, "true");
    assert.equal(process.env.RUNNER_ENVIRONMENT, "github-hosted");
  }
  const scratch = await mkdtemp(join(tmpdir(), "ck-checked-edit-"));
  const extension = join(scratch, "extension");
  const own = fileURLToPath(new URL("../../../../extension/", import.meta.url));
  await cp(own, extension, { recursive: true, filter: path => !path.startsWith(join(own, "tests")) });
  const worker = join(extension, "service-worker.mjs");
  const source = await readFile(worker, "utf8");
  const start = "if (globalThis.chrome?.runtime?.id) start(globalThis.chrome);";
  assert.equal(source.split(start).length, 2, "the worker's last line starts the extension");
  await writeFile(worker, `import { EXTENSION_REVISION } from "./revision.mjs";\n${source.replace(start,
    () => `globalThis.fixtureRevision = EXTENSION_REVISION;\n(${serviceSource})();\nglobalThis.fixtureExtension = start(globalThis.chrome);`)}`);
  const browser = spawn(chromePath ?? "/opt/google/chrome/chrome", ["--headless=new",
    "--disable-dev-shm-usage", "--no-first-run", "--disable-background-networking", "--no-proxy-server",
    "--site-per-process", "--enable-unsafe-extension-debugging", "--remote-debugging-pipe",
    `--user-data-dir=${join(scratch, "profile")}`, "about:blank"], { stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"] });
  t.after(async () => {
    if (browser.exitCode === null && browser.signalCode === null && browser.pid) {
      const exited = once(browser, "exit");
      browser.kill();
      await exited;
    }
    await rm(scratch, { force: true, recursive: true, maxRetries: 15, retryDelay: 100 });
  });
  const send = pipe(browser, browser.stdio[3], browser.stdio[4]);
  t.diagnostic((await send("Browser.getVersion")).product);
  const { id } = await send("Extensions.loadUnpacked", { path: extension });
  const target = async matches => {
    for (let tries = 0; tries < 200; tries++) {
      const found = (await send("Target.getTargets")).targetInfos.find(matches);
      if (found) return found;
      await sleep(50);
    }
    throw new Error("Chrome never listed the target");
  };
  const attach = async ({ targetId }) => (await send("Target.attachToTarget", { targetId, flatten: true })).sessionId;
  const evaluate = async (session, expression) => {
    const { result, exceptionDetails } = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, session);
    assert.equal(exceptionDetails, undefined, JSON.stringify(exceptionDetails));
    return result.value;
  };
  const service = await attach(await target(({ type, url }) => type === "service_worker" && url.includes(id)));
  await until("the extension's worker", () => evaluate(service, "!!globalThis.fixtureExtension && !!globalThis.fixture?.ready"));
  const invoke = command => evaluate(service, `fixture.invoke(${JSON.stringify(command)})`);
  const top = await serve(t, "127.0.0.1");
  const child = await serve(t, "127.0.0.2");

  // A tab with one field, read and focused as the adapter does it.
  let pages = 0;
  const visit = async ({ field, reaction = "none", old = "", inFrame = false }) => {
    const query = new URLSearchParams({ field, reaction, old, visit: ++pages, ...inFrame && { frame: child } });
    const opened = await evaluate(service, `fixture.open(${JSON.stringify(`http://${top}/page?${query}`)})`);
    const host = inFrame ? child : top;
    const session = await attach(await target(({ url }) => url.startsWith(`http://${host}/`) && new URL(url).searchParams.get("visit") === `${pages}`));
    const cdp = async (commands, fields = {}) => {
      const reply = await invoke({ action: "cdp", tab: opened.tab, commands, ...fields });
      if (reply.type === "completed") for (const { error } of reply.result.results) assert.equal(error, undefined, JSON.stringify(error));
      return reply;
    };
    const tree = await cdp([{ method: "Page.getFrameTree", params: {} }]);
    const frame = tree.result.frame_mappings.find(({ url }) => url.startsWith(`http://${host}/`));
    assert.ok(frame && !frame.unreadable_reason, JSON.stringify(tree));
    const scope = { frame_id: frame.frame_id, loader_id: frame.loader_id, session_id: frame.session_id };
    const read = await cdp([{ method: "DOM.enable", params: {}, ...scope }, { method: "DOM.getFlattenedDocument", params: { depth: -1, pierce: true }, ...scope }]);
    assert.equal(read.type, "completed", JSON.stringify(read));
    const node = read.result.results[1].result.nodes.find(({ attributes = [] }) => attributes[attributes.indexOf("id") + 1] === "field");
    const level = { origins: [`http://${top}`, `http://${child}`], domains: [] };
    const plan = (commands, focus_hold) => cdp(commands.map(command => ({ ...command, ...scope })), {
      interaction_epoch: read.result.interaction_epoch, observer_continuity: read.result.observer_continuity, focus_hold,
      navigation_guard: { load: level, action: level, settle: { ms: 1000, quiet_ms: 50 }, fail_closed_on_cancel: true, guard_popups: true },
    });
    const focus = { method: "Emulation.setFocusEmulationEnabled", params: { enabled: true } };
    const active = () => evaluate(service, `chrome.tabs.get(${opened.id}).then(tab => tab.active)`);
    assert.equal(await active(), false);
    const begun = await plan([focus], "begin");
    assert.equal(await active(), false);
    assert.equal(begun.type, "completed", JSON.stringify(begun));
    if (field !== "disabled") {
      const focused = await plan([focus, { method: "DOM.focus", params: { backendNodeId: node.backendNodeId } }], "keep");
      assert.equal(focused.type, "completed", JSON.stringify(focused));
    }
    return {
      state: () => evaluate(session, "state()"),
      key: (key, commands = []) => send("Input.dispatchKeyEvent", { type: "keyDown", key, code: "KeyZ", ...commands.length ? { commands } : { text: key } }, session),
      edit: async (text, replace = false) => {
        const start = performance.now();
        const reply = await plan([focus, { method: "Extension.editText", params: { backendNodeId: node.backendNodeId, text, replace } }], "keep");
        assert.equal(await active(), false, "the form stayed in the background");
        const word = reply.result?.results[1].result.result.value;
        t.diagnostic(`${field}${inFrame ? " in a frame" : ""}, page ${reaction}: ${word ?? reply.reason?.reason}, ${Math.round(performance.now() - start)} ms`);
        assert.ok(!JSON.stringify(reply).includes(text), "the reply has no text");
        return { word, reply };
      },
      epoch: async () => (await cdp([{ method: "Page.getFrameTree", params: {} }])).result.interaction_epoch - read.result.interaction_epoch,
      done: () => evaluate(service, `fixture.close(${opened.id})`),
    };
  };
  const at = async (options, use) => {
    const page = await visit(options);
    try { await use(page); } finally { await page.done(); }
  };

  const editable = ["textarea", "editable", "editable with a break", "plain editable", "editable that keeps spaces"];
  for (const inFrame of [false, true]) for (const field of inFrame ? ["textarea", "editable"] : editable) {
    await t.test(`${field}${inFrame ? " in a frame" : ""}: a long text`, () => at({ field, inFrame }, async page => {
      const { word, reply } = await page.edit(LONG_TEXT);
      const { value, events, focus, other } = await page.state();
      assert.equal(value, LONG_TEXT);
      assert.equal(word, "verified");
      assert.equal(reply.input_dispatched, true);
      assert.deepEqual([focus, other], ["field", ""]);
      assert.equal(events.filter(([type]) => type.startsWith("key") || type === "paste").length, 0);
      assert.deepEqual(events.filter(([type]) => type === "beforeinput"), [["beforeinput", false, "field"]]);
      assert.ok(events.filter(([type, trusted]) => type === "input" && trusted).length >= 1);
      assert.equal(await page.epoch(), 0, "none of the edit's events counts as the person's");
      await page.key("z");
      assert.ok(await page.epoch() > 0, "the next key does");
    }));
  }

  for (const field of [...editable, "text", "search"]) {
    for (const replace of [false, true]) {
      await t.test(`${field}: ${replace ? "replace" : "append"} and undo`, () => at({ field, old: "old text" }, async page => {
        const text = field === "text" || field === "search" ? "né  👩‍👩‍👧 中" : "né  👩‍👩‍👧\n\n中\n";
        const { word } = await page.edit(text, replace);
        const { value } = await page.state();
        if (!text.endsWith("\n") || field === "textarea") assert.equal(value, replace ? text : `old text${text}`);
        assert.equal(word, "verified");
        let undone = 0;
        while ((await page.state()).value !== "old text" && undone < 20) { await page.key("z", ["undo"]); undone++; }
        t.diagnostic(`${field}: undone in ${undone} steps`);
        assert.equal((await page.state()).value, "old text", "the person can undo it");
      }));
    }
  }

  for (const field of ["textarea", "editable"]) {
    await t.test(`${field}: a page that listens to keys only`, () => at({ field, reaction: "listens to keys only" }, async page => {
      const { word, reply } = await page.edit("a draft\nin two lines");
      const { value, events, send } = await page.state();
      assert.equal(word, "verified", JSON.stringify(reply));
      assert.equal(value, "a draft\nin two lines");
      assert.deepEqual(events.filter(([type]) => type.startsWith("key")), [], "no key");
      assert.deepEqual(send, [true, "Send"], "the button stays as it was");
      assert.equal(await page.epoch(), 0);
    }));
    await t.test(`${field}: a page that refuses and writes later`, () => at({ field, reaction: "refuses and writes later", old: "old" }, async page => {
      const { word, reply } = await page.edit("new text", true);
      assert.equal(word, "unconfirmed", JSON.stringify(reply));
      assert.equal(reply.input_dispatched, true);
      await until("the page to write the text", async () => (await page.state()).value === "new text");
      const { events, other } = await page.state();
      assert.deepEqual(events, [["beforeinput", false, "field"]], "one offer, no edit of ours and no key");
      assert.equal(other, "");
    }));
    for (const [reaction, expected, value] of [
      ["refuses", "unconfirmed", "old"],
      ["moves the focus first", "unconfirmed", "old"],
      ["moves the focus after", "unconfirmed"],
      ["writes itself", "unconfirmed", "page"],
      ["changes the text after", "unconfirmed", "page"],
      ["selects something else", "unconfirmed", "old"],
      ["removes the field", "unconfirmed", "old"],
      ["asks for a password", "unconfirmed", "old"],
    ]) {
      await t.test(`${field}: a page that ${reaction}`, () => at({ field, reaction, old: "old" }, async page => {
        const { word, reply } = await page.edit("new\ntext", true);
        const state = await page.state();
        assert.equal(word, expected, JSON.stringify(reply));
        assert.equal(reply.input_dispatched, true);
        assert.equal(state.events.filter(([type]) => type === "beforeinput").length, 1, "one offer");
        assert.ok(!state.events.some(([type]) => type.startsWith("key")), "no key");
        if (value) assert.equal(state.value, value);
        assert.equal(state.other, "", "the text never goes to the other field");
      }));
    }
    await t.test(`${field}: the person types first`, () => at({ field, old: "old" }, async page => {
      await page.key("z");
      const { reply } = await page.edit("new", true);
      assert.equal(reply.type, "refused", JSON.stringify(reply));
      assert.equal(reply.reason.reason, "interaction_epoch_changed");
      assert.equal(reply.input_dispatched, false);
      assert.ok(!(await page.state()).value.includes("new"));
    }));
  }

  for (const [field, expected, old = ""] of [["email", "unsupported"], ["paragraph editor", "unsupported"], ["password", "stopped"],
    ["beside a password", "unsupported", "old"], ["beside a card number", "unsupported", "old"],
    ["short", "too_long", "old"], ["read-only", "not_writable", "old"], ["disabled", "not_writable", "old"]]) {
    for (const replace of [false, true]) await t.test(`${field}: ${replace ? "replace" : "append"} left alone`, () => at({ field, old }, async page => {
      const before = await page.state();
      const { word, reply } = await page.edit(field === "short" && replace ? "newest" : "new", replace);
      assert.equal(word, expected, JSON.stringify(reply));
      assert.equal(reply.input_dispatched, false);
      const after = await page.state();
      assert.deepEqual([after.value, after.events], [old, []]);
      assert.deepEqual(after, before, "neither the selection nor anything else changed");
    }));
  }
});
