#!/usr/bin/env bash
# Save the first test program before Cargo relinks it with support for installed abilities.
set -euo pipefail
umask 077
root=$(mktemp -d)
root=$(cd "$root" && pwd -P)
trap 'rm -rf -- "$root"' EXIT
case_name=ability_catalog::reconcile::tests::lookup::key_isolation::installed_ability_across_host_change

build() {
    local binary
    binary=$(cargo test --locked -p cerebellum --lib --no-run --message-format=json-render-diagnostics |
        jq -ser '[.[] | select(.reason=="compiler-artifact" and .target.name=="cerebellum" and .profile.test and .executable) | .executable] | if length==1 then .[0] else error("expected one module test program") end')
    cp "$binary" "$root/$1"
}
unset CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION
build without
export CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION=ability-package-host-ci
build with

exercise() {
    local phase=$1 key=$2
    echo "Catalog crossing: $phase $key host support"
    # The named test also checks which support was actually compiled in.
    CEREBELLUM_CROSSING_PHASE=$phase-$key "$root/$key" --ignored --exact "$case_name" | tee "$root/result"
    grep -Fxq "test $case_name ... ok" "$root/result"
}
for before in without with; do
    after=without
    if [[ $before == without ]]; then after=with; fi
    mkdir "$root/from-$before"
    cd "$root/from-$before"
    printf 'catalog\n' > crossing-fixture
    exercise write "$before"
    cp -R "$root/from-$before" "$root/to-$after"
    cd "$root/to-$after"
    exercise read "$after"
done
