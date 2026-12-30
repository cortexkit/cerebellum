#!/usr/bin/env bash
# Check the exact release inventory and verify each ZIP, the public module page and
# the list of causes against its .sha256 file.
set -euo pipefail

# The documentation site fetches this page from each release.
module_page=module-cerebellum.md
# What can go wrong, for the shared words of the apps. It has the bytes that
# `ck-cerebellum --causes` prints, which a test of the program holds.
causes_list=causes-cerebellum.json

case ${1:-} in
  --module-page)
    # Copy the page into the assets and write its sidecar the way each ZIP's
    # is written: a bare file name, so the check below can compare it exactly.
    assets_dir=${2:?missing asset directory}
    page=${3:?missing module page}
    [[ -f "$page" && ! -L "$page" && -s "$page" ]] || { echo "Not a regular, non-empty page: $page" >&2; exit 1; }
    cp -- "$page" "$assets_dir/$module_page"
    (cd "$assets_dir" && shasum -a 256 "$module_page" > "$module_page.sha256")
    exit ;;
  --causes-list)
    # The same for the list of causes. A list without an entry isn't one of ours.
    assets_dir=${2:?missing asset directory}
    list=${3:?missing list of causes}
    [[ -f "$list" && ! -L "$list" && -s "$list" ]] || { echo "Not a regular, non-empty list of causes: $list" >&2; exit 1; }
    jq -e '.schema == "cortexkit.causes/v1" and .owner == "cerebellum" and (.causes | length > 0)' "$list" >/dev/null ||
      { echo "Not the list of causes of cerebellum: $list" >&2; exit 1; }
    cp -- "$list" "$assets_dir/$causes_list"
    (cd "$assets_dir" && shasum -a 256 "$causes_list" > "$causes_list.sha256")
    exit ;;
  --checked-zips)
    # Compare the ZIPs with the hashes that the build jobs wrote as outputs when they
    # checked them. Each further argument is the outputs of one job as JSON: a
    # platform's name, and lines like those of shasum for its ZIPs. A skipped job has
    # no outputs, and a platform that didn't run has an empty one.
    assets_dir=${2:?missing asset directory}
    shift 2
    if ! expected=$(printf '%s\n' "$@" | jq -rs '.[] | (. // {}) | to_entries[] | .key as $platform |
      .value | split("\n")[] | select(. != "") |
      if test("^[0-9a-f]{64}  [a-z-]+-" + $platform + "[.]zip$") then . else error("not a checked ZIP of \($platform): \(.)") end' |
      LC_ALL=C sort); then
      echo 'The hashes of the checked ZIPs are unreadable.' >&2
      exit 1
    fi
    cd "$assets_dir"
    shopt -s nullglob dotglob
    zips=(*.zip)
    if [[ -z "$expected" || ${#zips[@]} == 0 ]]; then
      echo 'No ZIPs, or no hashes of checked ZIPs to compare them with.' >&2
      exit 1
    fi
    actual=$(shasum -a 256 -- "${zips[@]}" | LC_ALL=C sort)
    if [[ "$actual" != "$expected" ]]; then
      printf 'The ZIPs are not the ones that were checked.\nChecked:\n%s\nHere:\n%s\n' "$expected" "$actual" >&2
      exit 1
    fi
    printf 'The ZIPs are the ones that were checked: %s\n' "${#zips[@]}"
    exit ;;
  --tag-revision)
    tag=${2:?missing release tag}
    repo=${GITHUB_REPOSITORY:?missing GitHub repository}
    [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || exit 1
    ref=$(gh api "repos/$repo/git/ref/tags/$tag")
    [[ $(jq -er .ref <<< "$ref") == "refs/tags/$tag" ]] || exit 1
    # Follow annotated tags through Git's tag objects, without resolving a same-named branch.
    object=$(jq -ce .object <<< "$ref")
    for ((depth=0; depth<8; depth++)); do
      sha=$(jq -er '.sha | select(test("^[a-f0-9]{40}$"))' <<< "$object")
      case $(jq -er .type <<< "$object") in
        commit) printf '%s\n' "$sha"; exit 0 ;;
        tag) object=$(gh api "repos/$repo/git/tags/$sha" | jq -ce .object) ;;
        *) break ;;
      esac
    done
    echo 'Release tag does not resolve to a commit.' >&2
    exit 1 ;;
  --release-manifest)
    revision=${2:?missing source revision}
    host=${3:?missing host version}
    floor=${4:?missing core floor}
    if [[ ! "$floor" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
      echo 'REQUIRES_CORE must be the confirmed MAJOR.MINOR.PATCH core floor.' >&2
      exit 1
    fi
    # Publishing verifies the candidate against the pin beside this trusted script.
    formats_pin="$(dirname "${BASH_SOURCE[0]}")/readable-formats.json"
    if [[ ! -f "$formats_pin" || -L "$formats_pin" || ! -s "$formats_pin" ]]; then
      echo "Not a regular, non-empty release formats pin: $formats_pin" >&2
      exit 1
    fi
    # Do not import Python modules from the working directory or PYTHONPATH.
    python3 -I - "$formats_pin" "$floor" "$revision" "$host" <<'PY'
import json
import re
import sys

def unique_object(pairs):
    obj = {}
    for key, value in pairs:
        if key in obj:
            raise ValueError(f"duplicate format name: {key!r}")
        obj[key] = value
    return obj

pin, floor, revision, host = sys.argv[1:]
try:
    with open(pin, encoding="utf-8") as source:
        formats = json.load(source, object_pairs_hook=unique_object)
    if not isinstance(formats, dict) or not formats:
        raise ValueError("expected one non-empty JSON object")
    for name, version in formats.items():
        if not re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,63}", name):
            raise ValueError(f"invalid format name: {name!r}")
        if type(version) is not int or not 1 <= version <= 2147483647:
            raise ValueError(f"invalid version for {name}: {version!r}")
except (OSError, ValueError) as error:
    sys.exit(f"Invalid release formats pin {pin}: {error}")

print(json.dumps({
    "requires_core": floor,
    "formats": formats,
    "binaries": {
        "ck-cerebellum": {"reports": revision},
        "ck-cerebellum-native-host": {"reports": host},
    },
    # What `ck restore` puts back into this module's data folder. Permissions,
    # audit records and move records belong to the computer that they were made
    # on. Which chats read private content holds on every computer. Only these
    # entries are exchanged, so the browser's own profile and the record of
    # calls that ran here stay on this computer.
    "restore": {
        "how": "copy",
        "replaces": "entries",
        "entries": {
            "cerebellum/agent-data-cuts": "this_computer",
            "cerebellum/audit-journal": "this_computer",
        },
    },
}, indent=2, ensure_ascii=False))
PY
    exit ;;
  --matrix)
    # Both workflows use this mapping, including for cross-architecture trailer checks.
    jq -nc '{include: [
      {platform:"darwin-arm64", os:"darwin", runner:"macos-latest", target:"aarch64-apple-darwin"},
      {platform:"darwin-x64", os:"darwin", runner:"macos-15-intel", target:"x86_64-apple-darwin"},
      {platform:"linux-x64", os:"linux", runner:"ubuntu-24.04", target:"x86_64-unknown-linux-gnu"},
      {platform:"linux-arm64", os:"linux", runner:"ubuntu-24.04-arm", target:"aarch64-unknown-linux-gnu"},
      {platform:"windows-x64", os:"windows", runner:"windows-latest", target:"x86_64-pc-windows-msvc"},
      {platform:"windows-arm64", os:"windows", runner:"windows-11-arm", target:"aarch64-pc-windows-msvc"}
    ]}'
    exit ;;
  --inventory)
    shift
    python3 - "$@" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()

