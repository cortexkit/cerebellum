export class Refusal extends Error {
  // Give a remedy only when it says more than the reason alone. For every other
  // refusal, cerebellum has one sentence per reason in its own table.
  constructor(reason, remedy, detail = {}) {
    super(reason);
    this.reason = reason;
    this.detail = { ...(remedy ? { remedy } : {}), ...detail };
  }
}

export const releaseUnconfirmed = () => new Refusal("tab_release_unconfirmed", "call status to check which tabs are still handed over");

export const DEADLINES = Object.freeze({ attach: 5000, dispatch: 5000, reply: 30000, chunk: 5000, cancel: 2000, hello: 5000 });

// How long Chrome may take to let go of a tab after an action before the
// extension gives up the whole connection, and with it every agent's claims. An
// overloaded computer can need many seconds. Cerebellum waits 20 seconds in all,
// so this stays below that. The other steps of a cancellation keep
// DEADLINES.cancel, and a refusal calls either one `cancel_deadline`.
export const DETACH_MS = 15000;

export function bounded(promise, phase, milliseconds = DEADLINES[phase]) {
  let timer;
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Refusal(`${phase}_deadline`)), milliseconds);
    }),
  ]).finally(() => clearTimeout(timer));
}
