import assert from "node:assert/strict";
import test from "node:test";
import { runInNewContext } from "node:vm";
import { PRESS_GUARD } from "../runtime-functions.mjs";

const down = ["pointerdown", "mousedown"];
const up = ["pointerup", "mouseup"];
const click = [...down, ...up, "click"];

function fixture() {
  const listeners = new Map();
  let timeout;
  const defaultView = {
    setTimeout(callback, ms) {
      assert.equal(ms, 2000);
      timeout = callback;
      return 1;
    },
    clearTimeout(id) { assert.equal(id, 1); timeout = undefined; },
    addEventListener(type, fn, options) {
      assert.equal(options.capture, true);
      assert.equal(options.passive, false);
      listeners.set(type, fn);
    },
    removeEventListener(type, fn, capture) {
      assert.equal(capture, true);
      assert.equal(listeners.get(type), fn);
      listeners.delete(type);
    },
  };
  const document = { defaultView, activeElement: null };
  const node = (root = document) => ({ nodeType: 1, isConnected: true, ownerDocument: document, getRootNode: () => root });
  const arm = runInNewContext(`(${PRESS_GUARD})`);
  const target = node();
  return {
    target, node, document, listeners,
    expire() { timeout(); },
    arm(alternate, seen) { return arm.call(target, "arm", 10, 20, alternate, seen); },
    read() { return arm.call(target, "read"); },
    fire(type, path, clientX = 10, clientY = 20, isTrusted = true) {
      let stopped = false;
      let cancelled = false;
      listeners.get(type)?.({ type, isTrusted, clientX, clientY,
        composedPath: () => path,
        stopImmediatePropagation() { stopped = true; },
        preventDefault() { cancelled = true; },
      });
      if (type === "mousedown" && !cancelled) document.activeElement = path[0];
      return { stopped, cancelled };
    },
  };
}

const delivered = { stopped: false, cancelled: false };
const blocked = { stopped: true, cancelled: true };

for (const shape of ["exact", "descendant", "closed shadow host", "alternate field"]) {
  test(`the press reaches its ${shape}`, () => {
    const f = fixture();
    let path;
    let alternate;
    switch (shape) {
      case "exact": path = [f.target]; break;
      case "descendant": {
        const open = { mode: "open", host: f.target };
        path = [f.node(open), open, f.target];
        break;
      }
      case "closed shadow host": {
        const host = f.node();
        f.target.getRootNode = () => ({ mode: "closed", host });
        path = [host];
        break;
      }
      case "alternate field": alternate = f.node(); path = [alternate]; break;
    }
    assert.equal(f.arm(alternate), true);
    for (const type of click) assert.deepEqual(f.fire(type, path, 11, 19), delivered);
    assert.equal(f.listeners.size, 0);
    assert.equal(f.read(), "reached");
  });
}

for (const terminal of ["click", "auxclick"]) {
  test(`a wrong press stops the whole sequence through ${terminal}, without moving focus`, () => {
    const f = fixture();
    const wrong = f.node();
    f.document.activeElement = f.target;
    assert.ok(f.arm());
    for (const type of [...down, ...up, terminal]) assert.deepEqual(f.fire(type, [wrong]), blocked);
    assert.equal(f.document.activeElement, f.target);
    assert.equal(f.listeners.size, 0);
    assert.equal(f.read(), "stopped");
  });
}

test("an overlapping off-point click and an untrusted click pass without disarming", () => {
  const f = fixture();
  const person = f.node();
  assert.ok(f.arm());
  for (const type of click) assert.deepEqual(f.fire(type, [person], 12, 20), delivered);
  for (const type of click) assert.deepEqual(f.fire(type, [person], 10, 20, false), delivered);
  assert.equal(f.document.activeElement, person);
  for (const type of click) assert.deepEqual(f.fire(type, [f.target]), delivered);
  assert.equal(f.read(), "reached");
  assert.deepEqual(f.fire("click", [person]), delivered);
});

test("after a right press, a wrong release is stopped and the click still comes to the target", () => {
  const f = fixture();
  const wrong = f.node();
  assert.ok(f.arm());
  for (const type of down) assert.deepEqual(f.fire(type, [f.target]), delivered);
  for (const type of up) assert.deepEqual(f.fire(type, [wrong]), blocked);
  // Chrome gives the click to what both nodes lie in. That's the target when,
  // for example, a button comes over a link's picture on hover.
  assert.deepEqual(f.fire("click", [f.target]), delivered);
  assert.equal(f.read(), "reached");
  assert.ok(f.arm());
  for (const type of down) assert.deepEqual(f.fire(type, [f.target]), delivered);
  assert.deepEqual(f.fire("click", [f.node()]), blocked);
  assert.equal(f.read(), "reached");
});

test("the guard expires after two seconds, even if nothing arrived", () => {
  const f = fixture();
  assert.ok(f.arm());
  f.expire();
  assert.equal(f.listeners.size, 0);
  for (const type of click) assert.deepEqual(f.fire(type, [f.node()]), delivered);
  assert.equal(f.read(), "unseen");
});