assets = Path(sys.argv[1])
inventory = {p.name: digest(p) for p in sorted(assets.iterdir()) if p.is_file() and not p.is_symlink()}
print(json.dumps(inventory, separators=(",", ":")))
PY
    exit ;;
  --executables)
    matrix=$(bash "$0" --matrix)
    jq -nc --argjson matrix "$matrix" --argjson open "${2:?missing open platforms object}" '
      [ $matrix.include[] | select(.os as $os | $open | has($os)) as $entry |
        {"ck-cerebellum": "cerebellum", "ck-cerebellum-native-host": "host"} | to_entries[] |
        {key: (.key + "-" + $entry.platform + ".zip"), value: {role: .value, target: $entry.target}}
      ] | from_entries'
    exit ;;
  --verify-trailers)
    archives_dir=${2:?missing asset directory}
    open=${3:?missing open platforms object}
    verifier=${4:?missing peer-trailer path}
    key_list=${5:?missing file with the signed key list}
    signing="$(dirname "$0")/peer-signing.sh"
    matrix=$(bash "$0" --matrix)
    python3 -I - "$archives_dir" "$open" "$verifier" "$matrix" "$key_list" "$signing" <<'PY'
import json
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

assets, open_platforms, verifier, matrix, key_list, signing = sys.argv[1:]
open_platforms = json.loads(open_platforms)
notices = "THIRD-PARTY-NOTICES.md"
for entry in json.loads(matrix)["include"]:
    platform, os, target = (entry[key] for key in ("platform", "os", "target"))
    if os == "darwin":
        continue
    roles = {"ck-cerebellum": "cerebellum"}
    if os in open_platforms:
        roles["ck-cerebellum-native-host"] = "host"
    for binary, role in roles.items():
        name = binary + (".exe" if os == "windows" else "")
        archive = Path(assets) / f"{binary}-{platform}.zip"
        with zipfile.ZipFile(archive) as package, tempfile.TemporaryDirectory() as tmp:
            if sorted(package.namelist()) != sorted((name, notices)):
                sys.exit(f"{archive}: expected exactly {name} and {notices}")
            # Never unpack paths supplied by the ZIP or execute candidate code.
            image = Path(tmp) / name
            with package.open(name) as src, image.open("wb") as dst:
                shutil.copyfileobj(src, dst)
            if os in open_platforms:
                args = ["verify", "--key-list", key_list, image, role, target]
            else:
                args = ["assert-unsigned", image]
            # Promotion always checks a release, so a rehearsal's root never counts.
            subprocess.run(["bash", signing, "release", verifier, *args], check=True)
