# Connected Devices route samples

`cases.json`, `README.md` and `SHA256SUMS` are unchanged from
[provider-route-binds-vectors-v1.1](https://github.com/cortexkit/callosum/tree/52521188463c9acec4618026958524c27c0c07b7/test-vectors/provider-route-binds-v1).
Connected Devices publishes these samples under the MIT license. `LICENSE` is
from the root of that revision. The SHA-256 of `SHA256SUMS` is
`05745d40a54ecf762cb38767f5ba174971d6efb80d74bdb2b80de8ea1cbd7f20`.

The test substitutes the local management destination and fixture channel and
epoch, and omits the sample provider's optional federated scope. It keeps the
recorded principal and identity, including whether the daemon verified that
the phone ran a production build. It sends the ability settings samples
instead of the example tool call.
