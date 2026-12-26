# Apple Mail account and mailbox choices

Each pair contains the request and response body from the Cerebellum management
handler with an isolated grant store and synthetic Apple Mail choices. File
newlines are not part of the frame bodies.

| Recording | What it shows |
| --- | --- |
| `choices` | Accounts precede their children. On My Mac contains only Junk, which stays out unless picked. |
| `choices-earlier-grant` | An existing permission still picks two individual mailboxes, not their accounts. |
| `choices-cut` | A 521-mailbox account keeps the selected mailbox when its unselected siblings are cut. |
| `choices-no-visible-children` | Every account stays in the reply and has `more` when none of its children fit. |
| `grant-account` | Picking an account binds its current and future ordinary mailboxes. |
| `grant-account-and-junk` | An explicit Junk pick stays alongside the account pick. |
| `grant-one-box` | Picking one mailbox does not pick its account. |
| `grant-covered-box` | A mailbox sent alongside its covering account is accepted but not saved separately. |
| `grant-unknown` | An unknown option id refuses without saving anything. |

Check with `cargo test --locked -p cerebellum --lib mail_layers_settings`.
Set `CEREBELLUM_WRITE_ABILITY_ACCESS_LAYERS_VECTORS=1` to record the bodies again.
