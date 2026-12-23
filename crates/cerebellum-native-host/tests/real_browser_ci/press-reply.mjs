// What Chrome answers a mouse press with when the page goes away while it
// handles the press. The press goes through `chrome.debugger`, as the extension
// sends it. The page tells a local server that it got the press before it does
// anything else. If its tab is closed then, Chrome answers with an error,
// although the page got the press. That is why such an answer never means that
// nothing was sent.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";

// What each page does as soon as the button is pressed.
const REACTIONS = {
  nothing: "",
  "close-itself": "window.close(); busy(1000);",
  "same-site": "location.href = '/landed'; busy(1000);",
  "other-site": "location.href = OTHER + '/landed'; busy(1000);",
  "remove-frame": "parent.postMessage('remove', '*'); busy(1000);",
  // Its tab is closed from outside, as a page does with a window it opened.
  "closed-by-another": "busy(1000);",
};

function pages(reaction, other) {
  return `<!doctype html><body style="margin:0"><button style="width:200px;height:200px">Go</button><script>
    const OTHER = ${JSON.stringify(other)};
    const busy = ms => { const until = performance.now() + ms; while (performance.now() < until); };
    addEventListener("mousedown", () => {
      const seen = new XMLHttpRequest();
      seen.open("POST", "/pressed" + location.search, false);
      seen.send();
      ${reaction}
    });
  </script>`;
}

async function serve(t, host, other, pressed) {
  const server = createServer((request, response) => {
    const url = new URL(request.url, "http://fixture");
    const name = url.searchParams.get("case");
    if (url.pathname === "/pressed") pressed.add(name);
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    if (url.pathname === "/page") response.end(pages(REACTIONS[name], other()));
    else if (url.pathname === "/frame") {
      response.end(`<!doctype html><body style="margin:0"><iframe style="border:0;width:300px;height:300px" src="${other()}/page?case=${name}"></iframe>
        <script>addEventListener("message", () => document.querySelector("iframe").remove());</script>`);
    } else response.end("<!doctype html><p>landed");
  });
  server.listen(0, host);
  await once(server, "listening");
  t.after(() => { server.closeAllConnections(); server.close(); });
  return `http://${host}:${server.address().port}`;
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

// Runs in the fixture extension's worker.
async function press(url, inFrame, closeTab) {
  const tab = await chrome.tabs.create({ url, active: true });
  const root = { tabId: tab.id };
  const sessions = [];
  const attached = (source, method, params) => {
    if (source.tabId === tab.id && method === "Target.attachedToTarget") sessions.push(params.sessionId);
  };
  chrome.debugger.onEvent.addListener(attached);
  const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
  try {
    while ((await chrome.tabs.get(tab.id)).status !== "complete") await pause(50);
    await chrome.debugger.attach(root, "1.3");
    await chrome.debugger.sendCommand(root, "Target.setAutoAttach", { autoAttach: true, waitForDebuggerOnStart: false, flatten: true });
    while (inFrame && !sessions.length) await pause(50);
    const target = inFrame ? { ...root, sessionId: sessions[0] } : root;
    await chrome.debugger.sendCommand(target, "Emulation.setFocusEmulationEnabled", { enabled: true });
    await pause(500);
    const send = async type => {
      if (closeTab && type === "mousePressed") setTimeout(() => chrome.tabs.remove(tab.id), 300);
      try {
        const sent = chrome.debugger.sendCommand(target, "Input.dispatchMouseEvent", { type, x: 50, y: 50, button: "left", clickCount: 1 });
        const result = await Promise.race([sent, pause(5000).then(() => "no answer in 5 s")]);
        return typeof result === "string" ? { none: result } : { result };
      } catch (error) { return { error: error.message }; }
    };
    return { pressed: await send("mousePressed"), released: await send("mouseReleased") };
  } finally {
    chrome.debugger.onEvent.removeListener(attached);
    await chrome.debugger.detach(root).catch(() => {});
    await chrome.tabs.remove(tab.id).catch(() => {});
  }
}

test("Chrome's answer to a press that makes the page go away", { timeout: 180_000 }, async t => {
  const chromePath = process.env.CK_PRESS_REPLY_CFT;
  if (!chromePath) {
    assert.equal(process.env.GITHUB_ACTIONS, "true");
    assert.equal(process.env.RUNNER_ENVIRONMENT, "github-hosted");
  }
  const scratch = await mkdtemp(join(tmpdir(), "ck-press-reply-"));
  const extension = join(scratch, "extension");
  await mkdir(extension);
  await writeFile(join(extension, "manifest.json"), JSON.stringify({
    manifest_version: 3, name: "press reply fixture", version: "1", permissions: ["debugger", "tabs"],
    host_permissions: ["<all_urls>"], background: { service_worker: "worker.js" },
  }));
  await writeFile(join(extension, "worker.js"), press.toString());
  const browser = spawn(chromePath ?? "/opt/google/chrome/chrome", ["--headless=new", "--no-sandbox",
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
  let worker;
  while (!worker) {
    const { targetInfos } = await send("Target.getTargets");
    worker = targetInfos.find(target => target.type === "service_worker" && target.url.includes(id));
    if (!worker) await sleep(100);
  }
  const { sessionId } = await send("Target.attachToTarget", { targetId: worker.targetId, flatten: true });
  // The worker's target exists before its script has run.
  while ((await send("Runtime.evaluate", { expression: "typeof press" }, sessionId)).result.value !== "function") await sleep(50);

  const pressed = new Set();
  const origins = {};
  origins.first = await serve(t, "127.0.0.1", () => origins.second, pressed);
  origins.second = await serve(t, "127.0.0.2", () => origins.first, pressed);
  for (const name of Object.keys(REACTIONS)) {
    const inFrame = name === "remove-frame";
    const url = `${origins.first}/${inFrame ? "frame" : "page"}?case=${name}`;
    const { result, exceptionDetails } = await send("Runtime.evaluate", {
      expression: `press(${JSON.stringify(url)}, ${inFrame}, ${name === "closed-by-another"})`, awaitPromise: true, returnByValue: true,
    }, sessionId);
    assert.equal(exceptionDetails, undefined, JSON.stringify(exceptionDetails));
    t.diagnostic(`${name}: page got the press: ${pressed.has(name)}; ${JSON.stringify(result.value)}`);
    assert.ok(pressed.has(name), `the page never got the press: ${name}`);
    if (name === "closed-by-another") {
      assert.ok(result.value.pressed.error, "Chrome now confirms a press whose tab was closed; the rule for unconfirmed input still holds");
    }
  }
});
