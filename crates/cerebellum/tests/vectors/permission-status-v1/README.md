# Permission status v1 wire samples

Each pair contains the exact JSON request and response bytes, without a trailing
newline. `SHA256SUMS` pins these wire payloads.

For `accessibility` and `screen-recording`, `not_requested` means the app
does not have the permission. macOS answers only yes or no, so this also
covers a permission that was declined, revoked or granted only in part.
Offer System Settings rather than waiting for a prompt. An `unknown` result
means there was no reliable reading, not that the switch is off.

- `desktop-granted`: the running computer-use module has Accessibility access.
- `desktop-granted-restart`: a fresh copy has Accessibility access, but the
  running computer-use module still needs a restart to see the grant.
- `desktop-all-eight`: the desktop requests all eight permission rows.
- `desktop-computer-use-nothing-yet`: the person hasn't allowed anything. Input
  Monitoring needs no step of its own: with Accessibility it turns to `granted`.
- `desktop-input-monitoring-off`: somebody switched Input Monitoring off for the
  program in System Settings. Only then does it stop typing and pressing.
- `desktop-invalid`: the desktop sends an invalid empty checklist.
- `unstamped-direct-refused`: the service did not verify that this request came
  from the local desktop app, so it is refused.