PY
    exit ;;
esac

assets=$(cd "${1:?usage: $0 <assets-dir> <expected-manifest>}" && pwd)
manifest="${2:?usage: $0 <assets-dir> <expected-manifest>}"
open=${3:-'{}'}
jq -e 'type == "object" and all(to_entries[];
  (.key == "linux" or .key == "windows") and
  (.value | type == "string" and length > 0 and . != "ci-unreviewed"))' <<< "$open" >/dev/null
matrix=$(bash "$0" --matrix)
# The reader helpers ship only from a build that carries the macOS readers key;
# release-build.sh is where that key is bound, so ask it rather than restate it.
source "$(dirname "$0")/clean-env.sh"
readers=$(release_build --readers-bound)
cmp "$manifest" "$assets/release-manifest.json"
cd "$assets"

expected=$(jq -r --argjson open "$open" --arg readers "$readers" '.include[] | .platform as $platform |
  ("ck-cerebellum", (if .os == "darwin" or (.os as $os | $open | has($os))
    then "ck-cerebellum-native-host", "ck-cerebellum-extension" else empty end),
    (if .os == "darwin" and $readers == "yes" then "ck-cerebellum-pim", "ck-cerebellum-fda" else empty end)) + "-" + $platform + ".zip"' <<< "$matrix")
archives=()
while IFS= read -r archive; do archives+=("$archive"); done <<< "$expected"
# The module page and the list of causes are checked like an archive: each must be
# present with its sidecar.
archives+=("$module_page" "$causes_list")
shopt -s nullglob dotglob
files=(*)
if [[ ${#files[@]} != $((2 * ${#archives[@]} + 1)) ]]; then
  printf 'Unexpected asset count: expected exactly %s ZIPs, %s, %s and their sidecars, and release-manifest.json.\n' "$((${#archives[@]} - 2))" "$module_page" "$causes_list" >&2
  exit 1
fi

for file in "${files[@]}"; do
  [[ -f $file && ! -L $file ]] || { echo "Not a regular asset: $file" >&2; exit 1; }
done
for archive in "${archives[@]}"; do
  actual=$(shasum -a 256 "$archive")
  if ! cmp -s "$archive.sha256" <(printf '%s\n' "$actual"); then
    echo "Missing or incorrect checksum: $archive.sha256" >&2
    exit 1
  fi
  echo "Verified: $archive"
done
