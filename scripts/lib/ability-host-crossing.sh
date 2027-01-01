#!/usr/bin/env bash
# Save the first test program before Cargo relinks it with support for installed abilities.
set -euo pipefail
umask 077
source "$(dirname "${BASH_SOURCE[0]}")/fail-closed-exit.sh"
root=$(mktemp -d)
root=$(cd "$root" && pwd -P)
trap 'fail_closed_exit rm -rf -- "$root"' EXIT
case_name=catalog::service_fixture::lookup::key_isolation::installed_ability_across_host_change
# These run in both programs, and each expects what its own program supports.
own_build_tests=(
    catalog::service_fixture::lookup::list_and_unknown_show_only_committed_root_metadata_without_copy_reads
    catalog::service_fixture::lookup::key_then_revocation_then_platform_refuse_without_loading_package_bytes
    catalog::service_fixture::lookup::unavailable_installed_rows_match_the_recorded_list_sample
    catalog::service_fixture::lookup::host_unreviewed_list_row_matches_the_recorded_sample
    catalog::service_fixture::lookup::codemode_sample::automations_and_guides_match_the_recorded_sample
    catalog::service_fixture::lookup::codemode_sample::codemode_lists_its_own_agent_and_matches_the_recorded_sample
)
lib_tests=(
    ability_tests::catalog::service_fixture::grant_effects::live_applied_write_failure_blocks_catalog_use_and_list_until_detached_retry
    management_dispatch::ability_access::tests::grant::a_grant_whose_marker_write_fails_still_succeeds_and_publishes
    management_dispatch::ability_access::tests::grant::catalog_settings_fence_refuses_a_reinstall_and_fresh_turn_on_clears_the_marker
    management_dispatch::ability_access::tests::grant_items::an_installed_item_is_rechecked_with_the_batch_and_a_lost_marker_write_still_succeeds
)

build() {
    local binary name=$1
    shift
    binary=$(cargo test --locked -p cerebellum "$@" --no-run --message-format=json-render-diagnostics |
        jq -ser --arg name "$name" '[.[] | select(.reason=="compiler-artifact" and .target.name==$name and .profile.test and .executable) | .executable] | if length==1 then .[0] else error("expected one module test program: " + $name) end')
    cp "$binary" "$root/$name-$key"
}
unset CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION
key=without
build abilities --test abilities
build cerebellum --lib
export CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION=ability-package-host-ci
key=with
build abilities --test abilities
build cerebellum --lib

# A test program also succeeds when a name matches nothing or the test is
# ignored, so compare all of its result lines with the tests that must pass.
require_passed() {
    local results=$1
    shift
    diff <(printf '%s ok\n' "$@" | LC_ALL=C sort) \
        <(sed -nE 's/^test (.+) \.\.\. (.+)$/\1 \2/p' "$results" | LC_ALL=C sort)
}

# List every folder, and every file with its SHA-256.
checksums() (
    cd "$1" || exit 1
    if [[ -n $(find . ! -type d ! -type f) ]]; then
        echo "$1 holds something other than files and folders" >&2
        exit 1
    fi
    find . -type d | LC_ALL=C sort
    find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum
)
matches_checksums() {
    checksums "$2" | diff "$1" -
}
# Compare the copy with checksums recorded before copying, and before any program opens it.
copy_checked() {
    cp -R "$1" "$2"
    matches_checksums "$1.sums" "$2"
    echo "Checked $(find "$2" -type f | wc -l) copied files in ${2##*/}"
}

# Prove that both checks refuse what a successful command can hide.
refuses() {
    if "$@" > /dev/null; then
        echo "wrongly accepted: $*" >&2
        exit 1
    fi
}
"$root/abilities-without" --exact "$case_name" > "$root/result"
grep -Fq "test $case_name ... ignored" "$root/result"
refuses require_passed "$root/result" "$case_name"
"$root/abilities-without" --exact "$case_name::matches_nothing" > "$root/result"
refuses require_passed "$root/result" "$case_name"
printf 'test %s ... ok\n' "${own_build_tests[0]}" > "$root/result"
refuses require_passed "$root/result" "${own_build_tests[@]}"
printf 'test %s ... ok\n' "${own_build_tests[0]}_renamed" "${own_build_tests[@]:1}" > "$root/result"
refuses require_passed "$root/result" "${own_build_tests[@]}"
printf 'test %s ... FAILED\n' "$case_name" > "$root/result"
refuses require_passed "$root/result" "$case_name"

for key in without with; do
    echo "Installed-ability tests: $key host support"
    "$root/abilities-$key" --exact "${own_build_tests[@]}" | tee "$root/result"
    require_passed "$root/result" "${own_build_tests[@]}"
    "$root/cerebellum-$key" --exact "${lib_tests[@]}" | tee "$root/result"
    require_passed "$root/result" "${lib_tests[@]}"
done

exercise() {
    local phase=$1 key=$2
    echo "Catalog crossing: $phase $key host support"
    # The named test also checks which support was actually compiled in.
    CEREBELLUM_CROSSING_PHASE=$phase-$key "$root/abilities-$key" --ignored --exact "$case_name" | tee "$root/result"
    require_passed "$root/result" "$case_name"
}
for before in without with; do
    after=without
    if [[ $before == without ]]; then after=with; fi
    mkdir "$root/from-$before"
    cd "$root/from-$before"
    printf 'catalog\n' > crossing-fixture
    exercise write "$before"
    checksums "$root/from-$before" > "$root/from-$before.sums"
    copy_checked "$root/from-$before" "$root/to-$after"
    cd "$root/to-$after"
    exercise read "$after"
done

# One program prepares the mixed installations once. Both programs then open
# their own copy, so the only difference between them is the compiled support.
mkdir "$root/mixed"
cd "$root/mixed"
printf 'catalog\n' > crossing-fixture
exercise prepare without
checksums "$root/mixed" > "$root/mixed.sums"

copy_checked "$root/mixed" "$root/altered"
printf 'x' >> "$root/altered/crossing-fixture"
refuses matches_checksums "$root/mixed.sums" "$root/altered"
cp "$root/mixed/crossing-fixture" "$root/altered/crossing-fixture"
mkdir "$root/altered/extra"
refuses matches_checksums "$root/mixed.sums" "$root/altered"
rmdir "$root/altered/extra"
matches_checksums "$root/mixed.sums" "$root/altered"
rm "$root/altered/crossing-fixture"
refuses matches_checksums "$root/mixed.sums" "$root/altered"

for key in without with; do
    copy_checked "$root/mixed" "$root/mixed-$key"
    cd "$root/mixed-$key"
    exercise check "$key"
done
finished=1
