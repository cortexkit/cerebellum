"""Reject Linux release binaries with glibc version needs above 2.28."""

import os
import re
import subprocess
import sys


def check(binary):
    try:
        version_info = subprocess.check_output(
            ["readelf", "--wide", "--version-info", "--", binary],
            env={**os.environ, "LC_ALL": "C"},
            text=True,
        )
    except (OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"{binary}: readelf failed: {error}")

    # GNU readelf puts Name before Flags for needs, but after Flags for definitions.
    # Inspect all needs regardless of flags (including WEAK).
    required = None
    for version in re.findall(
        r"^\s*0x[0-9a-f]+:\s+Name: (GLIBC_\S+)\s+Flags:", version_info, re.M
    ):
        number = version.removeprefix("GLIBC_")
        if not re.fullmatch(r"[0-9]+(?:\.[0-9]+)+", number):
            sys.exit(f"{binary}: cannot verify {version} against GLIBC_2.28")
        parsed = tuple(map(int, number.split(".")))
        if required is None or parsed > required[0]:
            required = (parsed, version)

    if required is None:
        print(f"{binary}: no GLIBC version needs")
    elif required[0] > (2, 28):
        sys.exit(f"{binary}: requires {required[1]}, exceeds GLIBC_2.28")
    else:
        print(f"{binary}: requires {required[1]} (limit GLIBC_2.28)")


if len(sys.argv) < 2:
    sys.exit(f"usage: {sys.argv[0]} <linux-release-binary>...")
for path in sys.argv[1:]:
    check(path)
