## Programs

Launch and get approvals first. A program can wait up to 10 minutes for the person to approve an action. On `person_not_answered`, skip that action. Approval alone is not a reason to retry: the call may have run.

If the call throws `e.code === "not_started"` with `e.detail?.consent === "approved"`, it did not run. Take a new snapshot, check that the target still matches, then act with the new ref and snapshot ID. For `click_point`, take a new screenshot and locate the target again.

Filter even in a program. Return facts, not whole pages.

```js
const page = await tools.browser_use({
  action: "snapshot", text_filter: "Released", wait_for_ms: 2000
});
return {lines: page.state_text.split("\n").slice(0, 3), truncated: page.truncated};
```
