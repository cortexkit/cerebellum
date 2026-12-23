import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { test } from "node:test";
import { FIRST_PUBLIC_CONTRACT, ServiceContract } from "../contract.mjs";
import { NativeBridge } from "../native.mjs";
import { EXTENSION_REVISION } from "../revision.mjs";
import { connect } from "./contracts/page.mjs";
import { read, route, setup } from "./harness.mjs";

// The contracts of services that may still run on someone's computer. Taking
// one out here and in contracts/ ends the support for those services.
const SUPPORTED = [40];

const folder = new URL("./contracts/", import.meta.url);
const recorded = readdirSync(folder, { withFileTypes: true }).filter(entry => entry.isDirectory()).map(entry => entry.name);

test("every supported contract has a recording, the first public one included", () => {
  assert.deepEqual(recorded.map(Number).sort((a, b) => a - b), SUPPORTED);
  assert.equal(SUPPORTED[0], FIRST_PUBLIC_CONTRACT);
  for (const contract of recorded) assert.ok(readdirSync(new URL(`${contract}/`, folder)).some(name => name.endsWith(".json")), contract);
});

for (const contract of recorded) for (const name of readdirSync(new URL(`${contract}/`, folder)).filter(name => name.endsWith(".json"))) {
  test(`this extension answers a service of contract ${contract} as recorded in ${name}`, async t => {
    const recording = JSON.parse(readFileSync(new URL(`${contract}/${name}`, folder), "utf8"));
    assert.equal(recording.contract, Number(contract));
    assert.ok(recording.exchanges.length > 0);
    const extension = await connect(recording.contract);
    t.after(() => extension.close());
    assert.equal(extension.connectionEpoch, recording.connection_epoch);
    for (const [index, { call, plan, replies }] of recording.exchanges.entries()) {
      assert.deepEqual(await extension.ask(plan), replies, `exchange ${index}, sent for ${call}`);
    }
  });
}

// The extension on one connection after another, as after an update or a
// rollback of the service.
async function extension(t) {
  const f = await setup();
  const bridge = new NativeBridge(f.chrome, f.agent);
  let port, epoch = 100, next = 1;
  const relay = (id, body) => port.onMessage.emit({ type: "relay", message: { id, epoch, body } });
  const service = async ({ accepted = {}, says = [] } = {}) => {
    if (port) { port.onDisconnect.emit(); await bridge.disconnecting; }
    bridge.connect();
    port = f.chrome.ports.at(-1);
    port.onDisconnect.addListener(() => { port.closed = true; });
    epoch++;
    port.onMessage.emit({ type: "host_accepted", protocol: 1, epoch, ...accepted });
    for (const body of says) relay(0, body);
  };
  const ask = async plan => {
    const id = next++;
    const from = port.sent.length;
    const has = type => port.sent.slice(from).find(({ message }) => message.id === id && message.body.type === type)?.message.body;
    const until = async (...types) => { for (;;) { const found = types.map(has).find(Boolean); if (found) return found; await new Promise(resolve => setTimeout(resolve, 1)); } };
    relay(id, { type: "attach", route, command: plan });
    const first = await until("attached", "refused");
    if (first.type === "refused") return { refused: JSON.parse(first.reason) };
    relay(id, { type: "dispatch" });
    const last = await until("completed", "refused", "reply_end");
    const text = port.sent.slice(from).filter(({ message }) => message.body.type === "reply_chunk").map(({ message }) => message.body.data).join("");
    return { attached: first, refused: last.reason && JSON.parse(last.reason), result: last.type === "reply_end" ? JSON.parse(text) : last.result };
  };
  t.after(async () => { bridge.drop(); await bridge.disconnecting; });
  return { ...f, service, ask, relay, closed: () => port.closed === true };
}
const status = { version: 2, action: "status" };
const contract = revision => ({ type: "contract", revision });

async function answered(f) {
  const { attached, result } = await f.ask(status);
  assert.equal(result.extension_revision, attached.extension_revision);
  return result;
}

