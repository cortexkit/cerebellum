#!/usr/bin/env bash
# Check a helper artifact without executing it. Only the explicit --unsigned
# rehearsal checks skip the signature; the release and stage paths do not.
set -euo pipefail
exec python3 - "$0" "$@" <<'PY'
import difflib
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys


ROLES = ("pim", "fda")
PIM_USAGE_MESSAGES = {
    "NSCalendarsFullAccessUsageDescription":
        "Your Fonsos read the calendars you choose, and change them only where you allow it.",
    "NSRemindersFullAccessUsageDescription":
        "Your Fonsos read the reminder lists you choose, and change them only where you allow it.",
    "NSContactsUsageDescription":
        "Your Fonsos read contacts in the groups or accounts you choose, and change them only where you allow it.",
}
PIM_ENTITLEMENTS = {
    "com.apple.security.personal-information.calendars",
    "com.apple.security.personal-information.addressbook",
}
HERE = Path(sys.argv[1]).resolve().parent
ROOT = HERE.parent.parent


class Refusal(Exception):
    pass


def output(*args):
    result = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            env={**os.environ, "LC_ALL": "C"}, cwd=ROOT)
    if result.returncode != 0:
        detail = result.stderr.decode(errors="replace").strip()
        raise Refusal(f"{args[0]} {args[1]} failed: {detail}")
    return result.stdout


def exact_allowlist(pin, observed, where):
    expected = pin.read_text().splitlines()
    if expected != observed:
        diff = "\n".join(difflib.unified_diff(expected, observed, fromfile=pin.name,
                                              tofile="observed", lineterm=""))
        raise Refusal(f"{where}: does not match {pin.name}\n{diff}")


def check_cargo_tree(role, target):
    packages = output("cargo", "tree", "--locked", "-p", f"cerebellum-ability-{role}",
                      "--target", target, "-e", "normal", "--prefix", "none",
                      "--format", "{p}", "--color", "never").decode().splitlines()
    # Keep names, versions and non-workspace origins. Strip only Cargo's
    # repeated-edge marker, and from this repository's own packages the absolute part
    # of the path and the version, which changes with every release.
    own = re.compile(r"^(\S+) v\S+ \(" + re.escape(f"{ROOT}/"))
    observed = sorted({own.sub(r"\1 (", line.removesuffix(" (*)")) for line in packages})
    exact_allowlist(HERE / f"helper-cargo-tree-{role}.txt", observed, f"{target} Cargo tree")
    print(f"helper Cargo tree: {role} for {target} matches the Darwin allowlist")


class UniqueKeys(dict):
    def __setitem__(self, key, value):
        if key in self:
            raise Refusal(f"duplicate plist key: {key}")
        super().__setitem__(key, value)


def plist_dict(data, label):
    try:
        result = plistlib.loads(data, dict_type=UniqueKeys)
    except Exception as error:
        raise Refusal(f"{label}: invalid plist: {error}") from error
    if not isinstance(result, dict):
        raise Refusal(f"{label}: expected a dictionary")
    return result


def check_info(binary, arch, role):
    label = f"{binary} [{arch}] Info.plist"
    dumped = output("otool", "-arch", arch, "-P", binary)
    # otool may print a file/section heading before the embedded XML.
    start = re.search(rb"(?m)^\s*(?=<\?xml\b|<plist\b)", dumped)
    if start is None:
        raise Refusal(f"{label}: missing embedded XML")
    info = plist_dict(dumped[start.end():].strip(), label)
    usage_messages = PIM_USAGE_MESSAGES if role == "pim" else {}
    expected = {"CFBundleIdentifier"} | usage_messages.keys()
    if info.keys() != expected:
        raise Refusal(f"{label}: wrong keys (missing {sorted(expected - info.keys())}, "
                      f"extra {sorted(info.keys() - expected)})")
    identifier = f"ck-cerebellum-{role}"
    if info["CFBundleIdentifier"] != identifier:
        raise Refusal(f"{label}: expected identifier {identifier}")
    for key, message in usage_messages.items():
        if info[key] != message:
            raise Refusal(f"{label}: {key} must match approved wording {message!r}")