test("a stopped press counts only if its release was stopped, too", () => {
  for (const arrived of [down, [...down, "pointerup"]]) {
    const f = fixture();
    assert.ok(f.arm());
    for (const type of arrived) assert.deepEqual(f.fire(type, [f.node()]), blocked);
    // The page was busy, so the guard ended before the rest came.
    f.expire();
    for (const type of [...up, "click"]) assert.deepEqual(f.fire(type, [f.node()]), delivered);
    assert.equal(f.read(), "unseen");
  }
  const f = fixture();
  assert.ok(f.arm());
  // Without a common parent, no click follows the release.
  for (const type of [...down, ...up]) assert.deepEqual(f.fire(type, [f.node()]), blocked);
  assert.equal(f.read(), "stopped");
});

test("a node that disappears before readback is not treated as an unseen press", () => {
  const f = fixture();
  assert.ok(f.arm());
  f.target.isConnected = false;
  assert.equal(f.read(), "gone");
  assert.equal(f.listeners.size, 0);
});

test("a text hit allows its event target, not a different control inside that parent", () => {
  const f = fixture();
  const parent = f.node();
  Object.assign(f.target, { nodeType: 3, parentNode: parent });
  assert.ok(f.arm());
  for (const type of click) assert.deepEqual(f.fire(type, [parent]), delivered);
  assert.equal(f.read(), "reached");
  assert.ok(f.arm());
  const other = f.node();
  for (const type of click) assert.deepEqual(f.fire(type, [other, parent]), blocked);
  assert.equal(f.read(), "stopped");
});

test("an alternate hit doesn't approve a different control inside the alternate", () => {
  const f = fixture();
  const alternate = f.node();
  const other = f.node();
  assert.ok(f.arm(alternate));
  for (const type of click) assert.deepEqual(f.fire(type, [other, alternate]), blocked);
  assert.equal(f.read(), "stopped");
});

test("another span inside the same button can receive the press", () => {
  const f = fixture();
  f.target.matches = selector => selector.split(", ").includes("button");
  const seen = Object.assign(f.node(), { parentNode: f.target });
  const next = Object.assign(f.node(), { parentNode: f.target });
  assert.ok(f.arm(null, seen));
  for (const type of click) assert.deepEqual(f.fire(type, [next, f.target]), delivered);
  assert.equal(f.read(), "reached");
});

test("a bare body hit does not approve a button inserted inside the body", () => {
  const f = fixture();
  assert.ok(f.arm(null, f.target));
  const button = Object.assign(f.node(), { parentNode: f.target, matches: selector => selector.split(", ").includes("button") });
  for (const type of click) assert.deepEqual(f.fire(type, [button, f.target]), blocked);
  assert.equal(f.read(), "stopped");
});

test("when the last hit disappears, a new nested ARIA control is not approved", () => {
  const f = fixture();
  const seen = Object.assign(f.node(), { parentNode: f.target });
  assert.ok(f.arm(null, seen));
  seen.isConnected = false;
  const added = Object.assign(f.node(), { parentNode: f.target, getAttribute: () => "  BUTTON  " });
  for (const type of click) assert.deepEqual(f.fire(type, [added, f.target]), blocked);
  assert.equal(f.read(), "stopped");
  assert.ok(f.arm(null, null));
  for (const type of click) assert.deepEqual(f.fire(type, [f.target]), delivered);
  assert.equal(f.read(), "reached");
});

test("an opaque host matches only a last look retargeted to that host", () => {
  const f = fixture();
  const host = f.node();
  const closed = { mode: "closed", host };
  f.target.getRootNode = () => closed;
  const elsewhere = f.node();
  assert.ok(f.arm(elsewhere, elsewhere));
  for (const type of click) assert.deepEqual(f.fire(type, [host]), blocked);
  assert.equal(f.read(), "stopped");
  assert.ok(f.arm(null, f.node(closed)));
  for (const type of click) assert.deepEqual(f.fire(type, [host]), delivered);
  assert.equal(f.read(), "reached");
});

test("a hit on a pseudo-element stands for the element that has it", () => {
  const f = fixture();
  f.target.matches = selector => selector.split(", ").includes("a[href]");
  assert.ok(f.arm(null, { type: "::after", element: f.target }));
  for (const type of click) assert.deepEqual(f.fire(type, [f.target]), delivered);
  assert.equal(f.read(), "reached");
});

test("the text of a web component may press only the component's button that shows it", () => {
  const f = fixture();
  const isButton = selector => selector.split(", ").includes("button");
  const shadow = { mode: "open", host: f.target };
  const button = Object.assign(f.node(shadow), { parentNode: shadow, matches: isButton });
  const slot = Object.assign(f.node(shadow), { parentNode: button });
  Object.assign(f.target, { childNodes: [{ nodeType: 3, assignedSlot: slot }] });
  assert.ok(f.arm(null, f.target));
  for (const type of click) assert.deepEqual(f.fire(type, [slot, button, shadow, f.target]), delivered);
  assert.equal(f.read(), "reached");
  const other = Object.assign(f.node(shadow), { parentNode: shadow, matches: isButton });
  assert.ok(f.arm(null, f.target));
  for (const type of click) assert.deepEqual(f.fire(type, [other, shadow, f.target]), blocked);
  assert.equal(f.read(), "stopped");
});

test("a press on Chrome's own video controls isn't unclear, although the page never sees it", () => {
  const f = fixture();
  Object.assign(f.target, { matches: selector => selector.split(", ").includes("video[controls]") });
  assert.ok(f.arm(null, f.target));
  assert.equal(f.read(), "reached");
  assert.ok(f.arm(null, f.target));
  const layer = f.node();
  for (const type of click) assert.deepEqual(f.fire(type, [layer]), blocked);
  assert.equal(f.read(), "stopped");
});
