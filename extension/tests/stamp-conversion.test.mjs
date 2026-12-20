import assert from "node:assert/strict";
import { test } from "node:test";
import { sentinel } from "./sentinel-fixture.mjs";

// How the sentinel converts the agent's CDP wall-clock stamp into the
// document's timeStamp scale. Chrome 152 and later convert the stamp at
// dispatch as W minus the live wall-to-monotonic offset; the fixture's
// eventTimestamp does the same, so it is the truth each case is measured
// against. The clocks are fake: every case runs the same way on any machine.

const wall = 1_800_000_000_000;

// Places one stamped wheel mark with the probe's diagnostics opt-in, then
// delivers an undeclared key-up and a wheel at Chrome's conversion of the
// stamp. The key-up's miss reports how far the sentinel's predicted stamp is
// from Chrome's conversion, in tenths of a millisecond.
function convert(s, { backdateMs = 30_000, wallStepMs = 0 } = {}) {
  const timestamp = (wall + wallStepMs - backdateMs) / 1000;
  const ack = s.send("mark", { mark: "agent", documentId: "document-one", timestamp, diagnostics: true, expectations: [{ kind: "wheel" }] });
  s.clocks.onRead = undefined;
  const truth = s.eventTimestamp(timestamp);
  s.event({ type: "keyup", isTrusted: true, timeStamp: truth });
  s.event({ type: "wheel", isTrusted: true, timeStamp: truth });
  const [probe, wheel] = s.send("sample").interactions.slice(-2);
  assert.equal(probe.miss, "undeclared");
  return { stampAccepted: ack.stampAccepted, errorTenthsMs: probe.offsetTenthsMs, attributed: wheel.agent === "agent" };
}

const within = (result, tenths) => {
  assert.equal(result.stampAccepted, true);
  assert.ok(Math.abs(result.errorTenthsMs) <= tenths, `conversion error ${result.errorTenthsMs / 10} ms`);
  assert.equal(result.attributed, true);
};

const refused = result => assert.deepEqual(result, { stampAccepted: false, errorTenthsMs: undefined, attributed: false });

test("a document that existed before a sleep converts with the clocks after it", t => {
  // A sleep pauses the monotonic clock while the wall clock runs on. The
  // document's time origin, which revision 33 converted with, was fixed
  // before the sleep and is off by its whole length.
  t.mock.method(Date, "now", () => wall);
  const s = sentinel();
  s.stepWall(10 * 60_000);
  within(convert(s, { wallStepMs: 10 * 60_000 }), 2);
});

test("a wall clock step of 50 ms after the document was created does not move the conversion", t => {
  t.mock.method(Date, "now", () => wall);
  const s = sentinel();
  s.stepWall(50);
  within(convert(s, { wallStepMs: 50 }), 2);
});

test("a wall clock 0.9 ms past its millisecond converts without the floor of Date.now()", t => {
  // Date.now() minus performance.now(), which revision 32 converted with,
  // drops the 0.9 ms that Date.now() floors away. Two performance.now() reads,
  // one when the sentinel starts and one for the mark's age, each move the
  // fake clocks 1/16 ms before the mark's first Date.now() read.
  t.mock.method(Date, "now", () => wall);
  const s = sentinel({ wallFractionMs: 0.9 - 2 / 16 });
  const fractions = [];
  s.clocks.onRead = kind => {
    if (kind === "date") fractions.push(s.wallFraction);
    return 0;
  };
  const result = convert(s);
  assert.ok(Math.abs(fractions[0] - 0.9) < 1e-6, fractions[0]);
  within(result, 3);
});

test("a Date.now() that does not tick within 3 ms refuses the stamp", t => {
  t.mock.method(Date, "now", () => wall);
  const s = sentinel();
  s.clocks.frozenWall = wall;
  const start = s.age;
  let latest = start;
  s.clocks.onRead = (kind, value) => {
    if (kind === "performance") latest = value;
    return 0;
  };
  refused(convert(s));
  // The measurement gives up after its 3 ms budget and one more turn.
  assert.ok(latest - start > 3 && latest - start <= 3.25, latest - start);
});