test("the extension answers with the lower of its own revision and the service's", async t => {
  const f = await extension(t);
  for (const [says, revision] of [
    [[], FIRST_PUBLIC_CONTRACT],
    [[contract(FIRST_PUBLIC_CONTRACT)], FIRST_PUBLIC_CONTRACT],
    [[contract(EXTENSION_REVISION)], EXTENSION_REVISION],
    [[contract(EXTENSION_REVISION + 7)], EXTENSION_REVISION],
  ]) {
    await f.service({ says });
    assert.equal((await answered(f)).extension_revision, revision, JSON.stringify(says));
  }
});

test("completed, chunked and refused replies to a silent service carry the first public contract", async t => {
  const f = await extension(t);
  await f.service();
  await f.ask({ version: 2, action: "claim_tab", tab: f.record.handle });
  assert.equal((await f.ask(f.cdp([read]))).result.extension_revision, FIRST_PUBLIC_CONTRACT);
  assert.equal((await f.ask(f.cdp([{ method: "Target.createTarget", params: {} }]))).refused.extension_revision, FIRST_PUBLIC_CONTRACT);
  f.chrome.debugger.sendCommand = async () => ({ data: "x".repeat(1100000) });
  assert.equal((await f.ask(f.cdp([read]))).result.extension_revision, FIRST_PUBLIC_CONTRACT);
});

test("only status, and only for a service that names its contract, tells the installed revision", async t => {
  const f = await extension(t);
  await f.service();
  assert.equal("installed_revision" in await answered(f), false);
  await f.service({ says: [contract(41)] });
  assert.equal((await answered(f)).installed_revision, EXTENSION_REVISION);
  const claimed = await f.ask({ version: 2, action: "claim_tab", tab: f.record.handle });
  assert.equal("installed_revision" in claimed.result, false);
});

test("nothing of a newer service's contract holds for an older one after a rollback", async t => {
  const f = await extension(t);
  await f.service({ says: [contract(EXTENSION_REVISION)] });
  assert.equal((await answered(f)).extension_revision, EXTENSION_REVISION);
  await f.service();
  const reply = await answered(f);
  assert.equal(reply.extension_revision, FIRST_PUBLIC_CONTRACT);
  assert.equal("installed_revision" in reply, false);
});

test("a malformed contract closes the connection", async t => {
  const f = await extension(t);
  for (const revision of [undefined, null, "41", 41.5, 0, -41, FIRST_PUBLIC_CONTRACT - 1, 2 ** 53]) {
    await f.service({ says: [contract(revision)] });
    assert.equal(f.closed(), true, String(revision));
  }
});

test("members and messages of a later service are ignored", async t => {
  const f = await extension(t);
  // A member of host_accepted too, though a service must not rely on that:
  // an older native host refuses the frame.
  await f.service({ accepted: { later: 1 }, says: [{ type: "later", revision: "x" }, { ...contract(41), later: { deep: true } }, { type: "later" }] });
  assert.equal(f.closed(), false);
  assert.equal((await answered(f)).extension_revision, 41);
});

test("the contract is fixed by its first message or by the first plan", async t => {
  const f = await extension(t);
  await f.service({ says: [contract(41), contract(FIRST_PUBLIC_CONTRACT)] });
  assert.equal((await answered(f)).extension_revision, 41);
  await f.service();
  assert.equal((await answered(f)).extension_revision, FIRST_PUBLIC_CONTRACT);
  f.relay(0, contract(41));
  assert.equal((await answered(f)).extension_revision, FIRST_PUBLIC_CONTRACT);
  assert.equal(f.closed(), false);
});

test("a service has every contract up to its own", () => {
  const service = new ServiceContract();
  assert.deepEqual([FIRST_PUBLIC_CONTRACT, FIRST_PUBLIC_CONTRACT + 1].map(revision => service.has(revision)), [true, false]);
  service.named(EXTENSION_REVISION + 7);
  assert.deepEqual([FIRST_PUBLIC_CONTRACT, EXTENSION_REVISION + 7, EXTENSION_REVISION + 8].map(revision => service.has(revision)), [true, true, false]);
});
