## Codemode

Use a program for a known sequence, such as walking a list. Make direct calls when each step needs your judgment, and get app grants by direct calls first.

- Call `await tools.computer_use({action: "read_state", target: "Notes"})` with the catalog field names. Read `r.state_text`; a refusal throws with `code`.
- Consent inside a program: if the person approves after the in-call wait, the action comes back `not_started` with `detail.consent: "approved"` ("Approved; call again to run it."). Nothing reached the app, but it may have changed meanwhile: call `read_state`, find the element again, and repeat. If they chose "once", the repeat asks again. If nobody answers for 10 minutes, the call throws `person_not_answered`, and nothing was done: go on without it.
- A read with `include_image` carries `image.image_id`, for `press_point` and takeover. A conversation keeps only its 8 newest `image_id`s.
- Return a compact summary, never whole trees. Limits: 10 s of JavaScript CPU, 30 minutes of wall time, 200 tool calls, a 16 KiB result.

**Walk a list:** The app grant is already held. Each row is read on its own with `zoom`, so nothing is pressed and the result stays small:

```js
const list = await tools.computer_use({action: "read_state", target: "Reminders", role_filter: ["row"]});
const ids = list.state_text.split("\n").map(l => l.trim().split(" ")[0]).filter(id => /^\d+$/.test(id));
const out = [];
for (const id of ids.slice(0, 30)) {
  try {
    const row = await tools.computer_use({action: "read_state", target: "Reminders", zoom: id});
    out.push({id, text: row.state_text.split("\n").slice(0, 2).join(" | ")});
  } catch (e) {
    out.push({id, error: e.code ?? String(e)});
  }
}
return {rows: ids.length, read: out};
```

If you need to act on rows, call `press_element` on one id at a time and check each reply's `effect_status`. Stop and read again on `state_changed_by_person`: the person is using the app.