// Stalls the thread for stallMs right after the given number of Date.now()
// reads that saw a new value, as a preempted thread does. Returns a record of
// the last performance.now() value the sentinel read.
function stallAfterTicks(s, stalls, stallMs = 1.5) {
  let last;
  const reads = { latest: undefined };
  s.clocks.onRead = (kind, value) => {
    if (kind === "performance") reads.latest = value;
    if (kind !== "date") return 0;
    const ticked = last !== undefined && value !== last;
    last = value;
    return ticked && stalls-- > 0 ? stallMs : 0;
  };
  return reads;
}

test("a stall after Date.now() ticks discards that tick and waits for the next clean one", t => {
  // The next tick lands during the stall. Taking the lower bound from the
  // performance.now() read after the stalled turn would accept that tick
  // about 0.5 ms late; an offset read without any bracket would be 1.5 ms off.
  t.mock.method(Date, "now", () => wall);
  const s = sentinel({ wallFractionMs: 0.5 });
  stallAfterTicks(s, 1);
  within(convert(s), 2);
});

test("a stall after every tick within 3 ms refuses the stamp", t => {
  t.mock.method(Date, "now", () => wall);
  const s = sentinel({ wallFractionMs: 0.5 });
  stallAfterTicks(s, Infinity);
  refused(convert(s));
});

// The bracket around a tick is the time from the performance.now() read before
// the last unchanged Date.now() read to the read just after the changed one.
// Here performance.now() reads cost 1/64 ms, so an unstalled bracket is
// 2/64 ms and a stall after the changed Date.now() read adds to it. The wall
// clock is placed so that the first tick comes 0.001 ms after an unchanged
// Date.now() read at 60000.5 ms of monotonic time: that tick's error is then
// almost the whole bracket less one read.
function bracketed(bracketMs) {
  const s = sentinel({ wallFractionMs: 0.499 });
  s.clocks.performanceReadMs = 1 / 64;
  const reads = stallAfterTicks(s, 1, bracketMs - 2 / 64);
  return { result: convert(s), reads };
}

test("a tick bracketed within 0.15 ms is used", t => {
  t.mock.method(Date, "now", () => wall);
  const { result, reads } = bracketed(0.15);
  within(result, 2);
  // The first tick, at about 60000.5 ms, ended the measurement.
  assert.ok(reads.latest < 60_000.75, reads.latest);
});

test("a tick bracketed within 0.25 ms is discarded for the next clean tick", t => {
  // Accepting this tick would put the offset about 0.23 ms off.
  t.mock.method(Date, "now", () => wall);
  const { result, reads } = bracketed(0.25);
  within(result, 1);
  // The measurement ran on to the next tick, about 1 ms later.
  assert.ok(reads.latest > 60_001.5, reads.latest);
});

// Ticks come every millisecond. Every tick before the given time is stalled
// for 0.5 ms and discarded, so the first clean one comes 2.9 or 3.1 ms after
// the measurement starts at 60000.125 ms of monotonic time.
function cleanTickAt(afterStartMs) {
  const s = sentinel({ wallFractionMs: 1 - ((0.125 + afterStartMs) % 1) });
  stallAfterTicks(s, Math.floor(afterStartMs), 0.5);
  return convert(s);
}

test("a clean tick 2.9 ms into the measurement is used", t => {
  t.mock.method(Date, "now", () => wall);
  within(cleanTickAt(2.9), 2);
});

test("no clean tick within 3 ms refuses the stamp even when one comes at 3.1 ms", t => {
  t.mock.method(Date, "now", () => wall);
  refused(cleanTickAt(3.1));
});

test("a wall clock step during the measurement is not taken for a tick", t => {
  // Stepping back 0.5 ms moves Date.now() back one millisecond, and stepping
  // forward 2.6 ms moves it two milliseconds ahead. Neither change happens
  // where the wall clock crosses a millisecond, so either would put the
  // offset more than 0.5 ms off.
  t.mock.method(Date, "now", () => wall);
  for (const stepMs of [-0.5, 2.6]) {
    const s = sentinel();
    let stepped = false;
    s.clocks.onRead = (kind, value) => {
      if (!stepped && kind === "performance" && value >= 60_000.25) {
        stepped = true;
        s.stepWall(stepMs);
      }
      return 0;
    };
    const result = convert(s, { wallStepMs: stepMs });
    assert.ok(stepped, stepMs);
    within(result, 2);
  }
});
