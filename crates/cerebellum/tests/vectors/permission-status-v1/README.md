# Permission status v1 wire samples

Each pair contains the exact JSON request and response bytes, without a trailing
newline. `SHA256SUMS` pins these wire payloads.

- `desktop-granted`: the running computer-use module has Accessibility access.
- `desktop-granted-restart`: a fresh copy has Accessibility access, but the
  running computer-use module still needs a restart to see the grant.
- `desktop-all-eight`: the desktop requests all eight permission rows.
- `desktop-invalid`: the desktop sends an invalid empty checklist.
- `unstamped-direct-refused`: a direct request without the daemon's operator
  stamp for a local desktop request is refused.
