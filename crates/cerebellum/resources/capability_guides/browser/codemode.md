## Codemode

Use a program when the steps are known in advance: a loop over pages, or a snapshot, act, check sequence. Make direct calls when each next step needs your judgment. Launch the browser and get grants first, by direct calls, so the program isn't held on a card.

- Call `await tools.browser_use({action: "snapshot", ...})` with the field names from the catalog schema. The result resolves to the reply itself: read `page.state_text` and `page.snapshot_id`. A refusal throws an error with `code` and often `detail`; catch it per item.
- In a program, snapshots default to 262144 bytes. Still filter: return lines, not pages.
- Consent: a call that waits on a card waits inside the program. After approval, a held call runs and returns its normal result, with one exception: `click_point` (its pixels may be stale) comes back with error code `not_started` and `detail.consent: "approved"`. Nothing was clicked; take a new screenshot, find the point again and repeat. A decline is final: stop and report it.
- Return a compact object: the few fields you need, counts, and each failure's code. The result is capped at 16 KiB.
- Limits: 10 s of JavaScript CPU, 30 minutes of wall time, 200 tool calls.

**Many pages, one summary:**

```js
const out = [];
for (const url of urls) {
  try {
    await tools.browser_use({action: "navigate", url, intent: "read release date",
      severity: {tier: 1, credential: false, financial: false}, wait: "settle"});
    const page = await tools.browser_use({action: "snapshot", text_filter: "Released"});
    out.push({url, lines: page.state_text.split("\n").slice(0, 3)});
  } catch (e) {
    out.push({url, error: e.code ?? String(e)});
  }
}
return out;
```
