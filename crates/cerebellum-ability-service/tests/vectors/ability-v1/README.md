# Ability v1 catalog token mapping

`catalog-token-mapping.json` pins the mapping between ability catalog tokens
and the capability identifiers in the HELLO manifest. It is not a request
or reply sample. Personal-store reads are exercised by the internal handler
tests in `ability::tests`; the management wire for grants is sampled in
`../ability-access-v1/`.
