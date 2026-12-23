// The extension's half of a recording; README.md says how to run both halves.
// The service's half writes each plan it sends to `<number>.plan.json` in the
// shared folder, and waits there for `<number>.reply.json`.
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { EXTENSION_REVISION } from "../../revision.mjs";
import { connect } from "./page.mjs";

const [folder, output] = process.argv.slice(2);
if (!folder || !output) throw new Error("usage: node record.mjs <shared folder> <recording to write>");
mkdirSync(dirname(output), { recursive: true });
const { ask, close, connectionEpoch } = await connect(EXTENSION_REVISION);
const exchanges = [];
for (;;) {
  const plan = join(folder, `${exchanges.length}.plan.json`);
  while (!existsSync(plan) && !existsSync(join(folder, "done"))) await new Promise(resolve => setTimeout(resolve, 5));
  if (!existsSync(plan)) break;
  const { call, plan: sent } = JSON.parse(readFileSync(plan, "utf8"));
  const replies = await ask(sent);
  exchanges.push({ call, plan: sent, replies });
  const reply = join(folder, `${exchanges.length - 1}.reply.json`);
  writeFileSync(`${reply}.partial`, JSON.stringify(replies));
  renameSync(`${reply}.partial`, reply);
}
await close();
// One exchange a line, so that a review can compare two recordings.
writeFileSync(output, `{"contract":${EXTENSION_REVISION},"connection_epoch":${connectionEpoch},"exchanges":[\n${exchanges.map(exchange => JSON.stringify(exchange)).join(",\n")}\n]}\n`);
console.log(`recorded ${exchanges.length} exchanges of contract ${EXTENSION_REVISION}`);
