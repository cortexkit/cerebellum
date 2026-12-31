# Apple Mail Automation permission v1

These are complete UTF-8 management request and reply bodies, with no trailing newline. The fixtures use fake Mail readings and never show a macOS question.

| Request | Reply | Observation |
| --- | --- | --- |
| `request.json` | `requested-response.json` | The question started; the reply did not wait for an answer. |
| `request.json` | `granted-response.json` | Permission was already granted. |
| `request.json` | `denied-response.json` | Permission was already denied. |
| `request.json` | `mail-not-running-response.json` | Mail was not running and was not started. |
| `status-request.json` | `status-by-name-response.json` | The caller named Mail Automation explicitly; permission was granted. |
| `source-state-request.json` | `source-not-requested-response.json` | The source's last check found that permission had not been requested. |
| `source-state-request.json` | `source-denied-response.json` | The source's last check found that permission was denied. |

`SHA256SUMS` records the bytes of all JSON bodies.
