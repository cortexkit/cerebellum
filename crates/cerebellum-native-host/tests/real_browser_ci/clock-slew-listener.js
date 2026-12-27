// Give the real sentinel its message boundary in the probe's isolated world.
// Chrome, not this shim, creates and timestamps the trusted wheel events.
let receive;
let observation;
const chrome = { runtime: {
  id: 'clock-slew-probe',
  onMessage: { addListener: listener => { receive = listener; } },
  sendMessage: message => { observation = message; return Promise.resolve(); },
} };
const send = fields => {
  let reply;
  receive({ kind: 'agent-sentinel', documentId: observation.documentId, ...fields },
          { id: chrome.runtime.id }, value => { reply = value; });
  return reply;
};
globalThis.clockSlewProbe = {
  mark(id, timestamp, stampWindowMs) {
    return send({ operation: 'mark', mark: id, timestamp, diagnostics: true,
                  stampWindowMs, expectations: [{ kind: 'wheel', x: 40, y: 35 }] });
  },
  collect(id, previousSequence) {
    const rows = send({ operation: 'sample' }).interactions.filter(row => row.sequence > previousSequence);
    if (rows.length) send({ operation: 'close', mark: id });
    return rows;
  },
};