def check_app_info(binary, role):
    # Inside an app, macOS shows the sentences of the app's own Info.plist and
    # ignores the one in the program. They must be the approved ones, too.
    contents = binary.parent.parent
    if binary.parent.name != "MacOS" or contents.name != "Contents":
        return
    label = f"{contents.parent.name} Info.plist"
    info = plist_dict((contents / "Info.plist").read_bytes(), label)
    shown = {key: value for key, value in info.items() if key.endswith("UsageDescription")}
    approved = PIM_USAGE_MESSAGES if role == "pim" else {}
    if shown != approved:
        raise Refusal(f"{label}: the sentences for permission windows are {shown}, approved are {approved}")


def check_entitlements(binary, arch, role):
    label = f"{binary} [{arch}] entitlements"
    data = output("codesign", "-d", "--entitlements", "-", "--xml", "--arch", arch, binary)
    entitlements = plist_dict(data, label) if data else {}
    expected = PIM_ENTITLEMENTS if role == "pim" else set()
    if entitlements.keys() != expected:
        raise Refusal(f"{label}: wrong keys (missing {sorted(expected - entitlements.keys())}, "
                      f"extra {sorted(entitlements.keys() - expected)})")
    for key in expected:
        if entitlements[key] is not True:
            raise Refusal(f"{label}: {key} must be true")


def check_loads(binary, arch, role):
    label = f"{binary} [{arch}] otool -L"
    lines = output("otool", "-arch", arch, "-L", binary).decode().splitlines()
    if not lines or not lines[0].endswith(":"):
        raise Refusal(f"{label}: missing Mach-O header")
    # Pin install names, not SDK/library version numbers printed by otool.
    observed = []
    for line in lines[1:]:
        entry = re.fullmatch(r"\s+(\S+) \(compatibility version [^,]+, current version [^)]+\)",
                             line)
        if entry is None:
            raise Refusal(f"{label}: could not read load entry: {line!r}")
        observed.append(entry[1])
    exact_allowlist(HERE / f"helper-otool-{role}.txt", sorted(observed), label)


def check_image(binary, role, signed):
    if not binary.is_file():
        raise Refusal(f"not a regular file: {binary}")
    archs = output("lipo", "-archs", binary).decode().split()
    if not archs:
        raise Refusal(f"no Mach-O architectures: {binary}")
    if signed:
        output("codesign", "--verify", "--strict", "--all-architectures", binary)
    check_app_info(binary, role)
    for arch in archs:
        check_info(binary, arch, role)
        if signed:
            check_entitlements(binary, arch, role)
        check_loads(binary, arch, role)
    checked = "signature and entitlements checked" if signed else "signature and entitlements NOT checked"
    print(f"helper image: {binary} ({role}; {checked})")


def main(args):
    if len(args) == 2 and args[0] == "--cargo-tree" and args[1] in ROLES:
        for target in ("aarch64-apple-darwin", "x86_64-apple-darwin"):
            check_cargo_tree(args[1], target)
        return 0
    signed = args[:1] != ["--unsigned"]
    if not signed:
        args = args[1:]
    if len(args) != 2 or not args[0] or args[0].startswith("--") or args[1] not in ROLES:
        print(f"usage: {sys.argv[1]} [--unsigned] <binary> <pim|fda>\n"
              f"       {sys.argv[1]} --cargo-tree <pim|fda>", file=sys.stderr)
        return 2
    check_image(Path(args[0]).resolve(), args[1], signed)
    return 0


try:
    sys.exit(main(sys.argv[2:]))
except (Refusal, OSError, UnicodeError) as error:
    sys.exit(f"REFUSING HELPER: {error}")
PY
