# Browser detection wire examples (v1)

`request.json` is the local Desktop `browser.detect` management query. The five
reply files are JSON bodies captured from the management dispatcher. Each JSON
file contains the exact UTF-8 frame body, without a frame header or final newline.
`SHA256SUMS` covers the request and all five replies.

The query reports from the running module's applied settings and does not launch
a browser. `off` means detection is disabled; `unsupported` means this build
cannot inspect installations, not that Chrome is absent. `detected` identifies
verified Stable Google Chrome. `not_installed` means all supported Stable sources
were checked and confirmed absent; `unverified` means the module could not
establish a result. The examples contain no installation paths or identities.
