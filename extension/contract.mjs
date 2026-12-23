import { Refusal } from "./errors.mjs";
import { EXTENSION_REVISION } from "./revision.mjs";

// The contract of the first version in the Chrome Web Store. A service of this
// contract doesn't say which one it speaks, so a silent service has this one.
export const FIRST_PUBLIC_CONTRACT = 40;

// The contract of the service behind one connection. Chrome updates this
// extension and the person updates the service, so either can be the newer one.
// A new connection gets a new object: the person may have gone back to an older
// service meanwhile, and nothing the last one said holds for it.
export class ServiceContract {
  revision = FIRST_PUBLIC_CONTRACT;
  fixed = false;

  // Whether the service speaks this contract. Every plan or reply that differs
  // between contracts asks here and nowhere else; PROTOCOL.md says how.
  has(revision) { return this.revision >= revision; }

  // The revision this extension answers with: what both sides know. It is never
  // above its own, because services allow plans by this number.
  get answered() { return Math.min(EXTENSION_REVISION, this.revision); }

  // The service names its contract once, before its first plan. Later messages
  // change nothing, so a plan never ends under another contract than it began.
  named(revision) {
    if (!Number.isSafeInteger(revision) || revision < FIRST_PUBLIC_CONTRACT) throw new Refusal("invalid_contract");
    if (!this.fixed) this.revision = revision;
    this.fixed = true;
  }

  // The first plan has come, so a service that said nothing stays with the default.
  fix() { this.fixed = true; }
}
